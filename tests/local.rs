use filetime::{set_file_mtime, FileTime};
use std::fs::{self, File, Permissions};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;
use tempfile::tempdir;
use whisk::plan::Plan;

fn cli(dir: &Path, args: &[&str], success: bool) -> String {
    // No external utilities or installed helper are available to the child.
    let out = Command::new(env!("CARGO_BIN_EXE_whisk"))
        .current_dir(dir)
        .env("PATH", "")
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.success(), success, "{args:?}: {stderr}");
    assert!(out.stdout.is_empty());
    if !success {
        assert!(!stderr.is_empty());
    }
    no_staging(dir);
    stderr
}

fn no_staging(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        assert!(!entry
            .unwrap()
            .file_name()
            .as_bytes()
            .starts_with(b".whisk-"));
    }
}

#[test]
fn slash_and_rename_with_links_metadata_and_pax() {
    let tmp = tempdir().unwrap();
    let p = tmp.path();
    let src = p.join("photos");
    fs::create_dir_all(src.join("sub/empty")).unwrap();
    fs::create_dir(p.join("out")).unwrap();
    let long = "a".repeat(150);
    let original = src.join(&long);
    fs::write(&original, b"linked").unwrap();
    fs::set_permissions(&original, Permissions::from_mode(0o751)).unwrap();
    fs::hard_link(&original, src.join("sub/second")).unwrap();
    symlink(format!("../{long}"), src.join("sub/link")).unwrap();
    symlink("absent", src.join("dangling")).unwrap();
    fs::write(src.join(".hidden"), b"secret").unwrap();
    fs::write(src.join("λ\nwith spaces"), b"").unwrap();
    let stamp = FileTime::from_unix_time(1_650_000_000, 123456789);
    set_file_mtime(&original, stamp).unwrap();
    set_file_mtime(&src, stamp).unwrap();
    assert!(cli(p, &["-v", "photos/", "renamed"], true).contains("archive bytes"));
    assert!(cli(p, &["-q", "photos", "out/"], true).is_empty());
    for path in [p.join("renamed"), p.join("out/photos")] {
        assert_eq!(fs::read(path.join(".hidden")).unwrap(), b"secret");
        assert!(path.join("λ\nwith spaces").is_file());
        assert!(path.join("sub/empty").is_dir());
        assert_eq!(
            fs::read_link(path.join("dangling")).unwrap(),
            Path::new("absent")
        );
        assert_eq!(
            fs::read_link(path.join("sub/link")).unwrap(),
            Path::new(&format!("../{long}"))
        );
        assert_eq!(fs::read(path.join("sub/link")).unwrap(), b"linked");
        let a = path.join(&long).metadata().unwrap();
        assert_eq!(a.ino(), path.join("sub/second").metadata().unwrap().ino());
        assert_ne!(a.ino(), original.metadata().unwrap().ino());
        assert_eq!(a.mode() & 0o777, 0o751);
        for name in [Path::new(""), Path::new(&long)] {
            assert_eq!(
                path.join(name).metadata().unwrap().modified().unwrap(),
                src.join(name).metadata().unwrap().modified().unwrap()
            );
        }
    }
}

#[test]
fn large_file_wraps_the_ring_and_preserves_tail() {
    let tmp = tempdir().unwrap();
    let p = tmp.path();
    let block: Vec<_> = (0..65537).map(|i| (i % 251) as u8).collect();
    let mut src = File::create(p.join("file")).unwrap();
    for _ in 0..300 {
        src.write_all(&block).unwrap();
    }
    drop(src);
    fs::create_dir(p.join("dest")).unwrap();
    cli(p, &["file", "dest/"], true);
    let mut dst = File::open(p.join("dest/file")).unwrap();
    let mut actual = vec![0; block.len()];
    for _ in 0..300 {
        dst.read_exact(&mut actual).unwrap();
        assert_eq!(actual, block);
    }
    assert_eq!(dst.read(&mut actual).unwrap(), 0);
}

#[test]
fn explicit_operands_and_dot_source() {
    let tmp = tempdir().unwrap();
    let p = tmp.path();
    fs::create_dir(p.join("src")).unwrap();
    fs::create_dir(p.join("dest")).unwrap();
    fs::write(p.join("src/-file"), b"").unwrap();
    cli(&p.join("src"), &["--", "-file", "./a:b"], true);
    cli(&p.join("src"), &[".", "../dest/"], true);
    assert!(p.join("dest/src/a:b").is_file());
    assert_eq!(fs::read(p.join("dest/src/-file")).unwrap(), b"");
}

