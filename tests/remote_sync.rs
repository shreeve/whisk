//! Disposable private-helper tests. `scripts/check-remote-sync.py` repeats
//! the same checks through a real SSH server with ephemeral keys.
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, FileExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use whisk::job::Cancellation;
use whisk::sync::remote::{Direction, Endpoint, Route};
use whisk::sync::{Action, Mode, Reason, Request, Scope, SyncAuthorization};
use whisk::Transport;

fn endpoint(direction: Direction) -> Endpoint {
    Endpoint {
        host: "127.0.0.1".into(),
        helper: PathBuf::from(env!("CARGO_BIN_EXE_whisk-engine")),
        control: None,
        route: Route::Ssh,
        direction,
    }
}

#[test]
fn packaged_peer_cannot_dispatch_standalone_copy() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    fs::write(temp.path().join("original"), b"keep")?;
    let peer = env!("CARGO_BIN_EXE_whisk-engine");
    for args in [
        &["--help"][..],
        &["--whisk-protocol"],
        &["--whisk-peer"],
        &["--whisk-channel"],
        &["original", "copy"],
        &["--whisk-engine-protocol", "extra"],
    ] {
        let result = Command::new(peer)
            .current_dir(temp.path())
            .args(args)
            .output()?;
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty());
    }
    assert!(!temp.path().join("copy").try_exists()?);
    let protocol = |bin| Command::new(bin).arg("--whisk-engine-protocol").output();
    let result = protocol(peer)?;
    assert!(result.status.success());
    assert_eq!(result.stdout, protocol(env!("CARGO_BIN_EXE_whisk"))?.stdout);
    Ok(())
}

#[cfg(target_os = "macos")]
fn metadata_rounds(req: &mut Request, endpoint: &Endpoint, recovery: &Path) -> io::Result<()> {
    use filetime::{set_symlink_file_times, FileTime};
    use rustix::fs::{lgetxattr, lsetxattr, XattrFlags};
    use std::os::macos::fs::MetadataExt;

    let token = Cancellation::default();
    let time = FileTime::from_unix_time(1_700_000_000, 123_456_789);
    let src = &req.source;
    let dst = &req.destination;
    req.quick_mode = false;
    let names = ["acl", "empty", "flags", "fork", "literal"];
    for root in [src, dst] {
        for name in names {
            let path = root.join(name);
            match name {
                "literal" => symlink("missing/target", &path)?,
                "empty" => fs::write(&path, b"")?,
                _ => fs::write(&path, b"unchanged")?,
            }
        }
    }
    assert!(Command::new("/bin/chmod")
        .args(["+a", "everyone allow readattr"])
        .arg(src.join("acl"))
        .status()?
        .success());
    assert!(Command::new("/usr/bin/chflags")
        .arg("hidden,nodump")
        .arg(dst.join("flags"))
        .status()?
        .success());
    for name in ["empty", "literal", "fork"] {
        let key = if name == "fork" {
            "com.apple.ResourceFork"
        } else {
            "user.whisk"
        };
        lsetxattr(src.join(name), key, b"new", XattrFlags::empty())?;
        lsetxattr(dst.join(name), key, b"old", XattrFlags::empty())?;
    }
    for root in [src, dst] {
        for name in names {
            set_symlink_file_times(root.join(name), time, time)?;
        }
    }
    req.scope = Scope::Selected(names.map(Into::into).into());
    let review = endpoint.compare(req, &token)?;
    let rows = review.page(0, 10)?;
    assert_eq!(rows, req.compare(&token)?.page(0, 10)?);
    assert_eq!(rows.len(), names.len());
    assert!(
        rows.iter().all(|row| row.action == Action::Metadata),
        "{rows:?}"
    );
    let consent = SyncAuthorization {
        quiescent: true,
        ..Default::default()
    };
    assert!(review
        .approve_sync(req, consent)?
        .execute(req, recovery)?
        .complete());
    let acl = |root: &Path| -> io::Result<Vec<String>> {
        let out = Command::new("/bin/ls")
            .arg("-lde")
            .arg(root.join("acl"))
            .output()?;
        assert!(out.status.success());
        Ok(String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .skip(1)
            .map(str::to_owned)
            .collect())
    };
    assert_eq!(acl(src)?.len(), 1);
    assert_eq!(acl(src)?, acl(dst)?);
    assert_eq!(dst.join("flags").metadata()?.st_flags(), 0);
    assert_eq!(
        fs::read_link(dst.join("literal"))?,
        Path::new("missing/target")
    );
    for (name, key) in [
        ("empty", "user.whisk"),
        ("literal", "user.whisk"),
        ("fork", "com.apple.ResourceFork"),
    ] {
        let mut value = [0; 3];
        assert_eq!(lgetxattr(dst.join(name), key, &mut value[..])?, 3);
        assert_eq!(&value, b"new");
    }
    let rows = endpoint.compare(req, &token)?.page(0, 10)?;
    assert_eq!(rows.len(), names.len());
    assert!(rows.iter().all(|row| row.action == Action::Skip));

    // Opaque is a valid listing flag but fails portable metadata capture.
    // Every mismatch must retire before either endpoint reads attributes.
    let mib = 1 << 20;
    for (name, size, edit, reason) in [
        ("head", mib, 0, Reason::HeadMismatch),
        ("tail", 16 * mib, 16 * mib - 1, Reason::TailMismatch),
        ("middle", 16 * mib, mib, Reason::ContentMismatch),
    ] {
        for root in [src, dst] {
            let path = root.join(name);
            let file = fs::File::create(&path)?;
            file.set_len(size)?;
            file.write_all_at(if root == src { b"a" } else { b"b" }, edit)?;
            assert!(Command::new("/usr/bin/chflags")
                .arg("opaque")
                .arg(&path)
                .status()?
                .success());
            set_symlink_file_times(path, time, time)?;
        }
        req.scope = Scope::Selected(vec![name.into()]);
        let row = endpoint.compare(req, &token)?.page(0, 1)?.pop().unwrap();
        assert_eq!((row.action, row.reason), (Action::Replace, reason));
    }
    let path = dst.join("middle");
    fs::OpenOptions::new()
        .write(true)
        .open(&path)?
        .write_all_at(b"a", mib)?;
    set_symlink_file_times(path, time, time)?;
    assert!(endpoint.compare(req, &token).is_err());
    Ok(())
}

