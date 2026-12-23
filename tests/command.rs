//! The `whisk` command from the outside, with a stand-in for `ssh` that runs
//! the other end on this computer in a home folder of its own.
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// A folder to work in, and a home folder that stands for the other computer's.
struct Desk {
    _temp: tempfile::TempDir,
    here: PathBuf,
    home: PathBuf,
}

const SSH: &str = "#!/bin/sh
# Whisk first asks for the settings, to see if a cable could be used.
[ \"$1\" = -G ] && exit 1
for arg do command=$arg; done
echo call >> \"${0%/*}/calls\"
export SSH_CONNECTION='127.0.0.1 12345 127.0.0.1 22' HOME=\"${0%/*}/home\"
exec /bin/sh -c \"$command\"
";

impl Desk {
    fn new() -> io::Result<Self> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let (here, home) = (base.join("here"), base.join("home"));
        fs::create_dir(&here)?;
        fs::create_dir(&home)?;
        fs::write(base.join("ssh"), SSH)?;
        fs::set_permissions(base.join("ssh"), fs::Permissions::from_mode(0o700))?;
        Ok(Self {
            _temp: temp,
            here,
            home,
        })
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_whisk"));
        let tools = self.here.parent().unwrap().display();
        let path = std::env::var("PATH").unwrap();
        command
            .args(args)
            .current_dir(&self.here)
            .env("PATH", format!("{tools}:{path}"))
            .stdin(Stdio::null());
        command
    }

    fn whisk(&self, line: &str) -> io::Result<Output> {
        self.command(&line.split_whitespace().collect::<Vec<_>>())
            .output()
    }

    /// Run it, and expect this exit code.
    fn run(&self, line: &str, code: i32) -> io::Result<(String, String)> {
        let output = self.whisk(line)?;
        let (out, err) = (text(&output.stdout), text(&output.stderr));
        assert_eq!(output.status.code(), Some(code), "{line}\n{out}{err}");
        Ok((out, err))
    }

    fn calls(&self) -> usize {
        fs::read_to_string(self.here.with_file_name("calls")).map_or(0, |s| s.lines().count())
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn fill(root: &Path, items: &[(&str, &str)]) -> io::Result<()> {
    for (name, contents) in items {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, contents)?;
    }
    Ok(())
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{:?}: {e}", path.as_ref()))
}

/// Everything below a folder, in order.
fn tree(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, all: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let name = path.strip_prefix(root).unwrap().to_str().unwrap();
            if name != ".local" {
                all.push(name.to_owned());
                if entry.file_type().unwrap().is_dir() {
                    walk(root, &path, all);
                }
            }
        }
    }
    let mut all = Vec::new();
    walk(root, root, &mut all);
    all.sort();
    all
}

#[test]
fn copies_go_into_a_folder_or_get_a_new_name() -> io::Result<()> {
    // The same command lines work here, to another computer, and from one.
    for (from, to) in [("", ""), ("", "mac:"), ("mac:", "")] {
        let desk = Desk::new()?;
        let side = |host: &str| {
            if host.is_empty() {
                &desk.here
            } else {
                &desk.home
            }
        };
        let (src, dst) = (side(from), side(to));
        fill(
            src,
            &[("photos/a", "a"), ("notes.txt", "n"), ("deep/er/x", "x")],
        )?;
        fs::create_dir(dst.join("backup"))?;
        let run = |line: &str, code| desk.run(&line.replace('<', from).replace('>', to), code);
        run("<photos >backup", 0)?;
        assert_eq!(read(dst.join("backup/photos/a")), "a");
        run("<photos >vacation", 0)?;
        assert_eq!(read(dst.join("vacation/a")), "a");
        run("<notes.txt >backup/annual.txt", 0)?;
        assert_eq!(read(dst.join("backup/annual.txt")), "n");
        run("<notes.txt >new/", 0)?;
        assert_eq!(read(dst.join("new/notes.txt")), "n");
        // Items from different folders, in one go.
        run("<photos <notes.txt <deep/er >all", 0)?;
        assert_eq!(
            tree(&dst.join("all")),
            ["er", "er/x", "notes.txt", "photos", "photos/a"]
        );
        // Nothing is ever replaced.
        fs::write(src.join("notes.txt"), "newer")?;
        let (_, err) = run("<notes.txt <photos/a >all", 2)?;
        assert!(
            err.contains("notes.txt: already at the destination"),
            "{err}"
        );
        assert_eq!(read(dst.join("all/notes.txt")), "n");
        assert_eq!(read(dst.join("all/a")), "a");
        run("<photos >backup/annual.txt", 1)?;
        run("<missing >backup", 1)?;
        run("<notes.txt >no/such/folder", 1)?;
        assert!(!tree(dst).iter().any(|name| name.contains(".whisk")));
    }
    Ok(())
}