#[test]
fn reject_conflicts_including_dangling_links_and_aliases() {
    let tmp = tempdir().unwrap();
    let p = tmp.path();
    fs::create_dir_all(p.join("tree/sub")).unwrap();
    symlink("tree/sub", p.join("alias")).unwrap();
    symlink("missing", p.join("broken")).unwrap();
    fs::write(p.join("existing"), b"keep").unwrap();
    for dst in [
        "tree",
        "tree/out",
        "alias/",
        "tree/sub/nested",
        "existing",
        "broken",
        "missing/out",
        "missing/",
        "tree/.",
    ] {
        cli(p, &["tree", dst], false);
    }
    for src in ["alias/", "existing/", "missing"] {
        cli(p, &[src, "out"], false);
    }
    assert_eq!(fs::read(p.join("existing")).unwrap(), b"keep");
    assert_eq!(
        fs::read_link(p.join("broken")).unwrap(),
        Path::new("missing")
    );
    assert!(!p.join("out").exists());
    assert!(fs::read_dir(p.join("tree/sub")).unwrap().next().is_none());
}

#[test]
fn unsupported_operands_never_create_local_lookalikes() {
    let tmp = tempdir().unwrap();
    let p = tmp.path();
    fs::write(p.join("x"), b"data").unwrap();
    for args in [
        &["x", "host:out"][..],
        &["host:x", "out"],
        &["a:x", "b:out"],
        &["x", "host:"],
        &["x", ""],
        &["x"],
        &["-q", "-v", "x", "y"],
        &["--bad", "x", "y"],
    ] {
        cli(p, args, false);
    }
    assert_eq!(fs::read_dir(p).unwrap().count(), 1);
}

#[test]
fn directory_copy_reports_named_pipes() {
    let tmp = tempdir().unwrap();
    let p = tmp.path();
    fs::create_dir_all(p.join("src/nested")).unwrap();
    assert!(Command::new("mkfifo")
        .arg(p.join("src/nested/pipe"))
        .status()
        .unwrap()
        .success());
    fs::write(p.join("src/data"), b"payload").unwrap();
    symlink("pipe", p.join("src/nested/link")).unwrap();
    assert!(cli(p, &["-q", "src", "out"], true).contains("skipped named pipe \"nested/pipe\""));
    assert!(fs::symlink_metadata(p.join("out/nested/pipe")).is_err());
    assert_eq!(
        fs::read_link(p.join("out/nested/link")).unwrap(),
        Path::new("pipe")
    );
    assert_eq!(fs::read(p.join("out/data")).unwrap(), b"payload");
}

#[test]
fn sockets_are_reported_and_never_created() {
    // Unix socket paths have a small platform-specific length limit.
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let p = tmp.path();
    let src = p.join("src");
    fs::create_dir(&src).unwrap();
    let _socket = UnixListener::bind(src.join("socket")).unwrap();
    assert!(cli(p, &["src", "out"], true).contains("skipped Unix socket \"socket\""));
    assert!(p.join("out").is_dir());
    assert!(!p.join("out/socket").exists());
    let log = cli(p, &["src/socket", "skipped"], true);
    assert!(log.contains("skipped Unix socket") && log.contains("0 entries"));
    assert!(log.contains("0 entries, 1 skipped, 0 bytes"));
    assert!(!p.join("skipped").exists());
}

#[test]
fn preserve_links_without_following_or_warning() {
    let tmp = tempdir().unwrap();
    let p = tmp.path();
    let src = p.join("src");
    fs::create_dir(&src).unwrap();
    File::create(src.join("z"))
        .unwrap()
        .set_len(17 * 1024 * 1024)
        .unwrap();
    symlink("z", src.join("safe")).unwrap();
    for (i, target) in ["../outside", "/absolute", "a/../../escape"]
        .iter()
        .enumerate()
    {
        symlink(target, src.join(i.to_string())).unwrap();
    }
    let log = cli(p, &["src", "out"], true);
    assert!(!log.contains("symlink"));
    assert!(log.contains("6 entries"));
    assert_eq!(fs::read_link(p.join("out/safe")).unwrap(), Path::new("z"));
    for i in ["0", "1", "2"] {
        assert_eq!(
            fs::read_link(p.join("out").join(i)).unwrap(),
            fs::read_link(src.join(i)).unwrap()
        );
    }
    cli(p, &["src/1", "single"], true);
    assert_eq!(
        fs::read_link(p.join("single")).unwrap(),
        Path::new("/absolute")
    );
}

#[test]
fn skip_device_and_special_batch_roots() {
    let tmp = tempdir().unwrap();
    let p = tmp.path();
    let log = cli(p, &["/dev/null", "skipped"], true);
    assert!(log.contains("skipped character device") && log.contains("0 entries"));
    assert!(!p.join("skipped").exists());
    fs::create_dir(p.join("dest")).unwrap();
    symlink("missing", p.join("broken")).unwrap();
    fs::write(p.join("data"), "value").unwrap();
    let log = cli(p, &["/dev/null", "data", "broken", "dest/"], true);
    assert!(log.contains("skipped character device") && log.contains("2 entries"));
    assert!(!p.join("dest/null").exists());
    assert_eq!(
        fs::read_link(p.join("dest/broken")).unwrap(),
        Path::new("missing")
    );
    assert_eq!(fs::read(p.join("dest/data")).unwrap(), b"value");
}

