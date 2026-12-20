use serde_json::Value;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

struct Trees {
    _base: TempDir,
    a: PathBuf,
    b: PathBuf,
}

impl Trees {
    fn new() -> Self {
        let base = tempfile::tempdir().unwrap();
        let a = base.path().join("left");
        let b = base.path().join("right");
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        Self { _base: base, a, b }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_whisk"))
            .args(args)
            .args(["--json", "--"])
            .arg(&self.a)
            .arg(&self.b)
            .output()
            .unwrap()
    }

    fn plan(&self, mode: &str) -> Value {
        let output = self.run(&[mode, "--dry-run"]);
        assert!(output.status.success(), "{output:?}");
        let result = last(&output);
        assert_eq!(result["event"], "plan");
        result
    }

    fn apply(&self, mode: &str) {
        let plan = self.plan(mode);
        assert_eq!(plan["blocked"], false, "{plan}");
        let output = self.run(&[mode, "--apply", plan["id"].as_str().unwrap()]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(last(&output)["event"], "complete");
    }
}

fn last(out: &Output) -> Value {
    serde_json::from_str(
        std::str::from_utf8(&out.stdout)
            .unwrap()
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap()
}

#[test]
fn reviewed_update_preserves_extras_and_literal_links() {
    let t = Trees::new();
    fs::create_dir_all(t.a.join("dir/empty")).unwrap();
    fs::write(t.a.join("dir/file\nname"), b"hello").unwrap();
    fs::write(t.a.join("old"), b"replacement").unwrap();
    fs::write(t.b.join("old"), b"x").unwrap();
    fs::write(t.b.join("extra"), b"keep").unwrap();
    symlink("/missing/target", t.a.join("broken")).unwrap();
    assert!(t.run(&["sync"]).status.success());
    assert_eq!(fs::read(t.b.join("old")).unwrap(), b"x");
    assert!(!t.b.join("dir").exists());
    t.apply("sync");
    assert_eq!(fs::read(t.b.join("extra")).unwrap(), b"keep");
    assert_eq!(fs::read(t.b.join("old")).unwrap(), b"replacement");
    assert!(t.b.join("dir/empty").is_dir());
    assert_eq!(fs::read(t.b.join("dir/file\nname")).unwrap(), b"hello");
    assert_eq!(
        fs::read_link(t.b.join("broken")).unwrap(),
        Path::new("/missing/target")
    );
    assert_eq!(t.plan("sync")["changes"], 0);
    assert_eq!(t.run(&["verify"]).status.code(), Some(1));
    t.apply("mirror");
    assert!(t.run(&["verify"]).status.success());
}

#[test]
fn approval_binds_both_versions_policy_and_intent() {
    let t = Trees::new();
    fs::write(t.a.join("x"), b"source").unwrap();
    fs::write(t.b.join("extra"), b"keep").unwrap();
    let plan = t.plan("sync");
    let id = plan["id"].as_str().unwrap();
    for args in [
        &["mirror", "--apply", id][..],
        &["sync", "--checksum", "--apply", id],
    ] {
        assert!(!t.run(args).status.success());
    }
    fs::write(t.a.join("x"), b"another").unwrap();
    assert!(!t.run(&["sync", "--apply", id]).status.success());
    let plan = t.plan("mirror");
    fs::write(t.b.join("x"), b"late arrival").unwrap();
    assert!(!t
        .run(&["mirror", "--apply", plan["id"].as_str().unwrap()])
        .status
        .success());
    assert_eq!(fs::read(t.b.join("x")).unwrap(), b"late arrival");
    assert!(t.b.join("extra").exists());
}

#[test]
fn restored_timestamp_requires_content_check() {
    let t = Trees::new();
    let time = filetime::FileTime::from_unix_time(1_730_000_000, 10);
    for (file, bytes) in [(t.a.join("x"), b"a"), (t.b.join("x"), b"b")] {
        fs::write(&file, bytes).unwrap();
        filetime::set_file_mtime(file, time).unwrap();
    }
    assert_eq!(t.plan("sync")["changes"], 0);
    assert_eq!(t.run(&["verify"]).status.code(), Some(1));
    let p = last(&t.run(&["sync", "--checksum"]));
    assert_eq!(p["changes"], 1);
    let out = t.run(&["sync", "--checksum", "--apply", p["id"].as_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    assert!(t.run(&["verify"]).status.success());
}

#[test]
fn mirror_deletes_only_reviewed_descendants_and_repairs_mode() {
    let t = Trees::new();
    fs::create_dir_all(t.b.join("gone/sub")).unwrap();
    fs::write(t.b.join("gone/sub/file"), b"old").unwrap();
    fs::write(t.a.join("file"), b"abc").unwrap();
    t.apply("sync");
    fs::set_permissions(t.b.join("file"), fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(t.a.join("file"), fs::Permissions::from_mode(0o644)).unwrap();
    t.apply("mirror");
    assert!(!t.b.join("gone").exists());
    assert_eq!(
        fs::metadata(t.b.join("file")).unwrap().permissions().mode() & 0o777,
        0o644
    );
    assert!(t.run(&["verify"]).status.success());
}

#[test]
fn refuses_type_conflicts_and_interrupted_jobs() {
    let t = Trees::new();
    fs::create_dir(t.a.join("obj")).unwrap();
    symlink("outside", t.b.join("obj")).unwrap();
    let p = t.plan("mirror");
    assert_eq!(p["blocked"], true);
    assert!(!t
        .run(&["mirror", "--apply", p["id"].as_str().unwrap()])
        .status
        .success());
    assert!(t.b.join("obj").is_symlink());
    fs::create_dir(t.b.join(".whisk-transaction")).unwrap();
    assert!(!t.run(&["sync"]).status.success());
    assert!(t.b.join(".whisk-transaction").is_dir());
}

#[test]
fn rejects_overlapping_roots_and_remote_paths() {
    let mut t = Trees::new();
    t.b = t.a.join("nested");
    fs::create_dir(&t.b).unwrap();
    assert!(!t.run(&["sync"]).status.success());
    t.b = "peer:/file".into();
    assert!(!t.run(&["compare"]).status.success());
}

#[test]
fn missing_source_root_cannot_authorize_a_delete() {
    let t = Trees::new();
    fs::write(t.b.join("unique"), b"valuable").unwrap();
    let job = whisk::sync::compare(&t.a, &t.b, whisk::sync::Mode::Mirror, false).unwrap();
    let result = job.apply(job.id(), |_, _, _| fs::remove_dir(&t.a).unwrap());
    assert!(result.is_err());
    assert_eq!(fs::read(t.b.join("unique")).unwrap(), b"valuable");
}

#[test]
fn stale_library_review_cannot_publish_any_rows() {
    let t = Trees::new();
    for name in ["a", "b"] {
        fs::write(t.a.join(name), name).unwrap();
    }
    let job = whisk::sync::compare(&t.a, &t.b, whisk::sync::Mode::Update, false).unwrap();
    fs::write(t.a.join("b"), "changed").unwrap();
    assert!(job.apply(job.id(), |_, _, _| {}).is_err());
    assert_eq!(fs::read_dir(&t.b).unwrap().count(), 0);
}

#[test]
fn literal_link_bytes_and_nested_journals_are_protected() {
    let t = Trees::new();
    symlink("file/", t.a.join("link")).unwrap();
    symlink("file", t.b.join("link")).unwrap();
    assert!(!t.run(&["verify"]).status.success());
    t.apply("sync");
    assert_eq!(
        fs::read_link(t.b.join("link")).unwrap().as_os_str(),
        "file/"
    );
    fs::create_dir_all(t.b.join("nested/.whisk-transaction")).unwrap();
    assert!(!t.run(&["mirror"]).status.success());
}

#[test]
fn changed_stage_stops_publication_and_keeps_evidence() {
    use std::os::unix::fs::MetadataExt;
    let t = Trees::new();
    fs::write(t.a.join("x"), "new").unwrap();
    fs::write(t.b.join("x"), "prior").unwrap();
    let job = whisk::sync::compare(&t.a, &t.b, whisk::sync::Mode::Update, true).unwrap();
    let tx = t.b.join(".whisk-transaction");
    let expected = fs::metadata(t.b.join("x")).unwrap();
    assert!(job
        .apply(job.id(), |_, _, _| fs::write(tx.join("0"), "altered")
            .unwrap())
        .is_err());
    assert_eq!(fs::read(t.b.join("x")).unwrap(), b"prior");
    assert!(tx.join("journal").exists());
    let log = fs::read_to_string(tx.join("journal")).unwrap();
    assert!(log.contains(&format!(
        "destination={}:{}",
        expected.dev(),
        expected.ino()
    )));
    let staged = fs::metadata(tx.join("0")).unwrap();
    assert!(log.contains(&format!("staged={}:{}", staged.dev(), staged.ino())));
    assert!(!log.contains("committed"));
    assert!(!t.run(&["mirror"]).status.success());
}

#[test]
fn exclusions_protect_subtrees_and_their_parents() {
    let t = Trees::new();
    fs::create_dir_all(t.b.join("extra/cache")).unwrap();
    fs::write(t.b.join("extra/cache/keep"), "kept").unwrap();
    fs::write(t.b.join("extra/remove"), "old").unwrap();
    fs::write(t.a.join("cache"), "ignored").unwrap();
    let p = last(&t.run(&["mirror", "--exclude", "cache"]));
    assert_eq!(p["changes"], 1);
    let id = p["id"].as_str().unwrap();
    assert!(!t.run(&["mirror", "--apply", id]).status.success());
    let out = t.run(&["mirror", "--exclude", "cache", "--apply", id]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read(t.b.join("extra/cache/keep")).unwrap(), b"kept");
    assert!(!t.b.join("extra/remove").exists());
    assert!(!t.b.join("cache").exists());
}

#[test]
fn checksum_and_verify_use_xxh3_over_the_entire_file() {
    let t = Trees::new();
    fs::write(t.a.join("data"), vec![7; 524_289]).unwrap();
    let fast = last(&t.run(&["sync", "--checksum"]));
    assert_eq!(fast["algorithm"], "XXH3-128");
    let id = fast["id"].as_str().unwrap();
    assert_eq!(id.len(), 32);
    assert!(!t.run(&["sync", "--apply", id]).status.success());
    assert!(t
        .run(&["sync", "--checksum", "--apply", id])
        .status
        .success());
    assert_eq!(last(&t.run(&["verify"]))["algorithm"], "XXH3-128");
    let mut data = fs::read(t.b.join("data")).unwrap();
    assert_eq!(data, vec![7; 524_289]);
    data[524_288] = 9;
    fs::write(t.b.join("data"), data).unwrap();
    assert!(!t.run(&["verify"]).status.success());
}

#[test]
fn matching_link_text_still_preserves_link_time_without_following() {
    let t = Trees::new();
    let time = filetime::FileTime::from_unix_time(1234567, 345678);
    symlink("../missing", t.a.join("link")).unwrap();
    filetime::set_symlink_file_times(t.a.join("link"), time, time).unwrap();
    t.apply("sync");
    let mtime = || {
        filetime::FileTime::from_last_modification_time(
            &fs::symlink_metadata(t.b.join("link")).unwrap(),
        )
    };
    assert_eq!(mtime(), time);
    let later = filetime::FileTime::from_unix_time(1345678, 0);
    filetime::set_symlink_file_times(t.b.join("link"), later, later).unwrap();
    assert!(!t.run(&["verify"]).status.success());
    t.apply("sync");
    assert_eq!(mtime(), time);
}

#[test]
fn unreviewed_parent_permissions_and_protected_directories() {
    let t = Trees::new();
    for root in [&t.a, &t.b] {
        fs::create_dir(root.join("sub")).unwrap();
        fs::set_permissions(root.join("sub"), fs::Permissions::from_mode(0o1755)).unwrap();
    }
    fs::write(t.a.join("sub/file"), "change").unwrap();
    t.apply("sync");
    assert_eq!(
        fs::metadata(t.b.join("sub")).unwrap().permissions().mode() & 0o7777,
        0o1755
    );
    fs::set_permissions(t.a.join("sub"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(t.b.join("sub"), fs::Permissions::from_mode(0o555)).unwrap();
    fs::write(t.a.join("first"), "new").unwrap();
    fs::write(t.a.join("sub/second"), "new").unwrap();
    let plan = t.plan("sync");
    assert_eq!(plan["blocked"], false);
    let out = t.run(&["sync", "--apply", plan["id"].as_str().unwrap()]);
    fs::set_permissions(t.b.join("sub"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!out.status.success());
    assert!(!t.b.join("first").exists());
    assert!(!t.b.join(".whisk-transaction").exists());
}

#[test]
fn cancellation_during_preview_cannot_issue_an_approval() {
    use std::io::{BufRead, BufReader, Read};
    use std::process::Stdio;
    let t = Trees::new();
    for i in 0..1200 {
        fs::write(t.a.join(format!("{i:04}-{}", "x".repeat(100))), []).unwrap();
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_whisk"))
        .args(["sync", "--json", "--"])
        .arg(&t.a)
        .arg(&t.b)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    assert!(first.contains("\"change\""));
    // SAFETY: send SIGTERM only to this running child.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    let mut rest = String::new();
    reader.read_to_string(&mut rest).unwrap();
    assert!(!child.wait().unwrap().success());
    assert!(!rest.contains("\"event\":\"plan\""));
    assert!(rest.contains("\"event\":\"error\""));
}

#[test]
fn cancellation_while_staging_removes_only_private_data() {
    cancel_staging(libc::SIGTERM);
    cancel_staging(libc::SIGINT);
}

fn cancel_staging(signal: i32) {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    let t = Trees::new();
    fs::write(t.b.join("extra"), "keep").unwrap();
    for n in 0..850 {
        fs::write(t.a.join(n.to_string()), "sample").unwrap();
    }
    let plan = t.plan("mirror");
    let mut child = Command::new(env!("CARGO_BIN_EXE_whisk"))
        .args([
            "mirror",
            "--apply",
            plan["id"].as_str().unwrap(),
            "--json",
            "--",
        ])
        .arg(&t.a)
        .arg(&t.b)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(output.next().unwrap().unwrap().contains("\"progress\""));
    // SAFETY: only this test's subprocess is signalled.
    assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
    assert!(output.last().unwrap().unwrap().contains("\"error\""));
    assert!(!child.wait().unwrap().success());
    assert_eq!(fs::read(t.b.join("extra")).unwrap(), b"keep");
    assert_eq!(fs::read_dir(&t.b).unwrap().count(), 1);
}

#[test]
fn json_reports_bad_plan_ids_even_when_flag_follows_apply() {
    let t = Trees::new();
    let out = t.run(&["sync", "--apply", "invalid"]);
    assert!(!out.status.success());
    assert_eq!(last(&out)["event"], "error");
}

#[test]
fn copy_alias_and_escaped_commands_preserve_no_replace() {
    let t = Trees::new();
    fs::write(t.a.join("mirror"), "literal").unwrap();
    for args in [vec!["copy", "mirror", "one"], vec!["--", "mirror", "two"]] {
        let run = || {
            Command::new(env!("CARGO_BIN_EXE_whisk"))
                .current_dir(&t.a)
                .args(&args)
                .output()
                .unwrap()
        };
        assert!(run().status.success());
        assert_eq!(
            fs::read(t.a.join(args.last().unwrap())).unwrap(),
            b"literal"
        );
        assert!(!run().status.success());
    }
}

#[test]
fn mirror_never_removes_a_skipped_socket_or_an_unreviewed_alias() {
    let t = Trees::new();
    fs::create_dir(t.b.join("dir")).unwrap();
    let socket = t.b.join("dir/socket");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let plan = t.plan("mirror");
    assert_eq!(plan["skipped"], 1);
    assert_eq!(plan["blocked"], true);
    assert!(!t
        .run(&["mirror", "--apply", plan["id"].as_str().unwrap()])
        .status
        .success());
    assert!(socket.exists());
    fs::write(t.a.join("file"), b"new").unwrap();
    let unrelated = t.a.parent().unwrap().join("outside");
    fs::write(&unrelated, b"prior").unwrap();
    fs::hard_link(&unrelated, t.b.join("file")).unwrap();
    assert_eq!(t.plan("sync")["blocked"], true);
    assert_eq!(fs::read(unrelated).unwrap(), b"prior");
}

#[test]
fn a_locked_destination_fails_before_creating_a_transaction() {
    let t = Trees::new();
    fs::write(t.a.join("x"), b"data").unwrap();
    let plan = t.plan("sync");
    let dir = fs::File::open(&t.b).unwrap();
    rustix::fs::flock(&dir, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
    assert!(!t
        .run(&["sync", "--apply", plan["id"].as_str().unwrap()])
        .status
        .success());
    assert_eq!(fs::read_dir(&t.b).unwrap().count(), 0);
}

#[test]
fn cannot_select_private_transaction_contents_as_either_root() {
    let mut t = Trees::new();
    t.b = t.b.join(".whisk-transaction/slot");
    fs::create_dir_all(&t.b).unwrap();
    assert!(!t.run(&["sync"]).status.success());
    std::mem::swap(&mut t.a, &mut t.b);
    assert!(!t.run(&["mirror"]).status.success());
}

#[test]
fn late_occupant_during_staging_stops_the_whole_mirror() {
    let t = Trees::new();
    fs::write(t.a.join("a"), b"new").unwrap();
    fs::write(t.a.join("b"), b"new").unwrap();
    fs::write(t.b.join("extra"), b"keep").unwrap();
    let job = whisk::sync::compare(&t.a, &t.b, whisk::sync::Mode::Mirror, false).unwrap();
    let result = job.apply(job.id(), |_, n, _| {
        if n == 1 {
            fs::write(t.b.join("b"), b"late").unwrap();
        }
    });
    assert!(result.is_err());
    assert!(!t.b.join("a").exists());
    assert_eq!(fs::read(t.b.join("b")).unwrap(), b"late");
    assert_eq!(fs::read(t.b.join("extra")).unwrap(), b"keep");
    assert!(t.b.join(".whisk-transaction/journal").is_file());
}

#[test]
fn help_handles_a_closed_pipe_without_panicking() {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    let (reader, writer) = UnixStream::pair().unwrap();
    drop(reader);
    let result = Command::new(env!("CARGO_BIN_EXE_whisk"))
        .arg("--help")
        .stdout(OwnedFd::from(writer))
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}
