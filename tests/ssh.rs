//! Run the real CLI, bootstrap and helper in isolated homes. The stand-in for
//! ssh lets us inject failure after a complete stream or before setup.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("remote")).unwrap();
    fs::write(
        root.join("ssh"),
        r#"#!/bin/sh
set -eu
export HOME="$PWD/remote"
while [ "$1" != -- ]; do shift; done
[ "$2" = studio ] && [ "$#" = 3 ] || exit 2
echo login >> logins
case "$FAULT" in
    exit) /bin/sh -c "$3"; exit 17 ;;
    noise) echo banner ;;
    *) exec /bin/sh -c "$3" ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(root.join("ssh"), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn run(root: &Path, src: &str, dst: &str, fault: &str, success: bool) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_whisk"))
        .args(["-q", src, dst])
        .current_dir(root)
        .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
        .env("WHISK_SSH_CHANNELS", "1")
        .env("FAULT", fault)
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&result.stderr).into_owned();
    assert_eq!(result.status.success(), success, "{errors}");
    assert!(result.stdout.is_empty());
    errors
}

#[test]
fn single_login_bootstraps_and_round_trips_unusual_names() {
    let tmp = fixture();
    let root = tmp.path();
    fs::write(root.join("file"), b"sample").unwrap();
    let dst = "studio:quotes '$HOME' ; $(touch BAD)\n";
    assert!(run(root, "file", dst, "", true).is_empty());
    assert!(run(root, dst, "copy", "", true).is_empty());
    assert_eq!(fs::read(root.join("copy")).unwrap(), b"sample");
    assert_eq!(
        fs::read_to_string(root.join("logins")).unwrap(),
        "login\nlogin\n"
    );
    assert!(!root.join("remote/BAD").exists());
}

#[test]
fn a_bad_ssh_exit_after_receiving_the_entire_file_cannot_publish() {
    let tmp = fixture();
    let root = tmp.path();
    fs::write(root.join("remote/file"), b"sample").unwrap();
    assert!(run(root, "studio:file", "copy", "exit", false).contains("17"));
    assert!(!root.join("copy").exists());
    assert!(fs::read_dir(root).unwrap().all(|e| !e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".whisk-")));
}

#[test]
fn remote_to_remote_and_host_options_never_invoke_ssh() {
    let tmp = fixture();
    let root = tmp.path();
    for name in ["studio:x", "bob@-bad:x", "a;b:x"] {
        let dst = if name == "studio:x" {
            "other:copy"
        } else {
            "copy"
        };
        run(root, name, dst, "", false);
    }
    assert!(!root.join("logins").exists());
}

#[test]
fn unexpected_login_output_aborts_before_copying() {
    let tmp = fixture();
    let root = tmp.path();
    fs::write(root.join("file"), b"sample").unwrap();
    assert!(run(root, "file", "studio:copy", "noise", false).contains("SSH setup failed"));
    assert!(!root.join("remote/copy").exists());
}

#[test]
fn selection_round_trips_without_unselected_siblings() {
    let tmp = fixture();
    let root = tmp.path();
    fs::create_dir_all(root.join("source/folder")).unwrap();
    fs::write(root.join("source/folder/.hidden"), b"content").unwrap();
    fs::write(root.join("source/skip"), b"not selected").unwrap();
    fs::write(root.join("source/#note"), b"note").unwrap();
    fs::write(root.join("list"), b"folder\0#note\0").unwrap();
    for (src, dest) in [("source", "studio:out"), ("studio:out", "back")] {
        let result = Command::new(env!("CARGO_BIN_EXE_whisk"))
            .args(["--files-from0", src, dest])
            .current_dir(root)
            .stdin(fs::File::open(root.join("list")).unwrap())
            .env("FAULT", "")
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .env("WHISK_SSH_CHANNELS", "1")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(!root.join("remote/out/skip").exists());
        fs::write(root.join("remote/out/unselected"), b"stay").unwrap();
    }
    assert_eq!(
        fs::read(root.join("back/folder/.hidden")).unwrap(),
        b"content"
    );
    assert_eq!(fs::read(root.join("back/#note")).unwrap(), b"note");
    assert!(!root.join("back/unselected").exists());
}