#[test]
fn exclude_prunes_nested_names_before_reading() {
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let p = tmp.path();
    fs::create_dir_all(p.join("src/sub/.rip")).unwrap();
    let _socket = UnixListener::bind(p.join("src/sub/.rip/socket")).unwrap();
    fs::write(p.join("src/.rip"), b"excluded").unwrap();
    fs::write(p.join("src/sub/drop"), b"excluded").unwrap();
    fs::write(p.join("src/sub/.rip2"), b"keep").unwrap();
    cli(
        p,
        &["--exclude", ".rip", "--exclude", "drop", "src", "out"],
        true,
    );
    assert!(!p.join("out/.rip").exists());
    assert!(!p.join("out/sub/.rip").exists());
    assert!(!p.join("out/sub/drop").exists());
    assert_eq!(fs::read(p.join("out/sub/.rip2")).unwrap(), b"keep");
    for bad in [".", "..", "a/b", "", "/"] {
        cli(p, &["--exclude", bad, "src", "bad"], false);
        assert!(!p.join("bad").exists());
    }
}

#[test]
fn late_collisions_never_replace_a_file_or_empty_directory() {
    let tmp = tempdir().unwrap();
    let p = tmp.path();
    for directory in [false, true] {
        let src = p.join(if directory { "tree" } else { "single" });
        let dst = p.join(if directory { "outdir" } else { "outfile" });
        if directory {
            fs::create_dir(&src).unwrap();
            fs::write(src.join("child"), b"data").unwrap();
        } else {
            fs::write(&src, b"data").unwrap();
        }
        let plan = Plan::new(src.into_os_string(), dst.clone().into_os_string()).unwrap();
        let err = whisk::copy(&plan, |_| {
            assert!(!dst.exists());
            if directory {
                fs::create_dir(&dst).unwrap();
            } else {
                fs::write(&dst, b"keep").unwrap();
            }
        })
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        if directory {
            assert!(fs::read_dir(&dst).unwrap().next().is_none());
        } else {
            assert_eq!(fs::read(&dst).unwrap(), b"keep");
        }
        no_staging(p);
    }
}

#[test]
fn changing_an_open_source_file_discards_the_staged_copy() {
    let tmp = tempdir().unwrap();
    let p = tmp.path();
    let src = p.join("growing");
    let dst = p.join("target");
    let file = File::create(&src).unwrap();
    // More than the combined read-ahead and ring capacity. The sender still
    // has the file open when the receiver reports its first written block.
    let len = 48 * 1024 * 1024;
    file.set_len(len).unwrap();
    let plan = Plan::new(src.into_os_string(), dst.clone().into_os_string()).unwrap();
    let mut changed = false;
    let err = whisk::copy(&plan, |_| {
        if !changed {
            file.set_len(len + 1).unwrap();
            changed = true;
        }
    })
    .unwrap_err();
    assert!(changed);
    assert!(err.to_string().contains("changed during read"), "{err}");
    assert!(!dst.exists());
    no_staging(p);
}

#[test]
fn hard_links_survive_multiple_batches_and_worker_wraparound() {
    let tmp = tempdir().unwrap();
    let p = tmp.path();
    let src = p.join("input");
    fs::create_dir(&src).unwrap();
    for n in 0..550 {
        fs::write(src.join(format!("{n:03}")), n.to_string()).unwrap();
    }
    fs::hard_link(src.join("000"), src.join("z")).unwrap();
    let dst = p.join("output");
    cli(p, &["input", "output"], true);
    assert_eq!(fs::read_dir(&dst).unwrap().count(), 551);
    for n in 0..550 {
        assert_eq!(
            fs::read_to_string(dst.join(format!("{n:03}"))).unwrap(),
            n.to_string()
        );
    }
    assert_eq!(
        dst.join("000").metadata().unwrap().ino(),
        dst.join("z").metadata().unwrap().ino()
    );
}