#[test]
fn a_folder_is_never_copied_into_itself() -> io::Result<()> {
    let desk = Desk::new()?;
    fill(&desk.here, &[("a/b/c", "c")])?;
    for line in ["a a/b", "a a", "a a/new", "sync a a/b"] {
        desk.run(line, 1)?;
    }
    assert_eq!(tree(&desk.here), ["a", "a/b", "a/b/c"]);
    desk.run("a/b/c .", 0)?;
    assert_eq!(read(desk.here.join("c")), "c");
    Ok(())
}

#[test]
fn a_sync_adds_and_replaces_and_deletes_only_when_told() -> io::Result<()> {
    for (from, to) in [("", ""), ("", "mac:"), ("mac:", "")] {
        let desk = Desk::new()?;
        let side = |host: &str| {
            if host.is_empty() {
                &desk.here
            } else {
                &desk.home
            }
        };
        let (src, dst) = (side(from), side(to));
        fill(src, &[("work/a", "one"), ("work/sub/b", "two")])?;
        let run = |line: &str, code| desk.run(&line.replace('<', from).replace('>', to), code);
        // A preview changes nothing, not even for a new destination.
        let (out, err) = run("sync -n <work >copy", 0)?;
        assert_eq!(out, "add       a\nadd       sub\nadd       sub/b\n");
        assert!(err.contains("3 items to add"), "{err}");
        assert!(!dst.join("copy").exists());
        run("sync <work >copy", 0)?;
        assert_eq!(tree(&dst.join("copy")), ["a", "sub", "sub/b"]);
        let (_, err) = run("sync <work/ >copy/", 0)?;
        assert!(err.contains("up to date"), "{err}");
        fs::write(src.join("work/a"), "longer")?;
        fill(dst, &[("copy/mine", "keep"), ("copy/old/x", "x")])?;
        run("sync --only sub <work >copy", 0)?;
        assert_eq!(read(dst.join("copy/a")), "one");
        run("sync --exclude old <work >copy", 0)?;
        assert_eq!(read(dst.join("copy/a")), "longer");
        // Without a terminal, deleting needs agreement in advance.
        let (_, err) = run("sync --delete <work >copy", 1)?;
        assert!(err.contains("--yes"), "{err}");
        assert_eq!(read(dst.join("copy/mine")), "keep");
        run("sync --delete --yes --exclude old <work >copy", 0)?;
        assert_eq!(
            tree(&dst.join("copy")),
            ["a", "old", "old/x", "sub", "sub/b"]
        );
        // An empty source needs a person, whatever the options say.
        fs::create_dir(src.join("empty"))?;
        run("sync --delete --yes <empty >copy", 1)?;
        assert!(dst.join("copy/a").exists());
        // A folder that cannot be read is named, and is not a success.
        if from != to {
            continue;
        }
        let locked = |mode| {
            [src.join("work/sub"), dst.join("copy/sub")]
                .iter()
                .try_for_each(|path| fs::set_permissions(path, fs::Permissions::from_mode(mode)))
        };
        locked(0o000)?;
        for line in ["sync <work >copy", "sync -n <work >copy"] {
            let (_, err) = run(line, 2)?;
            assert!(err.contains("left out sub: permission denied"), "{err}");
            assert!(err.contains("Everything else is up to date"), "{err}");
        }
        // Extras can be the only copy of what is in there, so they stay too.
        fill(dst, &[("copy/moved", "photo")])?;
        for line in [
            "sync -n --delete <work >copy",
            "sync --delete --yes <work >copy",
        ] {
            let (_, err) = run(line, 2)?;
            assert!(err.contains("Kept"), "{err}");
            assert!(dst.join("copy/moved").exists());
        }
        locked(0o755)?;
        run("sync --delete --yes <work >copy", 0)?;
        assert!(!dst.join("copy/moved").exists());
    }
    Ok(())
}

#[test]
fn contents_are_compared_on_request() -> io::Result<()> {
    let desk = Desk::new()?;
    fill(&desk.here, &[("a/f", "one"), ("b/f", "two")])?;
    let time = filetime::FileTime::from_unix_time(1_700_000_000, 0);
    for name in ["a/f", "b/f", "a", "b"] {
        filetime::set_file_mtime(desk.here.join(name), time)?;
    }
    desk.run("sync a b", 0)?;
    assert_eq!(read(desk.here.join("b/f")), "two");
    desk.run("sync -c --verify a b", 0)?;
    assert_eq!(read(desk.here.join("b/f")), "one");
    Ok(())
}

#[test]
fn conflicts_stop_a_sync_unless_they_are_left_out() -> io::Result<()> {
    let desk = Desk::new()?;
    fill(
        &desk.here,
        &[("a/x/in", "1"), ("a/y", "2"), ("b/x", "mine")],
    )?;
    let (_, err) = desk.run("sync a b", 1)?;
    assert!(
        err.contains("\n  x") && err.contains("--skip-conflicts"),
        "{err}"
    );
    assert!(!desk.here.join("b/y").exists());
    assert!(desk.run("sync -n a b", 2)?.0.contains("conflict  x\n"));
    let (_, err) = desk.run("sync --skip-conflicts a b", 2)?;
    assert!(err.contains("left out x: conflict"), "{err}");
    assert_eq!(read(desk.here.join("b/x")), "mine");
    assert_eq!(read(desk.here.join("b/y")), "2");
    Ok(())
}