fn interrupted_copy(base: &Path, mut endpoint: Endpoint) -> io::Result<()> {
    let src = base.join("source");
    let dst = base.join("destination");
    let recovery = base.join("recovery");
    for path in [&src, &dst, &recovery] {
        fs::create_dir_all(path)?;
    }
    fs::set_permissions(&recovery, fs::Permissions::from_mode(0o700))?;
    fs::write(src.join("visible"), b"published")?;
    assert!(Command::new("mkfifo")
        .arg(src.join("skip\npipe"))
        .status()?
        .success());
    let mut req = Request::new(&src, &dst, Scope::All);
    req.mode = Mode::Copy;
    let job = endpoint
        .compare(&req, &Cancellation::default())?
        .approve_copy(&req)?;
    let id = job.id().to_owned();
    let committed = job.execute(&req, &recovery)?;
    assert!(committed.complete());
    if endpoint.direction == Direction::Pull {
        // Recovery on the receiving Mac must work offline.
        endpoint.host.clear();
    }
    assert!(endpoint
        .acknowledge_interrupted_copy(&dst, &recovery, &id, &committed)
        .is_err());

    let pending = recovery.join(".whisk-transaction");
    let receipt = recovery.join(format!(".whisk-complete-{id}"));
    fs::create_dir(&pending)?;
    fs::set_permissions(&pending, fs::Permissions::from_mode(0o700))?;
    for log in ["intent", "installed"] {
        fs::copy(receipt.join(log), pending.join(log))?;
    }
    assert!(endpoint.inspect_copy(&dst, &recovery, &id).is_err());
    assert!(endpoint
        .inspect_recovery(&dst, &recovery, &id, &Cancellation::default())
        .is_err());
    fs::rename(&pending, base.join("duplicate"))?;
    // Recreate the two crash boundaries after publication, either side of
    // flushing the installed record. Both inspections have identical counts.
    fs::rename(receipt, &pending)?;
    // A second client has no saved preferences. The interlock identifies the
    // outstanding journal and must not replace it with the attempted job.
    fs::write(src.join("later"), b"deferred")?;
    let mut next = req.clone();
    next.scope = Scope::Selected(vec!["later".into()]);
    let error = if endpoint.direction == Direction::Pull {
        next.compare(&Cancellation::default())?
            .approve_copy(&next)?
            .execute(&next, &recovery)
    } else {
        endpoint
            .compare(&next, &Cancellation::default())?
            .approve_copy(&next)?
            .execute(&next, &recovery)
    }
    .unwrap_err();
    assert!(error.to_string().contains(&id), "{error}");
    assert!(!dst.join("later").try_exists()?);
    let installed = pending.join("installed");
    let log = fs::read(&installed)?;
    fs::write(&installed, [])?;
    let stale = endpoint.inspect_copy(&dst, &recovery, &id)?;
    fs::write(&installed, &log)?;
    let live = endpoint.inspect_copy(&dst, &recovery, &id)?;
    for state in [&stale, &live] {
        assert!(!state.complete());
        assert_eq!((state.published, state.staged, state.uncertain), (1, 0, 0));
        assert_eq!(state.skipped.len(), 1);
        assert_eq!(state.skipped[0].path, Path::new("skip\npipe"));
    }
    assert_ne!(stale, live);
    assert!(endpoint
        .acknowledge_interrupted_copy(&dst, &recovery, &id, &stale)
        .is_err());
    let mut altered = live.clone();
    altered.skipped.clear();
    assert!(endpoint
        .acknowledge_interrupted_copy(&dst, &recovery, &id, &altered)
        .is_err());
    assert_eq!(fs::read(&installed)?, log);
    let saved = base.join("saved-installed");
    fs::rename(&installed, &saved)?;
    fs::copy(&saved, &installed)?;
    assert!(endpoint
        .acknowledge_interrupted_copy(&dst, &recovery, &id, &live)
        .is_err());
    let live = endpoint.inspect_copy(&dst, &recovery, &id)?;
    endpoint.acknowledge_interrupted_copy(&dst, &recovery, &id, &live)?;
    assert!(!pending.try_exists()?);
    assert_eq!(
        fs::read(recovery.join(format!(".whisk-interrupted-{id}/installed")))?,
        log
    );
    assert_eq!(fs::read(dst.join("visible"))?, b"published");
    assert!(live.pending);
    let mut archived = live.clone();
    archived.pending = false;
    assert_eq!(endpoint.inspect_copy(&dst, &recovery, &id)?, archived);
    assert!(endpoint
        .acknowledge_interrupted_copy(&dst, &recovery, &id, &live)
        .is_err());
    Ok(())
}

// Force a short APFS hole that survives closing the fixture. Ordinary
// positional writes alone can leave a fully allocated test file.
#[cfg(target_os = "macos")]
fn short_hole(file: &fs::File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let hole = libc::fpunchhole_t {
        fp_flags: 0,
        reserved: 0,
        fp_offset: 4096,
        fp_length: 4096,
    };
    file.sync_data()?;
    // SAFETY: file and range remain live for the call.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PUNCHHOLE, &hole) } != 0 {
        return Err(io::Error::last_os_error());
    }
    file.sync_data()?;
    assert_short_hole(file)
}

#[cfg(target_os = "macos")]
fn assert_short_hole(file: &fs::File) -> io::Result<()> {
    use rustix::fs::{seek, SeekFrom};
    assert_eq!(seek(file, SeekFrom::Hole(0))?, 4096);
    assert_eq!(seek(file, SeekFrom::Data(4096))?, 8192);
    Ok(())
}