#[test]
fn selection_is_literal_and_never_expands_to_the_parent() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("src/-x\n[1]/empty")).unwrap();
    fs::write(root.join("src/other"), b"private").unwrap();
    fs::write(root.join("src/.dot"), b"yes").unwrap();
    let list = root.join("list");
    for names in [
        "",
        ".",
        "..",
        "other/",
        "other/sub",
        "/other",
        "other\0other",
        "missing",
        "other\0\0",
    ] {
        fs::write(&list, format!("{names}\0")).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_whisk"))
            .current_dir(root)
            .args(["--files-from0", "src", "out"])
            .stdin(File::open(&list).unwrap())
            .output()
            .unwrap();
        assert!(!result.status.success(), "{names:?}");
        assert!(!root.join("out").exists());
        no_staging(root);
    }
    fs::write(&list, b".dot\0-x\n[1]\0").unwrap();
    assert!(Command::new(env!("CARGO_BIN_EXE_whisk"))
        .current_dir(root)
        .args(["--files-from0", "src", "out"])
        .stdin(File::open(list).unwrap())
        .status()
        .unwrap()
        .success());
    assert!(root.join("out/-x\n[1]/empty").is_dir());
    assert_eq!(fs::read(root.join("out/.dot")).unwrap(), b"yes");
    assert!(!root.join("out/other").exists());
}

#[test]
fn multiple_sources_preserve_names_links_and_directory_boundaries() {
    let tmp = tempdir().unwrap();
    let p = tmp.path();
    fs::create_dir_all(p.join("one/tree/empty")).unwrap();
    fs::create_dir(p.join("two")).unwrap();
    fs::write(p.join("one/tree/.hidden"), "hello").unwrap();
    fs::hard_link(p.join("one/tree/.hidden"), p.join("two/-file")).unwrap();
    fs::write(p.join("one/tree/skip"), "omit").unwrap();
    fs::write(p.join("two/unselected"), "omit").unwrap();
    symlink(".hidden", p.join("one/tree/link")).unwrap();
    symlink("../outside", p.join("one/tree/escape")).unwrap();
    fs::create_dir(p.join("existing")).unwrap();
    fs::write(p.join("existing/keep"), "untouched").unwrap();
    for dst in ["new", "existing/"] {
        let log = cli(
            p,
            &["--exclude", "skip", "--", "two/-file", "one/tree/", dst],
            true,
        );
        assert!(!log.contains("symlink"));
        let dir = p.join(dst);
        assert!(dir.join("tree/empty").is_dir());
        assert!(dir.join("tree/link").is_symlink());
        assert_eq!(
            fs::read_link(dir.join("tree/escape")).unwrap(),
            Path::new("../outside")
        );
        assert!(!dir.join("tree/skip").exists());
        assert!(!dir.join("unselected").exists());
        assert_eq!(fs::read(dir.join("tree/link")).unwrap(), b"hello");
        assert_eq!(
            fs::metadata(dir.join("-file")).unwrap().ino(),
            fs::metadata(dir.join("tree/.hidden")).unwrap().ino()
        );
        no_staging(&dir);
    }
    assert_eq!(fs::read(p.join("existing/keep")).unwrap(), b"untouched");
}

#[test]
fn a_batch_never_merges_or_publishes_before_every_source_succeeds() {
    let tmp = tempdir().unwrap();
    let p = tmp.path();
    fs::create_dir_all(p.join("z/sub")).unwrap();
    fs::create_dir(p.join("out")).unwrap();
    fs::write(p.join("a"), "first").unwrap();
    fs::write(p.join("z/a"), "duplicate").unwrap();
    symlink("missing", p.join("out/z")).unwrap();
    symlink("z", p.join("alias")).unwrap();
    for args in [
        ["a", "z", "out"],
        ["a", "z/a", "new"],
        ["a", "z", "absent/"],
        ["a", "z", "alias/sub/"],
        ["a", "z", "alias/new"],
        ["a", "missing", "new"],
        ["a", "alias/", "new"],
        ["a/", "z", "new"],
        ["a", "z", "a"],
    ] {
        cli(p, &args, false);
    }
    use std::os::unix::ffi::OsStringExt;
    // A non-UTF-8 target cannot be encoded by the sender.
    symlink(
        std::ffi::OsString::from_vec(vec![0xff]),
        p.join("z/invalid"),
    )
    .unwrap();
    cli(p, &["a", "z", "new"], false);
    assert!(!p.join("new").exists());
    assert!(!p.join("out/a").exists());
    assert!(p.join("out/z").is_symlink());
    assert_eq!(fs::read(p.join("a")).unwrap(), b"first");
    no_staging(&p.join("out"));
}

#[test]
fn a_late_conflict_stops_the_batch_before_the_first_rename() {
    let tmp = tempdir().unwrap();
    let p = tmp.path();
    fs::create_dir(p.join("out")).unwrap();
    for name in ["a", "z"] {
        fs::write(p.join(name), "data").unwrap();
    }
    let plan = Plan::from_sources(
        vec![p.join("a").into(), p.join("z").into()],
        p.join("out").into(),
        Default::default(),
    )
    .unwrap();
    let result = whisk::copy(&plan, |_| fs::write(p.join("out/z"), "winner").unwrap());
    assert_eq!(
        result.unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(p.join("out/z")).unwrap(), b"winner");
    assert!(!p.join("out/a").exists());
    no_staging(&p.join("out"));
}
