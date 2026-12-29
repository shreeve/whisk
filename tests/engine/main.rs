//! What people rely on, checked through the public API: between two folders on
//! this computer, and in both directions through the helper that SSH starts.
mod browse;
mod changes;
mod compare;
mod details;
mod links;
mod stop;
mod sync;
#[cfg(target_os = "macos")]
mod volumes;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use whisk::job::Cancellation;
use whisk::sync::remote::{Direction, Endpoint, Route};
use whisk::sync::{Action, Consent, Mode, Outcome, Reason, Request, Scope};
use whisk::transfer::{self, Review};
use whisk::Transport;

/// `ssh` for this process only: it runs the command here, with a home folder
/// of its own. As with a real server, the helper outlives a killed client just
/// long enough to clean up. Set WHISK_TEST_SOCKET to test a real login instead.
fn endpoint(direction: Direction) -> Endpoint {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    let control = std::env::var_os("WHISK_TEST_SOCKET").map(PathBuf::from);
    if control.is_none() {
        HOME.get_or_init(|| {
            let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("home");
            let _ = fs::remove_dir_all(&home);
            fs::create_dir_all(&home).unwrap();
            let ssh = home.join("ssh");
            let script = "#!/bin/sh\nset -eu\nfor arg do command=$arg; done\n\
                 export SSH_CONNECTION='fe80::1%en0 12345 127.0.0.1 22' HOME=\"${0%/*}\"\n\
                 /bin/sh -c \"$command\" <&0 &\nwait $!\n";
            fs::write(&ssh, script).unwrap();
            fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
            let path = std::env::var("PATH").unwrap();
            std::env::set_var("PATH", format!("{}:{path}", home.display()));
            home
        });
    }
    Endpoint {
        host: "127.0.0.1".into(),
        control,
        helper: env!("CARGO_BIN_EXE_whisk-engine").into(),
        route: Route::Ssh,
        direction,
    }
}

const ROUTES: [Option<Direction>; 3] = [None, Some(Direction::Push), Some(Direction::Pull)];

/// The same promises hold on every route.
fn everywhere(test: impl Fn(&mut Pair) -> io::Result<()>) -> io::Result<()> {
    for route in ROUTES {
        let mut pair = Pair::new(route)?;
        test(&mut pair).map_err(|e| io::Error::other(format!("{}: {e}", pair.name())))?;
    }
    Ok(())
}

struct Pair {
    temp: tempfile::TempDir,
    peer: Option<Endpoint>,
    request: Request,
}