fn round_trip(base: &Path, endpoint: Endpoint) -> io::Result<()> {
    let (src, dst, recovery) = (
        base.join("source"),
        base.join("destination"),
        base.join("recovery"),
    );
    for p in [&src, &dst, &recovery] {
        fs::create_dir_all(p)?;
    }
    fs::set_permissions(&recovery, fs::Permissions::from_mode(0o700))?;
    let token = Cancellation::default();
    let raw = OsStr::from_bytes(b"raw-'\n-$(false)");
    fs::create_dir(src.join("sub"))?;
    fs::write(src.join("sub").join(raw), b"reviewed")?;
    fs::set_permissions(src.join("sub").join(raw), fs::Permissions::from_mode(0o640))?;
    symlink("../dangling//target", src.join("sub/link"))?;
    fs::write(src.join("skip"), b"private")?;
    fs::write(src.join("hard"), b"two names")?;
    fs::hard_link(src.join("hard"), src.join("sub/other"))?;
    let large = vec![0x59; 8 * 1024 * 1024 + 73];
    fs::write(src.join("bulk"), &large)?;
    let sparse = fs::File::create(src.join("sparse"))?;
    sparse.set_len(4 * 1024 * 1024)?;
    sparse.write_all_at(b"first", 0)?;
    sparse.write_all_at(b"second", 2 * 1024 * 1024)?;
    sparse.sync_all()?;
    #[cfg(target_os = "macos")]
    {
        sparse.write_all_at(b"third", 8192)?;
        short_hole(&sparse)?;
    }
    // Short gaps can be filled during APFS writeback. Exercise a real
    // leading, interior, and trailing hole and check them after close.
    const GAP: u64 = 40 << 20;
    let holes = fs::File::create(src.join("holes"))?;
    holes.set_len(3 * GAP)?;
    holes.write_all_at(b"first", GAP)?;
    holes.write_all_at(b"second", 2 * GAP)?;
    drop(holes);
    // Long names force a split by encoded byte count within a writer batch.
    let names: Vec<_> = (0..141).map(|i| format!("sub/{i:0200}")).collect();
    for (i, name) in names.iter().enumerate() {
        fs::write(src.join(name), format!("payload {i}"))?;
    }
    #[cfg(target_os = "linux")]
    fs::write(src.join(OsStr::from_bytes(b"raw-\xff")), b"literal")?;
    let mut req = Request::new(&src, &dst, Scope::All);
    req.mode = Mode::Copy;
    req.excluded.push("skip".into());
    req.verify_content = true;
    let review = endpoint.compare(&req, &token)?;
    assert_eq!(review.transport(), Transport::Ssh(1));
    assert_eq!(fs::read_dir(&dst)?.count(), 0);
    let approved = review.approve_copy(&req)?;
    let id = approved.id().to_owned();
    let result = approved.execute(&req, &recovery)?;
    assert!(result.complete());
    assert_eq!(endpoint.inspect_copy(&dst, &recovery, &id)?, result);
    assert_eq!(fs::read(dst.join("bulk"))?, large);
    for (i, name) in names.iter().enumerate() {
        assert_eq!(fs::read(dst.join(name))?, format!("payload {i}").as_bytes());
    }
    assert_eq!(fs::read(dst.join("sparse"))?, fs::read(src.join("sparse"))?);
    #[cfg(target_os = "macos")]
    assert_short_hole(&fs::File::open(dst.join("sparse"))?)?;
    let copied = fs::metadata(dst.join("sparse"))?;
    if sparse.metadata()?.blocks() * 512 < copied.len() {
        assert!(copied.blocks() * 512 < copied.len());
    }
    {
        use rustix::fs::{seek, SeekFrom};
        let original = fs::File::open(src.join("holes"))?;
        let copied = fs::File::open(dst.join("holes"))?;
        assert_eq!(copied.metadata()?.len(), 3 * GAP);
        assert_eq!(seek(&original, SeekFrom::Data(0))?, GAP);
        for offset in [0, GAP, GAP + GAP / 2, 2 * GAP, 3 * GAP - 8] {
            for at in [SeekFrom::Data(offset), SeekFrom::Hole(offset)] {
                assert_eq!(seek(&copied, at), seek(&original, at));
            }
            let mut expected = [0; 8];
            let mut actual = [0; 8];
            original.read_exact_at(&mut expected, offset)?;
            copied.read_exact_at(&mut actual, offset)?;
            assert_eq!(actual, expected);
        }
    }
    #[cfg(target_os = "linux")]
    assert_eq!(
        fs::read(dst.join(OsStr::from_bytes(b"raw-\xff")))?,
        b"literal"
    );
    assert_eq!(fs::read(dst.join("sub").join(raw))?, b"reviewed");
    assert_eq!(
        fs::metadata(dst.join("sub").join(raw))?.mode() & 0o777,
        0o640
    );
    assert_eq!(
        fs::metadata(dst.join("sub").join(raw))?.modified()?,
        fs::metadata(src.join("sub").join(raw))?.modified()?
    );
    assert_eq!(
        fs::read_link(dst.join("sub/link"))?.as_os_str().as_bytes(),
        b"../dangling//target"
    );
    assert_eq!(
        fs::metadata(dst.join("hard"))?.ino(),
        fs::metadata(dst.join("sub/other"))?.ino()
    );
    assert!(!dst.join("skip").exists());

    // The aliases are separated by more than one recovery evidence block.
    // Rewrite identical bytes and restore mtime: only the inode version drifts.
    let linked = dst.join("hard");
    let modified = filetime::FileTime::from_last_modification_time(&fs::metadata(&linked)?);
    fs::write(&linked, b"two names")?;
    filetime::set_file_mtime(&linked, modified)?;
    let report = endpoint.inspect_recovery(&dst, &recovery, &id, &token)?;
    assert!(report.entries.spilled());
    assert_eq!(report.outcome.uncertain, 2);
    assert_eq!(report.outcome.published, result.published - 2);
    assert_eq!(report.outcome.published_bytes, result.published_bytes - 18);
    let aliases = report.entries.page(0, 2)?;
    assert_eq!(aliases[0].path, Path::new("hard"));
    assert_eq!(aliases[1].path, Path::new("sub/other"));
    assert!(aliases.iter().all(|row| row.state == "Uncertain"));

    // A selected tree spans several ordered DATA batches. Include empty,
    // sparse, and dense payloads, and make every metadata record distinct.
    let tree = src.join("intent");
    fs::create_dir(&tree)?;
    let attr = "user.whisk_order";
    for i in 0..267 {
        let name = tree.join(format!("f{i:03}"));
        let data = vec![i as u8; [0, 1, 4096, 65536][i % 4]];
        fs::write(&name, data)?;
        if i == 50 {
            fs::File::create(&name)?.set_len(65536)?;
        }
        #[cfg(target_os = "macos")]
        if i == 51 {
            short_hole(&fs::OpenOptions::new().write(true).open(&name)?)?;
        }
        rustix::fs::setxattr(
            &name,
            attr,
            &i.to_be_bytes(),
            rustix::fs::XattrFlags::empty(),
        )?;
    }
    symlink("outside//missing", tree.join("link"))?;
    req.scope = Scope::Selected(vec!["intent".into()]);
    let approved = endpoint.compare(&req, &token)?.approve_copy(&req)?;
    let id = approved.id().to_owned();
    fs::remove_file(tree.join("f034"))?;
    let result = approved.execute(&req, &recovery)?;
    assert!(result.complete());
    assert_eq!(result.published, 268);
    assert_eq!(result.skipped.len(), 1);
    assert_eq!(endpoint.inspect_copy(&dst, &recovery, &id)?, result);
    assert_eq!(
        fs::read_link(dst.join("intent/link"))?
            .as_os_str()
            .as_bytes(),
        b"outside//missing"
    );
    for i in 0usize..267 {
        let name = format!("intent/f{i:03}");
        let copied = dst.join(&name);
        if i == 34 {
            assert!(!copied.try_exists()?);
            continue;
        }
        assert_eq!(fs::read(&copied)?, fs::read(src.join(&name))?);
        #[cfg(target_os = "macos")]
        if i == 51 {
            assert_short_hole(&fs::File::open(&copied)?)?;
        }
        let mut value = [0; 8];
        assert_eq!(rustix::fs::getxattr(&copied, attr, &mut value[..])?, 8);
        assert_eq!(value, i.to_be_bytes());
        assert_eq!(
            fs::metadata(&copied)?.modified()?,
            fs::metadata(src.join(name))?.modified()?
        );
    }

    // Unlink while DATA is in flight. The peer must finish this frame and
    // continue the same ordered batch with the following file.
    let volatile = src.join("volatile");
    {
        use std::io::Write;
        let mut f = fs::File::create(&volatile)?;
        for _ in 0..8 {
            f.write_all(&large)?;
        }
    }
    fs::write(src.join("z-last"), b"kept")?;
    req.scope = Scope::Selected(vec!["volatile".into(), "z-last".into()]);
    let approved = endpoint.compare(&req, &token)?.approve_copy(&req)?;
    let comparison = token.progress();
    assert_eq!(comparison.phase, whisk::job::Phase::Preparing);
    assert_eq!((comparison.entries, comparison.published), (2, 0));
    let first = recovery.join(format!(".whisk-preparing-{}/0", approved.id()));
    let result = std::thread::scope(|scope| -> io::Result<_> {
        let watcher = scope.spawn(|| -> io::Result<()> {
            let start = std::time::Instant::now();
            while !first.metadata().is_ok_and(|m| m.len() > 0) {
                if start.elapsed().as_secs() > 10 {
                    return Err(io::Error::other("missing private stage"));
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            fs::remove_file(&volatile)
        });
        let result = approved.execute(&req, &recovery);
        watcher.join().unwrap()?;
        result
    })?;
    assert!(result.complete());
    assert_eq!(
        (
            result.published,
            result.published_bytes,
            result.skipped.len()
        ),
        (1, 4, 1)
    );
    assert_eq!(result.skipped[0].path, Path::new("volatile"));
    let progress = token.progress();
    assert_eq!(progress.phase, whisk::job::Phase::Verifying);
    assert_eq!(
        (
            progress.entries,
            progress.published,
            progress.processed,
            progress.bytes
        ),
        (1, 1, 4, 4)
    );
    assert!(!dst.join("volatile").try_exists()?);
    assert_eq!(fs::read(dst.join("z-last"))?, b"kept");

    // Change the first bytes after the receiver has already written them.
    // A same-inode edit gets one private retry. An append exceeds the
    // reviewed budget and must be reported without stopping the next file.
    for name in ["edited", "growing", "truncated", "repeated"] {
        let next = format!("z-{name}");
        let path = src.join(name);
        let input = fs::File::create(&path)?;
        for i in 0..8 {
            input.write_all_at(&large, i * large.len() as u64)?;
        }
        let length = input.metadata()?.len();
        fs::write(src.join(&next), b"next")?;
        req.scope = Scope::Selected(vec![name.into(), next.clone().into()]);
        let approved = endpoint.compare(&req, &token)?.approve_copy(&req)?;
        let first = recovery.join(format!(".whisk-preparing-{}/0", approved.id()));
        let result = std::thread::scope(|scope| -> io::Result<_> {
            let watcher = scope.spawn(|| -> io::Result<()> {
                let start = std::time::Instant::now();
                while !first.metadata().is_ok_and(|m| m.len() > 0) {
                    if start.elapsed().as_secs() > 10 {
                        return Err(io::Error::other("missing private edit stage"));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                match name {
                    "truncated" => input.set_len(0),
                    "growing" => input.write_all_at(b"edit", length),
                    "repeated" => {
                        // Keep the old slot open so the filesystem cannot
                        // reuse its identity for the retry.
                        let original = fs::File::open(&first)?;
                        let inode = original.metadata()?.ino();
                        input.write_all_at(b"edit", 0)?;
                        while !first
                            .metadata()
                            .is_ok_and(|m| m.ino() != inode && m.len() > 0)
                        {
                            if start.elapsed().as_secs() > 15 {
                                return Err(io::Error::other("missing retry stage"));
                            }
                            std::thread::sleep(std::time::Duration::from_millis(1));
                        }
                        input.write_all_at(b"more", 0)
                    }
                    _ => input.write_all_at(b"edit", 0),
                }
            });
            let result = approved.execute(&req, &recovery);
            watcher.join().unwrap()?;
            result
        })?;
        assert!(result.complete());
        assert_eq!(fs::read(dst.join(next))?, b"next");
        if name != "edited" {
            assert_eq!((result.published, result.published_bytes), (1, 4));
            assert_eq!((result.planned, result.bytes_to_copy), (1, 4));
            let progress = token.progress();
            assert_eq!(
                (
                    progress.entries,
                    progress.bytes,
                    progress.processed,
                    progress.published
                ),
                (1, 4, 4, 1)
            );
            assert_eq!(result.skipped.len(), 1);
            assert_eq!(result.skipped[0].kind, "changed source");
            assert_eq!(result.skipped[0].path, Path::new(name));
            assert!(!dst.join(name).try_exists()?);
        } else {
            assert_eq!((result.published, result.published_bytes), (2, length + 4));
            assert!(result.skipped.is_empty());
            assert_eq!(fs::read(dst.join(name))?, fs::read(&path)?);
        }
    }

    // Edit a staged file and the next queued file while a large middle
    // payload is in flight. Neither edit permits reordering the batch.
    for queued in [false, true] {
        let prefix = if queued { "queued" } else { "sealed" };
        let names = ["a", "b", "c"].map(|n| format!("{prefix}-{n}"));
        let changed = if queued { 2 } else { 0 };
        fs::write(src.join(&names[0]), b"start")?;
        fs::copy(src.join("edited"), src.join(&names[1]))?;
        fs::write(src.join(&names[2]), b"after")?;
        req.scope = Scope::Selected(names.iter().map(Into::into).collect());
        let approved = endpoint.compare(&req, &token)?.approve_copy(&req)?;
        let id = approved.id().to_owned();
        let mid = recovery.join(format!(".whisk-preparing-{id}/1"));
        let outcome = std::thread::scope(|scope| -> io::Result<_> {
            let watcher = scope.spawn(|| -> io::Result<()> {
                let start = std::time::Instant::now();
                while !mid.metadata().is_ok_and(|m| m.len() > 0) {
                    if start.elapsed().as_secs() > 10 {
                        return Err(io::Error::other("missing middle stage"));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                let file = fs::OpenOptions::new()
                    .write(true)
                    .open(src.join(&names[changed]))?;
                file.write_all_at(b"edits", 0)
            });
            let result = approved.execute(&req, &recovery);
            watcher.join().unwrap()?;
            result
        })?;
        assert!(outcome.complete());
        assert_eq!(endpoint.inspect_copy(&dst, &recovery, &id)?, outcome);
        if queued {
            assert!(outcome.skipped.is_empty());
            assert_eq!(fs::read(dst.join(&names[0]))?, b"start");
            assert_eq!(fs::read(dst.join(&names[2]))?, b"edits");
        } else {
            assert_eq!(outcome.skipped.len(), 1);
            assert_eq!(outcome.skipped[0].kind, "changed source");
            assert_eq!(outcome.skipped[0].path, Path::new(&names[0]));
            assert!(!dst.join(&names[0]).try_exists()?);
            assert_eq!(fs::read(dst.join(&names[2]))?, b"after");
        }
    }

    // Only the extended attribute changes. The data decision must still
    // report QuickMatch on precise volumes, with zero decision reads.
    req.mode = Mode::Update;
    req.scope = Scope::Selected(vec!["bulk".into()]);
    let attr = "user.whisk_fixture";
    let file = fs::File::open(src.join("bulk"))?;
    let before = fs::metadata(dst.join("bulk"))?;
    rustix::fs::fsetxattr(&file, attr, b"value", rustix::fs::XattrFlags::empty())?;
    let review = endpoint.compare(&req, &token)?;
    let row = review.page(0, 1)?.pop().unwrap();
    assert_eq!(row.action, Action::Metadata);
    if review.summary().quick_mode_available {
        assert_eq!(
            (row.reason, row.bytes_read_per_side),
            (Reason::QuickMatch, 0)
        );
    }
    assert_eq!(req.compare(&token)?.page(0, 1)?[0], row);
    let consent = SyncAuthorization {
        quiescent: true,
        ..Default::default()
    };
    assert!(review
        .approve_sync(&req, consent)?
        .execute(&req, &recovery)?
        .complete());
    let restored = fs::File::open(dst.join("bulk"))?;
    let mut value = [0u8; 5];
    assert_eq!(
        rustix::fs::fgetxattr(&restored, attr, &mut value[..])?,
        value.len()
    );
    assert_eq!(&value, b"value");
    assert_eq!(restored.metadata()?.ino(), before.ino());

    let inode = fs::metadata(dst.join("hard"))?.ino();
    fs::hard_link(src.join("hard"), base.join("outside-selection"))?;
    rustix::fs::setxattr(
        src.join("hard"),
        attr,
        b"shared",
        rustix::fs::XattrFlags::empty(),
    )?;
    req.scope = Scope::Selected(vec!["sub".into(), "hard".into()]);
    let review = endpoint.compare(&req, &token)?;
    assert_eq!(review.summary().bytes_to_copy, 0);
    let result = review
        .approve_sync(&req, consent)?
        .execute(&req, &recovery)?;
    assert!(result.complete());
    for name in ["hard", "sub/other"] {
        let file = fs::File::open(dst.join(name))?;
        assert_eq!(file.metadata()?.ino(), inode);
        let mut bytes = [0; 6];
        assert_eq!(
            rustix::fs::fgetxattr(&file, attr, &mut bytes[..])?,
            bytes.len()
        );
        assert_eq!(&bytes, b"shared");
    }

    #[cfg(target_os = "macos")]
    metadata_rounds(&mut req, &endpoint, &recovery)?;

    for path in [&src, &dst] {
        fs::create_dir(path.join("batch"))?;
        for i in 0..1100 {
            let file = path.join(format!("batch/{i}"));
            fs::write(&file, format!("file {i}"))?;
            // Equal stamps force several full attribute batches. Only the
            // last numbered name in lexical order needs an update.
            let value = if i == 99 && path == &dst {
                b"old"
            } else {
                b"new"
            };
            rustix::fs::setxattr(&file, attr, value, rustix::fs::XattrFlags::empty())?;
            filetime::set_file_mtime(&file, filetime::FileTime::from_unix_time(1_700_000_000, 1))?;
        }
        fs::write(path.join("batch/large"), vec![42u8; 1024 * 1024])?;
        fs::write(path.join("batch/swapped"), b"file")?;
    }
    fs::remove_file(src.join("batch/swapped"))?;
    symlink("large", src.join("batch/swapped"))?;
    fs::write(dst.join("batch/large"), vec![43u8; 1024 * 1024])?;
    fs::write(dst.join("batch/extra"), b"remove")?;
    fs::write(dst.join("protected"), b"outside scope")?;
    req.mode = Mode::Mirror;
    req.scope = Scope::Selected(vec!["batch".into()]);
    req.quick_mode = false;
    let local = req.compare(&token)?;
    let review = endpoint.compare(&req, &token)?;
    assert_eq!(local.page(0, 1024)?, review.page(0, 1024)?);
    assert!(review.len() > 1024);
    assert_eq!(local.page(1024, 1024)?, review.page(1024, 1024)?);
    let changed = review
        .rows()
        .find_map(|row| {
            let row = row.unwrap();
            (row.path == Path::new("batch/99")).then_some(row)
        })
        .unwrap();
    assert_eq!(
        (changed.action, changed.reason),
        (Action::Metadata, Reason::ContentEqual)
    );
    assert_eq!(review.summary().deletions, 1);
    assert!(review
        .rows()
        .any(|r| r.unwrap().reason == Reason::HeadMismatch));
    let consent = SyncAuthorization {
        quiescent: true,
        deletions: 1,
        confirm_empty: false,
    };
    let result = review
        .approve_sync(&req, consent)?
        .execute(&req, &recovery)?;
    assert!(result.complete());
    assert_eq!(fs::read(dst.join("batch/large"))?, vec![42u8; 1024 * 1024]);
    let mut copied = [0; 3];
    assert_eq!(
        rustix::fs::getxattr(dst.join("batch/99"), attr, &mut copied[..])?,
        3
    );
    assert_eq!(&copied, b"new");
    assert_eq!(
        fs::read_link(dst.join("batch/swapped"))?,
        PathBuf::from("large")
    );
    assert_eq!(fs::read(dst.join("protected"))?, b"outside scope");
    assert!(!dst.join("batch/extra").exists());

    // Check full and partial absence batches, including a whole missing
    // subtree. A late name in the final partial batch must prevent *all*
    // displacements, even when it is a dangling link.
    fs::create_dir(dst.join("batch/obsolete"))?;
    for i in 0..259 {
        fs::write(dst.join(format!("batch/obsolete/{i:03}")), b"retain")?;
        fs::write(dst.join(format!("batch/z{i:03}")), b"retain")?;
    }
    let consent = SyncAuthorization {
        deletions: 519,
        ..consent
    };
    let review = endpoint.compare(&req, &token)?;
    assert_eq!(review.summary().deletions, 519);
    let approved = review.approve_sync(&req, consent)?;
    symlink("missing", src.join("batch/z258"))?;
    assert!(approved.execute(&req, &recovery).is_err());
    for i in 0..259 {
        assert_eq!(
            fs::read(dst.join(format!("batch/obsolete/{i:03}")))?,
            b"retain"
        );
        assert_eq!(fs::read(dst.join(format!("batch/z{i:03}")))?, b"retain");
    }
    fs::remove_file(src.join("batch/z258"))?;
    assert!(endpoint
        .compare(&req, &token)?
        .approve_sync(&req, consent)?
        .execute(&req, &recovery)?
        .complete());
    assert!(!dst.join("batch/obsolete").try_exists()?);
    for i in 0..259 {
        assert!(!dst.join(format!("batch/z{i:03}")).try_exists()?);
    }

    req.scope = Scope::Selected(vec!["new".into()]);
    req.mode = Mode::Copy;
    fs::write(src.join("new"), b"content")?;
    let review = endpoint.compare(&req, &token)?;
    let mut changed = req.clone();
    changed.pane_revisions[1] += 1;
    assert!(review.approve_copy(&changed).is_err());
    let approved = endpoint.compare(&req, &token)?.approve_copy(&req)?;
    fs::write(src.join("new"), b"changed after approval")?;
    assert!(approved.execute(&req, &recovery).is_err());
    assert!(!dst.join("new").exists());
    let approved = endpoint.compare(&req, &token)?.approve_copy(&req)?;
    token.cancel();
    assert!(approved.execute(&req, &recovery).is_err());
    assert!(!dst.join("new").exists());
    let overlap = Request::new(&src, src.join("sub"), Scope::All);
    assert!(endpoint
        .compare(&overlap, &Cancellation::default())
        .is_err());
    Ok(())
}

fn pinned_browse(base: &Path, ep: &Endpoint) -> io::Result<()> {
    use whisk::sync::remote::PreviewRequest;
    let cancel = Cancellation::default();
    let src = base.join("browse [*]\n'");
    let output = base.join("preview");
    fs::create_dir(&src)?;
    fs::create_dir(&output)?;
    fs::set_permissions(&output, fs::Permissions::from_mode(0o700))?;
    let name = OsStr::new("-'[*]\n.txt");
    let file = fs::File::create(src.join(name))?;
    file.set_permissions(fs::Permissions::from_mode(0o755))?;
    file.write_all_at(b"head", 0)?;
    file.write_all_at(b"tail", 25_000_000)?;
    file.sync_all()?;
    symlink(name, src.join("link"))?;
    symlink(&src, base.join("alias"))?;
    assert!(ep.list(&base.join("alias"), &cancel).is_err());
    assert!(ep.list(&src.join(".."), &cancel).is_err());
    let rows = ep.list(&src, &cancel)?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name, name);
    assert_eq!(rows[0].size, 25_000_004);
    assert!(!rows[0].symlink);
    assert!(rows[1].symlink && !rows[1].directory);
    assert!(rows[1].version.is_none());
    let request = |allow_large| PreviewRequest {
        name,
        size: rows[0].size,
        version: rows[0].version.as_deref().unwrap(),
        allow_large,
    };
    assert!(ep.preview(&src, request(false), &output, &cancel).is_err());
    assert_eq!(fs::read_dir(&output)?.count(), 0);
    fs::set_permissions(&output, fs::Permissions::from_mode(0o755))?;
    assert!(ep.preview(&src, request(true), &output, &cancel).is_err());
    fs::set_permissions(&output, fs::Permissions::from_mode(0o700))?;
    let copy = output.join(name);
    symlink(src.join(name), &copy)?;
    assert!(ep.preview(&src, request(true), &output, &cancel).is_err());
    assert_eq!(fs::read_link(&copy)?, src.join(name));
    fs::remove_file(&copy)?;
    ep.preview(&src, request(true), &output, &cancel)?;
    assert_eq!(copy.metadata()?.mode() & 0o7777, 0o400);
    assert_eq!(fs::read(&copy)?, fs::read(src.join(name))?);
    if file.metadata()?.blocks() * 512 < rows[0].size {
        assert!(copy.metadata()?.blocks() * 512 < rows[0].size);
    }
    assert!(ep.preview(&src, request(true), &output, &cancel).is_err());
    assert_eq!(fs::read_dir(&output)?.count(), 1);
    fs::remove_file(&copy)?;
    file.write_all_at(b"edit", 0)?;
    assert!(ep.preview(&src, request(true), &output, &cancel).is_err());
    assert!(!copy.exists());
    Ok(())
}

fn streaming_tree(base: &Path, ep: Endpoint) -> io::Result<()> {
    let mut req = Request::new(
        base.join("in"),
        base.join("out"),
        Scope::Selected(vec!["Code".into()]),
    );
    req.mode = Mode::Copy;
    req.stream_copy = true;
    req.verify_content = true;
    let private = base.join("private");
    let tree = req.source.join("Code");
    let target = req.destination.join("Code");
    fs::create_dir_all(tree.join("z/deep"))?;
    fs::create_dir(&req.destination)?;
    fs::create_dir(&private)?;
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700))?;
    for i in 0..1100 {
        fs::write(tree.join(format!("a{i}")), i.to_string())?;
    }
    fs::hard_link(tree.join("a1"), tree.join("z/deep/alias"))?;
    symlink("../../no//target", tree.join("z/deep/link"))?;
    assert!(Command::new("mkfifo")
        .arg(tree.join("pipe"))
        .status()?
        .success());
    let token = Cancellation::default();
    let begin = || {
        let review = ep.compare(&req, &token)?;
        assert!(review.summary().streaming);
        assert_eq!(review.len(), 1);
        review.approve_copy(&req)
    };
    let job = begin()?;
    let slot = private.join(format!(".whisk-preparing-{}/tree/Code/a0", job.id()));
    let result = std::thread::scope(|scope| -> io::Result<_> {
        let worker = scope.spawn(|| job.execute(&req, &private));
        let start = std::time::Instant::now();
        while !worker.is_finished() && start.elapsed().as_secs() < 10 {
            if fs::read(&slot).is_ok_and(|v| v == b"0") {
                assert!(!target.try_exists()?);
                fs::create_dir(&target)?;
                fs::write(target.join("keep"), b"late")?;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        worker.join().unwrap()
    });
    let error = result.unwrap_err();
    assert!(whisk::sync::is_unpublished(&error), "{error}");
    assert_eq!(fs::read(target.join("keep"))?, b"late");
    assert_eq!(fs::read_dir(&target)?.count(), 1);
    assert_eq!(fs::read_dir(&private)?.count(), 0);
    fs::remove_dir_all(&target)?;
    // Move a staged directory away during discovery. Restore it once
    // the first payload from a later subtree has reached private storage.
    let first = tree.join("A");
    let moved = base.join("aside");
    fs::create_dir(&first)?;
    fs::write(first.join("important"), b"keep")?;
    for i in 0..256 {
        fs::write(tree.join(format!("z/later{i}")), b"later")?;
    }
    let job = begin()?;
    let staged = private.join(format!(".whisk-preparing-{}/tree/Code", job.id()));
    let id = job.id().to_owned();
    let receipt = std::thread::scope(|scope| -> io::Result<_> {
        let worker = scope.spawn(|| job.execute(&req, &private));
        for (path, src, dst) in [("a0", &first, &moved), ("z/later0", &moved, &first)] {
            let start = std::time::Instant::now();
            while !staged.join(path).try_exists()? {
                assert!(
                    !worker.is_finished() && start.elapsed().as_secs() < 10,
                    "{path}"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            fs::rename(src, dst)?;
        }
        worker.join().unwrap()
    })?;
    assert!(receipt.complete());
    assert!(receipt
        .skipped
        .iter()
        .any(|s| s.path == Path::new("Code/A")));
    assert!(!target.join("A").try_exists()?);
    assert_eq!(fs::read(target.join("z/later255"))?, b"later");
    assert_eq!(fs::read(first.join("important"))?, b"keep");
    let inspected = if ep.direction == Direction::Push {
        ep.inspect_copy(&req.destination, &private, &id)?
    } else {
        whisk::sync::inspect_copy(&req.destination, &private, &id)?
    };
    assert_eq!(inspected, receipt);
    fs::remove_dir_all(&target)?;
    fs::remove_dir_all(&first)?;
    for i in 0..256 {
        fs::remove_file(tree.join(format!("z/later{i}")))?;
    }
    fs::write(tree.join("temporary"), b"removed before discovery")?;
    let job = begin()?;
    let id = job.id().to_owned();
    fs::remove_file(tree.join("temporary"))?;
    let result = job.execute(&req, &private)?;
    assert!(result.complete());
    // After a lost response only the original receipt can establish success.
    let inspected = if ep.direction == Direction::Push {
        ep.inspect_copy(&req.destination, &private, &id)?
    } else {
        whisk::sync::inspect_copy(&req.destination, &private, &id)?
    };
    assert_eq!(inspected, result);
    assert!(!target.join("temporary").try_exists()?);
    assert_eq!(result.published, 1105);
    assert_eq!(result.skipped.len(), 1);
    assert!(!target.join("pipe").try_exists()?);
    for i in 0..1100 {
        assert_eq!(
            fs::read(target.join(format!("a{i}")))?,
            i.to_string().as_bytes()
        );
    }
    assert_eq!(
        fs::metadata(target.join("a1"))?.ino(),
        fs::metadata(target.join("z/deep/alias"))?.ino()
    );
    assert_eq!(
        fs::read_link(target.join("z/deep/link"))?.as_os_str(),
        "../../no//target"
    );
    assert!(!ep.compare(&req, &token)?.summary().streaming);

    // The same single-selection hint must preserve ordinary file and
    // read-only folder copies. Only an eligible directory starts a walk.
    fs::write(req.source.join("single"), b"single")?;
    let readonly = req.source.join("readonly");
    fs::create_dir(&readonly)?;
    fs::write(readonly.join("child"), b"child")?;
    fs::set_permissions(&readonly, fs::Permissions::from_mode(0o500))?;
    for (name, rows) in [("single", 1), ("readonly", 2)] {
        req.scope = Scope::Selected(vec![name.into()]);
        let review = ep.compare(&req, &token)?;
        assert!(!review.summary().streaming);
        assert_eq!(review.len(), rows);
        let outcome = review.approve_copy(&req)?.execute(&req, &private)?;
        assert!(outcome.complete() && outcome.skipped.is_empty());
        assert_eq!(outcome.published, rows);
    }
    assert_eq!(fs::read(req.destination.join("single"))?, b"single");
    assert_eq!(fs::read(req.destination.join("readonly/child"))?, b"child");
    for path in [readonly, req.destination.join("readonly")] {
        assert_eq!(path.metadata()?.mode() & 0o777, 0o500);
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    let gone = req.source.join("vanished");
    fs::create_dir(&gone)?;
    req.scope = Scope::Selected(vec!["vanished".into()]);
    let review = ep.compare(&req, &token)?;
    assert!(review.summary().streaming);
    let approved = review.approve_copy(&req)?;
    fs::remove_dir(gone)?;
    let result = approved.execute(&req, &private)?;
    assert!(result.complete());
    assert_eq!((result.published, result.published_bytes), (0, 0));
    assert_eq!(result.skipped.len(), 1);
    assert!(!req.destination.join("vanished").try_exists()?);
    Ok(())
}

const QUIET: SyncAuthorization = SyncAuthorization {
    quiescent: true,
    deletions: 0,
    confirm_empty: false,
};

fn leftovers(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for item in fs::read_dir(root)? {
        let item = item?;
        if item.file_name().as_bytes().starts_with(b".whisk-") {
            found.push(item.path());
        }
        if item.file_type()?.is_dir() {
            found.extend(leftovers(&item.path())?);
        }
    }
    Ok(found)
}

/// One pass, with sources that change between the comparison and the copy.
fn one_pass(base: &Path, endpoint: Endpoint) -> io::Result<()> {
    let (src, dst) = (base.join("source"), base.join("destination"));
    for path in [&src, &dst] {
        fs::create_dir_all(path)?;
    }
    let token = Cancellation::default();
    let mut req = Request::new(&src, &dst, Scope::All);
    req.mode = Mode::Mirror;
    req.excluded.push("private".into());
    fs::create_dir_all(src.join("sub/deep/empty"))?;
    for i in 0..300 {
        fs::write(src.join(format!("sub/deep/f{i}")), format!("small {i}"))?;
    }
    let bulk: Vec<u8> = (0..(20 << 20) + 77).map(|i: u32| (i >> 7) as u8).collect();
    fs::write(src.join("bulk"), &bulk)?;
    fs::write(src.join("middle"), &bulk[..3 << 20])?;
    for name in ["edited", "vanished", "denied", "shorter", "private", "same"] {
        fs::write(src.join(name), vec![b'x'; 4096])?;
    }
    fs::write(src.join("shrinks"), &bulk)?;
    fs::write(src.join("hard"), b"two names")?;
    fs::hard_link(src.join("hard"), src.join("sub/other"))?;
    symlink("../dangling//target", src.join("sub/link"))?;
    fs::create_dir(src.join("lost"))?;
    fs::write(src.join("lost/child"), b"gone too")?;
    fs::create_dir(src.join("readonly"))?;
    fs::write(src.join("readonly/child"), b"child")?;
    fs::set_permissions(src.join("readonly"), fs::Permissions::from_mode(0o500))?;
    fs::set_permissions(src.join("sub/deep"), fs::Permissions::from_mode(0o750))?;
    const GAP: u64 = 40 << 20;
    let holes = fs::File::create(src.join("holes"))?;
    holes.set_len(3 * GAP)?;
    holes.write_all_at(b"first", GAP)?;
    holes.write_all_at(b"second", 2 * GAP)?;
    drop(holes);
    assert!(Command::new("mkfifo")
        .arg(src.join("pipe"))
        .status()?
        .success());

    let approved = endpoint.compare(&req, &token)?.approve_sync(&req, QUIET)?;
    fs::write(src.join("edited"), b"a new version")?;
    fs::remove_file(src.join("vanished"))?;
    fs::remove_dir_all(src.join("lost"))?;
    fs::set_permissions(src.join("denied"), fs::Permissions::from_mode(0o000))?;
    fs::write(src.join("shorter"), b"")?;
    fs::OpenOptions::new()
        .write(true)
        .open(src.join("shrinks"))?
        .set_len(5 << 20)?;
    let outcome = approved.sync(&req)?;
    let skipped: Vec<_> = outcome
        .skipped
        .iter()
        .map(|s| s.path.to_str().unwrap())
        .collect();
    assert_eq!(
        skipped,
        ["denied", "lost", "lost/child", "pipe", "vanished"],
        "{:?}",
        outcome.skipped
    );
    assert!(outcome.complete() && !outcome.pending);
    for name in ["lost", "vanished", "denied", "private", "pipe"] {
        assert!(!dst.join(name).try_exists()?, "{name}");
    }
    assert_eq!(fs::read(dst.join("edited"))?, b"a new version");
    assert_eq!(fs::read(dst.join("shorter"))?, b"");
    assert_eq!(fs::read(dst.join("shrinks"))?, &bulk[..5 << 20]);
    assert_eq!(fs::read(dst.join("bulk"))?, bulk);
    assert_eq!(fs::read(dst.join("middle"))?, &bulk[..3 << 20]);
    assert_eq!(fs::read(dst.join("holes"))?, fs::read(src.join("holes"))?);
    assert!(fs::metadata(dst.join("holes"))?.blocks() * 512 < GAP);
    assert_eq!(
        fs::read_link(dst.join("sub/link"))?.as_os_str(),
        "../dangling//target"
    );
    assert_eq!(
        fs::metadata(dst.join("hard"))?.ino(),
        fs::metadata(dst.join("sub/other"))?.ino()
    );
    for name in [
        "sub",
        "sub/deep",
        "sub/deep/empty",
        "sub/deep/f7",
        "readonly",
    ] {
        let (a, b) = (fs::metadata(src.join(name))?, fs::metadata(dst.join(name))?);
        assert_eq!(
            (a.mode(), a.modified()?),
            (b.mode(), b.modified()?),
            "{name}"
        );
    }
    assert_eq!(leftovers(&dst)?, Vec::<PathBuf>::new());

    // Unchanged, apart from what could not be read.
    fs::set_permissions(src.join("denied"), fs::Permissions::from_mode(0o600))?;
    let review = endpoint.compare(&req, &token)?;
    let changed: Vec<_> = review
        .rows()
        .map(|r| r.unwrap())
        .filter(|r| r.action != Action::Skip && r.action != Action::Protect)
        .map(|r| (r.path, r.action))
        .collect();
    assert_eq!(changed, [("denied".into(), Action::Add)]);
    assert_eq!(review.approve_sync(&req, QUIET)?.sync(&req)?.published, 1);

    // Details, replacements, and reviewed deletions. One extra returns.
    fs::remove_file(src.join("pipe"))?;
    fs::set_permissions(src.join("same"), fs::Permissions::from_mode(0o640))?;
    fs::write(src.join("middle"), b"now small")?;
    fs::remove_file(src.join("bulk"))?;
    symlink("elsewhere", src.join("bulk"))?;
    fs::remove_dir_all(src.join("sub/deep"))?;
    fs::write(dst.join("extra"), b"old")?;
    fs::write(dst.join("private"), b"kept")?;
    let review = endpoint.compare(&req, &token)?;
    let deletions = review.summary().deletions;
    assert_eq!(deletions, 303);
    let consent = SyncAuthorization { deletions, ..QUIET };
    let approved = review.approve_sync(&req, consent)?;
    fs::write(src.join("extra"), b"back")?;
    let outcome = approved.sync(&req)?;
    assert_eq!(outcome.skipped.len(), 1, "{:?}", outcome.skipped);
    assert_eq!(outcome.skipped[0].path, Path::new("extra"));
    assert_eq!(fs::read(dst.join("extra"))?, b"old");
    assert_eq!(fs::read(dst.join("private"))?, b"kept");
    assert_eq!(fs::read(dst.join("middle"))?, b"now small");
    assert_eq!(fs::read_link(dst.join("bulk"))?, Path::new("elsewhere"));
    assert_eq!(fs::metadata(dst.join("same"))?.mode() & 0o777, 0o640);
    assert!(!dst.join("sub/deep").try_exists()?);

    // New copies never replace a name that appears later.
    let copies = base.join("copies");
    fs::create_dir(&copies)?;
    let mut copy = Request::new(
        &src,
        &copies,
        Scope::Selected(vec!["same".into(), "sub".into()]),
    );
    copy.mode = Mode::Copy;
    let approved = endpoint.compare(&copy, &token)?.approve_copy(&copy)?;
    fs::write(copies.join("same"), b"someone else")?;
    let outcome = approved.sync(&copy)?;
    assert_eq!(outcome.skipped.len(), 1);
    assert_eq!(fs::read(copies.join("same"))?, b"someone else");
    assert!(copies.join("sub/other").try_exists()?);
    assert_eq!(leftovers(base)?, Vec::<PathBuf>::new());

    // The same in one call. Taken names are listed, whole folders included.
    fs::create_dir(copies.join("readonly"))?;
    copy.scope = Scope::Selected(vec!["sub".into(), "readonly".into(), "hard".into()]);
    let (outcome, transport) = endpoint.copy(&copy, &token)?;
    assert_eq!(transport, Transport::Ssh(1));
    let skipped: Vec<_> = outcome.skipped.iter().map(|s| (&*s.path, s.kind)).collect();
    let taken = "already at the destination";
    assert_eq!(
        skipped,
        [(Path::new("readonly"), taken), (Path::new("sub"), taken)]
    );
    assert_eq!(outcome.published, 1);
    assert_eq!(fs::read(copies.join("hard"))?, b"two names");
    let (outcome, _) = endpoint.copy(&copy, &token)?;
    assert_eq!((outcome.published, outcome.skipped.len()), (0, 3));

    // Verification keeps the reviewed, recoverable method.
    copy.verify_content = true;
    copy.scope = Scope::Selected(vec!["edited".into()]);
    let approved = endpoint.compare(&copy, &token)?.approve_copy(&copy)?;
    assert!(approved.sync(&copy).is_err());

    // Cancel during a large file. Nothing private stays behind.
    let big = fs::File::create(src.join("long"))?;
    for i in 0..256 {
        big.write_all_at(&bulk[..1 << 20], i << 20)?;
    }
    copy.verify_content = false;
    copy.scope = Scope::Selected(vec!["long".into()]);
    let cancel = Cancellation::default();
    let approved = endpoint.compare(&copy, &cancel)?.approve_copy(&copy)?;
    let watcher = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            while cancel.progress().processed == 0 {
                std::thread::yield_now();
            }
            cancel.cancel();
        })
    };
    let error = approved.sync(&copy).unwrap_err();
    watcher.join().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted, "{error}");
    assert!(!copies.join("long").try_exists()?);
    // The other end cleans up as soon as it sees the connection close. Without
    // a real server, cancelling kills that helper itself.
    let served = std::env::var_os("WHISK_ENGINE_SSHD_SOCKET").is_some();
    if endpoint.direction == Direction::Push && !served {
        for path in leftovers(&copies)? {
            fs::remove_file(path)?;
        }
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !leftovers(&copies)?.is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(leftovers(&copies)?, Vec::<PathBuf>::new());
    fs::set_permissions(src.join("readonly"), fs::Permissions::from_mode(0o700))?;
    fs::set_permissions(dst.join("readonly"), fs::Permissions::from_mode(0o700))
}

fn mixed_probe_rounds(base: &Path) -> io::Result<()> {
    let mut req = Request::new(base.join("left"), base.join("right"), Scope::All);
    req.quick_mode = false;
    req.mode = Mode::Update;
    let mut expected = Vec::new();
    for root in [&req.source, &req.destination] {
        fs::create_dir(root)?;
    }
    // Keep 32 tail probes active after retiring head mismatches and tiny
    // matches. Only one file survives both probes to the full reread.
    for i in 0..64 {
        let name = format!("probe-{i:02}");
        let (size, change, reason, reads) = match i {
            0 => (
                16_777_216,
                Some(32_768),
                Reason::ContentMismatch,
                16_777_216 + 2 * 16_384,
            ),
            1..=31 => (16_777_216, Some(16_777_215), Reason::TailMismatch, 32_768),
            32..=47 => (2_097_152, Some(0), Reason::HeadMismatch, 16_384),
            _ => (8, None, Reason::ContentEqual, 8),
        };
        for root in [&req.source, &req.destination] {
            let path = root.join(&name);
            let file = fs::File::create(&path)?;
            file.set_len(size)?;
            if let Some(offset) = change {
                file.write_all_at(&[if root == &req.source { 1 } else { 2 }], offset)?;
            }
            drop(file);
            filetime::set_file_mtime(&path, filetime::FileTime::from_unix_time(1_700_000_000, 1))?;
        }
        let action = if change.is_some() {
            Action::Replace
        } else {
            Action::Skip
        };
        expected.push((PathBuf::from(name), action, reason, reads));
    }
    let local = req.compare(&Cancellation::default())?;
    assert_eq!(local.len(), expected.len());
    assert_eq!(
        local.summary().bytes_read_per_side,
        expected.iter().map(|v| v.3).sum::<u64>()
    );
    for (row, want) in local.rows().zip(&expected) {
        let row = row?;
        assert_eq!(
            &(row.path, row.action, row.reason, row.bytes_read_per_side),
            want
        );
    }
    for direction in [Direction::Push, Direction::Pull] {
        let review = endpoint(direction).compare(&req, &Cancellation::default())?;
        assert_eq!(review.len(), local.len());
        assert_eq!(
            review.summary().bytes_read_per_side,
            local.summary().bytes_read_per_side
        );
        assert_eq!(review.page(0, 64)?, local.page(0, 64)?);
    }
    Ok(())
}

#[test]
fn helper_both_directions() -> io::Result<()> {
    // Change PATH only in an isolated child. Neither test mode can connect
    // to the user's own SSH installation without the explicit sshd fixture.
    if std::env::var_os("WHISK_ENGINE_FIXTURE").is_some() {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        mixed_probe_rounds(&base)?;
        for direction in [Direction::Push, Direction::Pull] {
            one_pass(
                &base.join(format!("pass-{direction:?}")),
                endpoint(direction),
            )?;
            streaming_tree(
                &base.join(format!("stream-{direction:?}")),
                endpoint(direction),
            )?;
            interrupted_copy(
                &base.join(format!("interrupted-{direction:?}")),
                endpoint(direction),
            )?;
            round_trip(&base.join(format!("{direction:?}")), endpoint(direction))?;
        }
        if let Some(control) = std::env::var_os("WHISK_ENGINE_SSHD_SOCKET") {
            let mut ep = endpoint(Direction::Push);
            ep.control = Some(control.clone().into());
            assert!(ep.list(&base, &Cancellation::default()).is_err());
            let mut reader = ep.clone();
            reader.direction = Direction::Pull;
            pinned_browse(&base, &reader)?;
            let src = base.join("pin-src");
            let dst = base.join("pin-dst");
            let private = base.join("pin-recovery");
            for p in [&src, &dst, &private] {
                fs::create_dir(p)?;
            }
            fs::set_permissions(&private, fs::Permissions::from_mode(0o700))?;
            fs::write(src.join("file"), b"do not replay")?;
            let mut req = Request::new(src, &dst, Scope::All);
            req.mode = Mode::Copy;
            let cancel = Cancellation::default();
            let mut mismatch = ep.clone();
            mismatch.host = "127.0.0.2".to_string();
            assert!(mismatch.compare(&req, &cancel).is_err());
            let mut bridge = ep.clone();
            bridge.route = Route::Thunderbolt(std::net::Ipv4Addr::LOCALHOST);
            assert!(bridge.compare(&req, &cancel).is_err());
            let job = ep.compare(&req, &cancel)?.approve_copy(&req)?;
            let status = Command::new("ssh")
                .arg("-S")
                .arg(&control)
                .args(["-O", "exit", "127.0.0.1"])
                .status()?;
            assert!(status.success());
            assert!(reader.list(&base, &cancel).is_err());
            assert!(job.execute(&req, &private).is_err());
            assert!(ep.compare(&req, &cancel).is_err());
            assert!(!dst.join("file").exists());
        }
        return Ok(());
    }
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let ssh = root.join("ssh");
    fs::write(&ssh, "#!/bin/sh\nset -eu\nfor arg do command=$arg; done\nexport SSH_CONNECTION='fe80::1%en0 12345 fe80::2%anri0 22'\nexec /bin/sh -c \"$command\"\n")?;
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700))?;
    let status = Command::new(std::env::current_exe()?)
        .args(["--exact", "helper_both_directions", "--nocapture"])
        .env("WHISK_ENGINE_FIXTURE", "local")
        .env("HOME", &root)
        .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
        .status()?;
    assert!(status.success());
    Ok(())
}

#[test]
fn reject_invalid_endpoint_before_login() {
    let mut ep = endpoint(Direction::Pull);
    ep.host = "-oBad".to_string();
    let req = Request::new("/source", "/target", Scope::All);
    assert!(ep.compare(&req, &Cancellation::default()).is_err());
    ep.host = "localhost".to_string();
    ep.control = Some(PathBuf::from("/missing"));
    assert!(ep.compare(&req, &Cancellation::default()).is_err());
}
