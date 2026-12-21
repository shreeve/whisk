use rustix::fs::{self as sys, XattrFlags};
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use whisk::job::Cancellation;
use whisk::sync::{Action, Mode, Request, Scope, SyncAuthorization};

fn fixture() -> io::Result<(tempfile::TempDir, Request)> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    for name in ["source", "destination", "private"] {
        let dir = root.join(name);
        fs::create_dir(&dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    let mut request = Request::new(root.join("source"), root.join("destination"), Scope::All);
    request.mode = Mode::Copy;
    request.verify_content = true;
    Ok((temp, request))
}

fn copy(request: &Request) -> io::Result<()> {
    let approved = request
        .compare(&Cancellation::default())?
        .approve_copy(request)?;
    let outcome = approved.execute(request, &request.source.with_file_name("private"))?;
    assert!(outcome.complete());
    Ok(())
}

fn attr(path: &Path, name: &str) -> io::Result<Vec<u8>> {
    let mut buf = vec![0; sys::lgetxattr_query(path, name)?.max(1)];
    let n = sys::lgetxattr(path, name, &mut buf[..])?;
    buf.truncate(n);
    Ok(buf)
}

#[test]
fn directory_setgid_survives_copy_and_reviewed_permission_changes() -> io::Result<()> {
    let (_temp, mut request) = fixture()?;
    let src = request.source.join("mm");
    let dst = request.destination.join("mm");
    fs::create_dir_all(src.join("sub"))?;
    fs::write(src.join("sub/file"), b"payload")?;
    for dir in [&src, &src.join("sub")] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o2775))?;
    }
    let token = Cancellation::default();
    let review = request.compare(&token)?;
    assert_eq!(review.summary().conflicts, 0);
    assert_eq!(review.len(), 3);
    let recovery = request.source.with_file_name("private");
    assert!(review
        .approve_copy(&request)?
        .execute(&request, &recovery)?
        .complete());
    assert_eq!(dst.metadata()?.mode() & 0o7777, 0o2775);
    assert_eq!(dst.join("sub").metadata()?.mode() & 0o7777, 0o2775);
    let inode = dst.metadata()?.ino();
    let group = dst.metadata()?.gid();
    request.mode = Mode::Update;
    for mode in [0o775, 0o2775] {
        fs::set_permissions(&src, fs::Permissions::from_mode(mode))?;
        let review = request.compare(&token)?;
        assert_eq!(review.page(0, 1)?[0].action, Action::Metadata);
        let job = review.approve_sync(
            &request,
            SyncAuthorization {
                quiescent: true,
                ..Default::default()
            },
        )?;
        assert!(job.execute(&request, &recovery)?.complete());
        assert_eq!(dst.metadata()?.ino(), inode);
        assert_eq!(dst.metadata()?.gid(), group);
        assert_eq!(dst.metadata()?.mode() & 0o7777, mode);
    }
    assert_eq!(fs::read(dst.join("sub/file"))?, b"payload");
    for row in request.compare(&token)?.rows() {
        assert_eq!(row?.action, Action::Skip);
    }
    Ok(())
}

#[test]
fn setuid_and_file_setgid_block_sync_on_either_side() -> io::Result<()> {
    let (_temp, mut request) = fixture()?;
    request.mode = Mode::Mirror;
    for root in [&request.source, &request.destination] {
        for mode in [0o4755, 0o2755, 0o6755] {
            let path = root.join("file");
            fs::write(&path, b"payload")?;
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
            let review = request.compare(&Cancellation::default())?;
            let row = &review.page(0, 1)?[0];
            assert_eq!(row.action, Action::Conflict);
            assert_eq!(row.reason, whisk::sync::Reason::PrivilegedMode);
            fs::remove_file(path)?;
        }
        let dir = root.join("dir");
        fs::create_dir(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o6755))?;
        let review = request.compare(&Cancellation::default())?;
        assert_eq!(review.summary().conflicts, 1);
        assert_eq!(
            review.page(0, 1)?[0].reason,
            whisk::sync::Reason::PrivilegedMode
        );
        fs::remove_dir(dir)?;
    }
    Ok(())
}