impl Pair {
    fn new(route: Option<Direction>) -> io::Result<Self> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        for name in ["src", "dst"] {
            fs::create_dir(base.join(name))?;
        }
        Ok(Self {
            temp,
            peer: route.map(endpoint),
            request: Request::new(base.join("src"), base.join("dst"), Scope::All),
        })
    }

    fn local() -> io::Result<Self> {
        Self::new(None)
    }

    fn name(&self) -> String {
        self.peer
            .as_ref()
            .map_or("local".into(), |p| format!("{:?}", p.direction))
    }

    fn src(&self, name: &str) -> PathBuf {
        self.request.source.join(name)
    }

    fn dst(&self, name: &str) -> PathBuf {
        self.request.destination.join(name)
    }

    /// Files are named "folder/file", and a folder ends with a slash.
    fn fill(root: &Path, items: &[(&str, &str)]) -> io::Result<()> {
        for (name, text) in items {
            let path = root.join(name);
            if name.ends_with('/') {
                fs::create_dir_all(path)?;
                continue;
            }
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, text)?;
        }
        Ok(())
    }

    fn source(&self, items: &[(&str, &str)]) -> io::Result<()> {
        Self::fill(&self.request.source, items)
    }

    fn destination(&self, items: &[(&str, &str)]) -> io::Result<()> {
        Self::fill(&self.request.destination, items)
    }

    fn select(&mut self, names: &[&str]) {
        self.request.scope = Scope::Selected(names.iter().map(OsString::from).collect());
    }

    fn compare(&self) -> io::Result<Review> {
        self.compare_with(&Cancellation::default())
    }

    fn compare_with(&self, cancel: &Cancellation) -> io::Result<Review> {
        transfer::compare(&self.request, self.peer.as_ref(), cancel)
    }

    /// Agree to everything that the review shows.
    fn apply(&self, review: Review) -> io::Result<Outcome> {
        let consent = Consent {
            deletions: review.summary().deletions,
            confirm_empty: true,
        };
        review.apply(&self.request, consent)
    }

    fn sync(&self) -> io::Result<Outcome> {
        self.apply(self.compare()?)
    }

    fn copy(&mut self, names: &[&str]) -> io::Result<Outcome> {
        self.select(names);
        self.request.mode = Mode::Copy;
        let (outcome, transport) =
            transfer::copy(&self.request, self.peer.as_ref(), &Cancellation::default())?;
        let expected = match self.peer {
            None => Transport::Local,
            Some(_) => Transport::Ssh,
        };
        assert_eq!(transport, expected);
        Ok(outcome)
    }

    /// Nothing is left to do, and no temporary items remain.
    fn settled(&self) -> io::Result<()> {
        for (path, (action, reason)) in decisions(&self.compare()?)? {
            let done = matches!(action, Action::Skip | Action::Keep | Action::Protect);
            assert!(done, "{}: {path} {action:?} {reason:?}", self.name());
        }
        self.tidy()
    }

    /// A stopped helper can need a moment to clean up.
    fn tidy(&self) -> io::Result<()> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let left = leftovers(&self.request.destination)?;
            if left.is_empty() {
                return Ok(());
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{}: {left:?}",
                self.name()
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

/// Some tests leave items that not even their owner can remove at once.
impl Drop for Pair {
    /// Some tests leave items that refuse to be removed. Unlock those first.
    fn drop(&mut self) {
        if fs::remove_dir_all(self.temp.path()).is_ok() {
            return;
        }
        // From the outside in. `chmod -R` would wait for a writer at a named
        // pipe.
        let mut find = Command::new("find");
        find.arg(self.temp.path()).args(["!", "-type", "p"]);
        #[cfg(target_os = "macos")]
        find.args(["-exec", "chmod", "-N", "{}", ";"]);
        find.args(["-exec", "chmod", "u+rwx", "{}", ";"]);
        let _ = find.stderr(std::process::Stdio::null()).status();
    }
}

fn leftovers(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for item in fs::read_dir(root)? {
        let item = item?;
        if item.file_name().to_string_lossy().starts_with(".whisk-") {
            found.push(item.path());
        } else if item.file_type()?.is_dir() {
            // A folder that denies reading has nothing private inside.
            found.extend(leftovers(&item.path()).unwrap_or_default());
        }
    }
    Ok(found)
}

fn decisions(review: &Review) -> io::Result<BTreeMap<String, (Action, Reason)>> {
    review
        .rows()
        .map(|row| row.map(|r| (r.path.to_str().unwrap().to_owned(), (r.action, r.reason))))
        .collect()
}

fn skips(outcome: &Outcome) -> Vec<(&str, &'static str)> {
    let skipped = outcome.skipped.iter();
    skipped
        .map(|s| (s.path.to_str().unwrap(), s.kind))
        .collect()
}

/// A date that a file written during the test never has.
fn age(path: &Path) -> io::Result<()> {
    let time = filetime::FileTime::from_unix_time(1_700_000_000, 123_456_789);
    filetime::set_symlink_file_times(path, time, time)
}

fn mode(path: &Path, mode: u32) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

fn run(program: &str, args: &[&str], path: &Path) -> io::Result<()> {
    let status = Command::new(program).args(args).arg(path).status()?;
    assert!(status.success(), "{program} {args:?}");
    Ok(())
}

const DENIED: &str = "permission denied";
const GONE: &str = "no longer there";
const KEPT: &str = "extra, kept because something else could not be copied";
const TAKEN: &str = "already at the destination";
const CHANGED: &str = "changed at the destination";