#[test]
fn links_and_the_home_folder_are_followed_where_people_expect_it() -> io::Result<()> {
    let desk = Desk::new()?;
    fill(&desk.home, &[("real/a", "a")])?;
    symlink("real", desk.home.join("link"))?;
    desk.run("mac:~/link copied", 0)?;
    assert_eq!(fs::read_link(desk.here.join("copied"))?, Path::new("real"));
    desk.run("mac:link/ whole", 0)?;
    assert_eq!(read(desk.here.join("whole/a")), "a");
    desk.run("sync mac:~/link synced", 0)?;
    assert_eq!(read(desk.here.join("synced/a")), "a");
    desk.run("whole mac:link", 0)?;
    assert_eq!(read(desk.home.join("real/whole/a")), "a");
    desk.run("whole mac:", 0)?;
    assert_eq!(read(desk.home.join("whole/a")), "a");
    Ok(())
}

#[test]
fn one_login_serves_a_whole_command() -> io::Result<()> {
    let desk = Desk::new()?;
    fill(&desk.home, &[("a/x", "1"), ("b/y", "2"), ("c/z", "3")])?;
    desk.run("mac:a/x mac:b/y mac:c/z out", 0)?;
    assert_eq!((tree(&desk.here.join("out")).len(), desk.calls()), (3, 1));
    desk.run("out/x out mac:a out/y mac:new", 1)?;
    desk.run("out/x out out/y mac:new", 0)?;
    assert_eq!(desk.calls(), 2);
    // A mistake on this side is found before anyone has to log in.
    desk.run("missing mac:new", 1)?;
    assert_eq!(desk.calls(), 2);
    Ok(())
}

#[test]
fn json_tells_a_program_everything() -> io::Result<()> {
    let desk = Desk::new()?;
    fill(&desk.here, &[("a/x", "12345"), ("b/keep", "")])?;
    let events = |line: &str, code| -> io::Result<Vec<serde_json::Value>> {
        let (out, err) = desk.run(line, code)?;
        assert_eq!(err, "");
        let lines = out.lines();
        Ok(lines.map(|l| serde_json::from_str(l).unwrap()).collect())
    };
    let found = events("sync --json -n a b", 0)?;
    assert_eq!(found[0]["event"], "change");
    assert_eq!(
        (&found[0]["action"], &found[0]["path"]),
        (&"add".into(), &"x".into())
    );
    let found = events("sync --json a b", 0)?;
    let done = found.last().unwrap();
    assert_eq!(done["event"], "done");
    assert_eq!((&done["items"], &done["bytes"]), (&1.into(), &5.into()));
    assert_eq!(done["transport"], "local");
    let found = events("--json a/x b", 2)?;
    assert!(found
        .iter()
        .any(|e| e["event"] == "skipped" && e["path"] == "x"));
    let found = events("--json none b", 1)?;
    assert_eq!(found.last().unwrap()["event"], "error");
    Ok(())
}

/// The person agrees or not, in a real terminal.
#[test]
#[cfg(target_os = "macos")]
fn a_terminal_can_answer() -> io::Result<()> {
    let desk = Desk::new()?;
    fill(&desk.here, &[("a/x", "1"), ("b/x", "1"), ("b/extra", "2")])?;
    fs::create_dir(desk.here.join("empty"))?;
    let answer = |line: &str, reply: &str| -> io::Result<String> {
        let mut script = Command::new("/usr/bin/script");
        let whisk = desk.command(&[]);
        for (key, value) in whisk.get_envs() {
            script.env(key, value.unwrap());
        }
        let mut child = script
            .args(["-q", "/dev/null", env!("CARGO_BIN_EXE_whisk")])
            .args(line.split_whitespace())
            .current_dir(&desk.here)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        writeln!(child.stdin.as_mut().unwrap(), "{reply}")?;
        let mut input = child.stdin.take();
        let output = child.wait_with_output()?;
        input.take();
        Ok(text(&output.stdout))
    };
    let shown = answer("sync --delete a b", "n")?;
    assert!(shown.contains("Delete 1 item from b?"), "{shown}");
    assert!(shown.contains("  extra") && shown.contains("nothing was changed"));
    assert!(desk.here.join("b/extra").exists());
    answer("sync --delete a b", "y")?;
    assert!(!desk.here.join("b/extra").exists());
    let shown = answer("sync --delete --yes empty b", "y")?;
    assert!(shown.contains("nothing to copy"), "{shown}");
    assert!(tree(&desk.here.join("b")).is_empty());
    Ok(())
}