#[test]
fn directory_and_file_preserve_binary_empty_and_many_attributes() -> io::Result<()> {
    let (_temp, request) = fixture()?;
    fs::create_dir(request.source.join("dir"))?;
    fs::write(request.source.join("dir/file"), b"payload")?;
    for name in ["dir", "dir/file"] {
        let file = File::open(request.source.join(name))?;
        sys::fsetxattr(&file, "user.empty", &[], XattrFlags::empty())?;
        for n in 0..20 {
            let key = format!("user.whisk.long.name.{n}");
            sys::fsetxattr(&file, key, &[n, 0, 255], XattrFlags::empty())?;
        }
    }
    copy(&request)?;
    for name in ["dir", "dir/file"] {
        let src = request.source.join(name);
        let dst = request.destination.join(name);
        assert_ne!(src.metadata()?.ino(), dst.metadata()?.ino());
        assert_eq!(src.metadata()?.modified()?, dst.metadata()?.modified()?);
        assert!(attr(&dst, "user.empty")?.is_empty());
        for n in 0..20 {
            assert_eq!(
                attr(&dst, &format!("user.whisk.long.name.{n}"))?,
                [n, 0, 255]
            );
        }
    }
    Ok(())
}

#[test]
fn matching_bytes_mode_and_time_still_require_an_attribute_update() -> io::Result<()> {
    let (_temp, mut request) = fixture()?;
    request.mode = Mode::Update;
    request.quick_mode = false;
    let source = request.source.join("file");
    let dest = request.destination.join("file");
    let stamp = filetime::FileTime::from_unix_time(1_700_000_000, 123_456_789);
    for (path, bytes) in [(&source, b"wanted"), (&dest, b"stale!")] {
        fs::write(path, b"identical")?;
        sys::setxattr(path, "user.whisk", bytes, XattrFlags::empty())?;
        filetime::set_file_mtime(path, stamp)?;
    }
    let ino = dest.metadata()?.ino();
    let review = request.compare(&Cancellation::default())?;
    assert_eq!(review.page(0, 1)?[0].action, Action::Metadata);
    let job = review.approve_sync(
        &request,
        SyncAuthorization {
            quiescent: true,
            ..Default::default()
        },
    )?;
    let outcome = job.execute(&request, &request.source.with_file_name("private"))?;
    assert!(outcome.complete());
    assert_eq!(outcome.published_bytes, 0);
    assert_eq!(dest.metadata()?.ino(), ino);
    assert_eq!(dest.metadata()?.modified()?, source.metadata()?.modified()?);
    assert_eq!(attr(&dest, "user.whisk")?, b"wanted");
    assert_eq!(fs::read(&dest)?, b"identical");
    assert_eq!(
        request.compare(&Cancellation::default())?.page(0, 1)?[0].action,
        Action::Skip
    );
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn darwin_preserves_fork_acls_flags_and_link_metadata_without_touching_target() -> io::Result<()> {
    use std::os::macos::fs::MetadataExt;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    let (_temp, request) = fixture()?;
    let src = &request.source;
    let target = src.with_file_name("outside");
    fs::write(&target, b"outside")?;
    sys::setxattr(&target, "user.whisk", b"untouched", XattrFlags::empty())?;
    let before = target.metadata()?;
    fs::create_dir(src.join("dir"))?;
    fs::write(src.join("dir/file"), b"payload")?;
    symlink(&target, src.join("dir/link"))?;
    symlink("missing", src.join("dir/dangling"))?;
    let fork = (0..800_001).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    sys::setxattr(
        src.join("dir/file"),
        "com.apple.ResourceFork",
        &fork,
        XattrFlags::empty(),
    )?;
    let names = ["dir", "dir/file", "dir/link", "dir/dangling"];
    for name in names {
        let path = src.join(name);
        sys::lsetxattr(&path, "user.whisk", name.as_bytes(), XattrFlags::empty())?;
        assert!(Command::new("/bin/chmod")
            .args(["-h", "+a", "everyone allow readattr,readextattr"])
            .arg(&path)
            .status()?
            .success());
        assert!(Command::new("/usr/bin/chflags")
            .args(["-h", "hidden,nodump"])
            .arg(&path)
            .status()?
            .success());
    }
    copy(&request)?;
    let acl = |path: &Path| -> io::Result<Vec<String>> {
        let out = Command::new("/bin/ls").arg("-lde").arg(path).output()?;
        assert!(out.status.success());
        Ok(String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .skip(1)
            .map(str::to_owned)
            .collect())
    };
    for name in names {
        let from = src.join(name);
        let to = request.destination.join(name);
        assert_eq!(attr(&to, "user.whisk")?, name.as_bytes());
        let original = acl(&from)?;
        assert_eq!(original.len(), 1);
        assert_eq!(acl(&to)?, original);
        let stat = to.symlink_metadata()?;
        assert_eq!(stat.st_flags(), libc::UF_HIDDEN | libc::UF_NODUMP);
        assert_eq!(stat.modified()?, from.symlink_metadata()?.modified()?);
        assert_eq!(stat.st_mode(), from.symlink_metadata()?.st_mode());
    }
    assert_eq!(
        attr(
            &request.destination.join("dir/file"),
            "com.apple.ResourceFork"
        )?,
        fork
    );
    assert_eq!(fs::read_link(request.destination.join("dir/link"))?, target);
    assert_eq!(
        fs::read_link(request.destination.join("dir/dangling"))?,
        Path::new("missing")
    );
    assert_eq!(attr(&target, "user.whisk")?, b"untouched");
    assert_eq!(target.metadata()?.st_ctime(), before.st_ctime());
    assert_eq!(target.metadata()?.st_ctime_nsec(), before.st_ctime_nsec());
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn document_tracking_is_local_to_each_file() -> io::Result<()> {
    use std::os::macos::fs::MetadataExt;
    let (_temp, mut request) = fixture()?;
    let src = request.source.join("document");
    let dst = request.destination.join("document");
    let flags = |path: &Path, bits: u32| -> io::Result<()> {
        assert!(std::process::Command::new("/usr/bin/chflags")
            .arg(format!("{bits:o}"))
            .arg(path)
            .status()?
            .success());
        assert_eq!(path.metadata()?.st_flags(), bits);
        Ok(())
    };
    fs::write(&src, b"tracked document")?;
    flags(&src, libc::UF_TRACKED | libc::UF_HIDDEN)?;
    copy(&request)?;
    assert_eq!(
        src.metadata()?.st_flags(),
        libc::UF_TRACKED | libc::UF_HIDDEN
    );
    assert_eq!(dst.metadata()?.st_flags(), libc::UF_HIDDEN);
    request.mode = Mode::Update;
    request.quick_mode = false;
    assert_eq!(
        request.compare(&Cancellation::default())?.page(0, 1)?[0].action,
        Action::Skip
    );
    flags(&src, libc::UF_NODUMP)?;
    flags(&dst, libc::UF_TRACKED | libc::UF_HIDDEN)?;
    let review = request.compare(&Cancellation::default())?;
    assert_eq!(review.page(0, 1)?[0].action, Action::Metadata);
    let job = review.approve_sync(
        &request,
        SyncAuthorization {
            quiescent: true,
            ..Default::default()
        },
    )?;
    let receipt = job.execute(&request, &request.source.with_file_name("private"))?;
    assert!(receipt.complete());
    assert_eq!(receipt.published_bytes, 0);
    assert_eq!(
        dst.metadata()?.st_flags(),
        libc::UF_TRACKED | libc::UF_NODUMP
    );
    assert_eq!(src.metadata()?.st_flags(), libc::UF_NODUMP);
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn rejects_unsafe_flags_before_publication() -> io::Result<()> {
    let (_temp, request) = fixture()?;
    let path = request.source.join("dir");
    fs::create_dir(&path)?;
    assert!(std::process::Command::new("/usr/bin/chflags")
        .arg("opaque")
        .arg(path)
        .status()?
        .success());
    let error = copy(&request).unwrap_err().to_string();
    assert!(error.contains("source/dir"), "{error}");
    assert!(error.contains("0x00000008"), "{error}");
    assert!(!request.destination.join("dir").try_exists()?);
    Ok(())
}
