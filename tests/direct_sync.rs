//! A one-pass local sync takes files as they are and keeps going.
use std::fs;
use std::io;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use whisk::job::Cancellation;
use whisk::sync::{Action, CopyOutcome, Mode, Request, Review, Scope, SyncAuthorization};

struct Pair {
    _temp: tempfile::TempDir,
    src: PathBuf,
    dst: PathBuf,
}

impl Pair {
    fn new() -> io::Result<Self> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let (src, dst) = (base.join("src"), base.join("dst"));
        fs::create_dir(&src)?;
        fs::create_dir(&dst)?;
        Ok(Self {
            _temp: temp,
            src,
            dst,
        })
    }

    fn request(&self, mode: Mode) -> Request {
        let mut request = Request::new(&self.src, &self.dst, Scope::All);
        request.mode = mode;
        request
    }

    fn review(&self, mode: Mode) -> io::Result<Review> {
        self.request(mode).compare(&Cancellation::default())
    }

    fn apply(&self, mode: Mode, review: Review) -> io::Result<CopyOutcome> {
        let request = self.request(mode);
        let consent = SyncAuthorization {
            quiescent: true,
            deletions: review.summary().deletions,
            confirm_empty: true,
        };
        review.approve_sync(&request, consent)?.sync(&request)
    }

    /// Another quick sync finds nothing to do, and no temporary files remain.
    fn clean(&self, mode: Mode) -> io::Result<()> {
        let review = self.review(mode)?;
        for row in review.page(0, 256)? {
            assert!(matches!(row.action, Action::Skip | Action::Keep), "{row:?}");
        }
        self.tidy(&self.dst)
    }

    fn tidy(&self, dir: &Path) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            assert!(
                !entry.file_name().to_string_lossy().starts_with(".whisk-"),
                "{entry:?}"
            );
            if entry.file_type()?.is_dir() {
                self.tidy(&entry.path())?;
            }
        }
        Ok(())
    }
}

fn age(path: &Path) -> io::Result<()> {
    filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(1_700_000_000, 5))
}

fn skips(outcome: &CopyOutcome) -> Vec<(String, &'static str)> {
    let name = |p: &Path| p.to_str().unwrap().to_owned();
    outcome
        .skipped
        .iter()
        .map(|s| (name(&s.path), s.kind))
        .collect()
}

#[test]
fn mirror_applies_everything_and_a_second_sync_is_clean() -> io::Result<()> {
    let p = Pair::new()?;
    for dir in ["src/new/deep", "src/same", "dst/same", "dst/extra/deep"] {
        fs::create_dir_all(p.src.parent().unwrap().join(dir))?;
    }
    fs::write(p.src.join("new/deep/file"), vec![7; 3_000_000])?;
    fs::write(p.src.join("new/empty"), b"")?;
    fs::set_permissions(
        p.src.join("new/deep/file"),
        fs::Permissions::from_mode(0o640),
    )?;
    symlink("deep/file", p.src.join("new/link"))?;
    fs::write(p.src.join("same/replace"), b"new contents")?;
    fs::write(p.dst.join("same/replace"), b"old")?;
    fs::write(p.src.join("same/date"), b"equal")?;
    fs::write(p.dst.join("same/date"), b"equal")?;
    age(&p.src.join("same/date"))?;
    fs::write(p.src.join("same/first"), b"linked")?;
    fs::hard_link(p.src.join("same/first"), p.src.join("same/second"))?;
    fs::write(p.dst.join("extra/deep/file"), b"extra")?;
    fs::write(p.dst.join("extra/.hidden"), b"extra")?;
    age(&p.src.join("new/deep"))?;
    age(&p.src.join("same"))?;
    let review = p.review(Mode::Mirror)?;
    let bytes = review.summary().bytes_to_copy;
    let outcome = p.apply(Mode::Mirror, review)?;
    assert!(outcome.complete());
    assert_eq!(skips(&outcome), []);
    assert_eq!(
        outcome.published_bytes,
        bytes - 6,
        "a linked name copies no data"
    );
    assert_eq!(fs::read(p.dst.join("new/deep/file"))?, vec![7; 3_000_000]);
    assert_eq!(
        fs::read_link(p.dst.join("new/link"))?,
        Path::new("deep/file")
    );
    assert_eq!(fs::read(p.dst.join("same/replace"))?, b"new contents");
    let inode = |name: &str| fs::metadata(p.dst.join(name)).map(|m| m.ino());
    assert_eq!(inode("same/first")?, inode("same/second")?);
    for name in ["new/deep/file", "new/deep", "same", "same/date"] {
        let (a, b) = (
            fs::metadata(p.src.join(name))?,
            fs::metadata(p.dst.join(name))?,
        );
        assert_eq!(
            (a.mode(), a.mtime(), a.mtime_nsec()),
            (b.mode(), b.mtime(), b.mtime_nsec()),
            "{name}"
        );
    }
    assert!(!p.dst.join("extra").exists());
    p.clean(Mode::Mirror)
}

#[test]
fn changes_after_the_preview_do_not_stop_the_sync() -> io::Result<()> {
    let p = Pair::new()?;
    for name in ["edited", "date", "gone", "taken", "z-last", "folder/child"] {
        fs::create_dir_all(p.src.join(name).parent().unwrap())?;
        fs::write(p.src.join(name), b"first")?;
    }
    fs::create_dir(p.src.join("gone-folder"))?;
    fs::write(p.src.join("gone-folder/file"), b"first")?;
    fs::write(p.dst.join("date"), b"first")?;
    age(&p.dst.join("date"))?;
    let review = p.review(Mode::Update)?;
    fs::write(p.src.join("edited"), b"second, longer")?;
    fs::write(p.src.join("date"), b"later")?;
    fs::write(p.src.join("folder/later"), b"new")?;
    fs::remove_file(p.src.join("gone"))?;
    fs::remove_dir_all(p.src.join("gone-folder"))?;
    fs::write(p.dst.join("taken"), b"someone else's")?;
    let outcome = p.apply(Mode::Update, review)?;
    assert!(outcome.complete());
    assert_eq!(
        skips(&outcome),
        [
            ("gone".to_owned(), "no longer there"),
            ("gone-folder".to_owned(), "no longer there"),
            ("taken".to_owned(), "changed at the destination"),
        ]
    );
    assert_eq!(fs::read(p.dst.join("edited"))?, b"second, longer");
    assert_eq!(fs::read(p.dst.join("date"))?, b"later");
    assert_eq!(fs::read(p.dst.join("z-last"))?, b"first");
    assert_eq!(fs::read(p.dst.join("taken"))?, b"someone else's");
    assert!(!p.dst.join("gone-folder").exists());
    // The next quick sync picks up the rest.
    let review = p.review(Mode::Update)?;
    assert_eq!(skips(&p.apply(Mode::Update, review)?), []);
    assert_eq!(fs::read(p.dst.join("folder/later"))?, b"new");
    p.clean(Mode::Update)
}

#[test]
fn unreadable_files_are_skipped_and_listed() -> io::Result<()> {
    let p = Pair::new()?;
    fs::write(p.src.join("a-locked"), b"secret")?;
    fs::write(p.src.join("b"), b"copied")?;
    fs::set_permissions(p.src.join("a-locked"), fs::Permissions::from_mode(0o000))?;
    let review = p.review(Mode::Update)?;
    let outcome = p.apply(Mode::Update, review)?;
    assert_eq!(
        skips(&outcome),
        [("a-locked".to_owned(), "permission denied")]
    );
    assert_eq!(fs::read(p.dst.join("b"))?, b"copied");
    p.tidy(&p.dst)
}

#[test]
fn deletes_only_reviewed_items_that_are_still_extra() -> io::Result<()> {
    let p = Pair::new()?;
    fs::write(p.src.join("keep"), b"keep")?;
    fs::create_dir(p.dst.join("folder"))?;
    for name in ["a-extra", "b-edited", "c-returned", "folder/old"] {
        fs::write(p.dst.join(name), b"extra")?;
    }
    let review = p.review(Mode::Mirror)?;
    assert_eq!(review.summary().deletions, 5);
    fs::write(p.dst.join("b-edited"), b"new work here")?;
    fs::write(p.src.join("c-returned"), b"back")?;
    fs::write(p.dst.join("folder/unseen"), b"never reviewed")?;
    let outcome = p.apply(Mode::Mirror, review)?;
    let changed = "changed at the destination";
    assert_eq!(
        skips(&outcome),
        ["b-edited", "c-returned", "folder"].map(|n| (n.to_owned(), changed))
    );
    assert!(!p.dst.join("a-extra").exists() && !p.dst.join("folder/old").exists());
    assert_eq!(fs::read(p.dst.join("b-edited"))?, b"new work here");
    assert_eq!(fs::read(p.dst.join("folder/unseen"))?, b"never reviewed");
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn an_extra_copy_of_a_protected_folder_can_be_removed() -> io::Result<()> {
    let p = Pair::new()?;
    fs::write(p.src.join("keep"), b"keep")?;
    let rule = |args: &[&str], name: &str| -> io::Result<()> {
        let status = std::process::Command::new("/bin/chmod")
            .args(args)
            .arg(p.dst.join(name))
            .status()?;
        assert!(status.success());
        Ok(())
    };
    for (name, acl) in [
        ("Documents", "everyone deny delete"),
        ("Other", "everyone deny delete,writeattr"),
    ] {
        fs::create_dir(p.dst.join(name))?;
        fs::write(p.dst.join(name).join("file"), b"extra")?;
        rule(&["+a", acl], name)?;
    }
    let outcome = p.apply(Mode::Mirror, p.review(Mode::Mirror)?);
    let other = p.dst.join("Other").exists();
    if other {
        rule(&["-N"], "Other")?;
    }
    assert_eq!(skips(&outcome?).len(), 1);
    assert!(other, "only the macOS rule is lifted");
    assert!(!p.dst.join("Documents").exists());
    Ok(())
}

#[test]
fn a_missing_source_or_swapped_folder_never_reaches_other_files() -> io::Result<()> {
    let p = Pair::new()?;
    fs::write(p.src.join("keep"), b"keep")?;
    fs::write(p.dst.join("extra"), b"extra")?;
    let review = p.review(Mode::Mirror)?;
    fs::rename(&p.src, p.src.with_file_name("unplugged"))?;
    assert!(p.apply(Mode::Mirror, review).is_err());
    assert_eq!(fs::read(p.dst.join("extra"))?, b"extra");
    fs::rename(p.src.with_file_name("unplugged"), &p.src)?;

    let outside = p.src.with_file_name("outside");
    fs::create_dir(&outside)?;
    fs::create_dir(p.src.join("inner"))?;
    fs::create_dir(p.dst.join("inner"))?;
    fs::write(p.src.join("inner/file"), b"data")?;
    let review = p.review(Mode::Update)?;
    fs::remove_dir(p.dst.join("inner"))?;
    symlink(&outside, p.dst.join("inner"))?;
    let outcome = p.apply(Mode::Update, review)?;
    assert!(outcome
        .skipped
        .iter()
        .any(|s| s.path == Path::new("inner/file")));
    assert_eq!(fs::read_dir(&outside)?.count(), 0);
    Ok(())
}

#[test]
fn cancelling_leaves_whole_files_and_syncing_again_finishes() -> io::Result<()> {
    let p = Pair::new()?;
    for i in 0..3000 {
        fs::write(p.src.join(format!("{i:04}")), b"contents")?;
        fs::write(p.dst.join(format!("{i:04}")), b"old")?;
    }
    let cancel = Cancellation::default();
    let request = p.request(Mode::Update);
    let consent = SyncAuthorization {
        quiescent: true,
        ..Default::default()
    };
    let approved = request.compare(&cancel)?.approve_sync(&request, consent)?;
    let result = std::thread::scope(|scope| {
        let job = scope.spawn(|| approved.sync(&request));
        while cancel.progress().published < 100 && !job.is_finished() {
            std::thread::yield_now();
        }
        cancel.cancel();
        job.join().unwrap()
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    let mut old = 0;
    for i in 0..3000 {
        let data = fs::read(p.dst.join(format!("{i:04}")))?;
        assert!(data == b"old" || data == b"contents");
        old += usize::from(data == b"old");
    }
    assert!(old > 0 && old < 3000, "{old}");
    p.tidy(&p.dst)?;
    let review = p.review(Mode::Update)?;
    assert!(p.apply(Mode::Update, review)?.complete());
    p.clean(Mode::Update)
}

fn copy(p: &Pair, names: &[&str]) -> io::Result<CopyOutcome> {
    let names = names.iter().map(Into::into).collect();
    Request::new(&p.src, &p.dst, Scope::Selected(names)).copy(&Cancellation::default())
}

#[test]
fn copy_keeps_everything_and_leaves_existing_names_alone() -> io::Result<()> {
    let p = Pair::new()?;
    // Folders that can be cloned whole, beside ones that need a closer look.
    for dir in [
        "tree/plain/inner/empty",
        "tree/linked",
        "tree/special",
        "tree/wide",
        "taken",
    ] {
        fs::create_dir_all(p.src.join(dir))?;
    }
    fs::write(p.src.join("tree/plain/a"), b"alpha")?;
    fs::write(p.src.join("tree/plain/inner/big"), vec![3; 5_000_000])?;
    symlink("missing/target", p.src.join("tree/plain/inner/link"))?;
    fs::write(p.src.join("tree/linked/one"), b"shared")?;
    fs::hard_link(p.src.join("tree/linked/one"), p.src.join("tree/wide/two"))?;
    let status = std::process::Command::new("mkfifo")
        .arg(p.src.join("tree/special/pipe"))
        .status()?;
    assert!(status.success());
    fs::write(p.src.join("tree/special/beside"), b"beside")?;
    for i in 0..300 {
        fs::write(p.src.join(format!("tree/wide/{i:03}")), format!("{i}"))?;
    }
    fs::write(p.src.join("loose"), b"loose")?;
    fs::write(p.src.join("taken/new"), b"new")?;
    fs::create_dir(p.dst.join("taken"))?;
    fs::set_permissions(
        p.src.join("tree/plain/a"),
        fs::Permissions::from_mode(0o640),
    )?;
    #[cfg(target_os = "macos")]
    for path in ["tree/plain/inner", "tree/special/beside"] {
        let chmod = std::process::Command::new("chmod")
            .args(["+a", "everyone deny delete"])
            .arg(p.src.join(path))
            .status()?;
        assert!(chmod.success());
    }
    for dir in [
        "tree/plain/inner/empty",
        "tree/plain/inner",
        "tree/plain",
        "tree/linked",
        "tree",
    ] {
        age(&p.src.join(dir))?;
    }
    let outcome = copy(&p, &["tree", "loose", "taken", "nowhere"])?;
    assert_eq!(
        skips(&outcome),
        [
            ("nowhere".to_owned(), "no longer there"),
            ("taken".to_owned(), "already at the destination"),
            ("tree/special/pipe".to_owned(), "named pipe"),
        ]
    );
    assert!(outcome.complete());
    // Seven folders, 300 numbered files, and seven others.
    assert_eq!(outcome.published, 314);
    assert!(!p.dst.join("taken/new").exists());
    assert_eq!(
        fs::read(p.dst.join("tree/plain/inner/big"))?,
        vec![3; 5_000_000]
    );
    let ino = |name: &str| fs::metadata(p.dst.join(name)).map(|m| m.ino());
    assert_eq!(ino("tree/linked/one")?, ino("tree/wide/two")?);
    p.tidy(&p.dst)?;
    // A full comparison agrees on contents, dates, permissions, and links.
    fs::remove_dir_all(p.src.join("taken"))?;
    let mut request = p.request(Mode::Update);
    request.quick_mode = false;
    let review = request.compare(&Cancellation::default())?;
    for row in review.page(0, 1024)? {
        assert!(
            matches!(row.action, Action::Skip | Action::Keep | Action::Protect),
            "{row:?}"
        );
    }
    Ok(())
}

#[test]
fn copy_moves_past_unreadable_items_and_stops_when_cancelled() -> io::Result<()> {
    let p = Pair::new()?;
    fs::create_dir_all(p.src.join("tree/locked"))?;
    fs::write(p.src.join("tree/locked/inside"), b"hidden")?;
    fs::write(p.src.join("tree/secret"), b"secret")?;
    fs::write(p.src.join("tree/z"), b"copied")?;
    let mode =
        |name: &str, mode| fs::set_permissions(p.src.join(name), fs::Permissions::from_mode(mode));
    mode("tree/locked", 0o000)?;
    mode("tree/secret", 0o000)?;
    let outcome = copy(&p, &["tree"])?;
    let denied = "permission denied";
    assert_eq!(
        skips(&outcome),
        [
            ("tree/locked".to_owned(), denied),
            ("tree/secret".to_owned(), denied)
        ]
    );
    assert_eq!(fs::read(p.dst.join("tree/z"))?, b"copied");
    // A preview also lists the folder it could not read, and carries on.
    fs::create_dir_all(p.dst.join("tree/locked"))?;
    fs::write(p.dst.join("tree/locked/kept"), b"kept")?;
    let review = p.review(Mode::Mirror)?;
    assert_eq!(review.summary().deletions, 0);
    let outcome = p.apply(Mode::Mirror, review)?;
    assert!(skips(&outcome).contains(&("tree/locked".to_owned(), denied)));
    mode("tree/locked", 0o700)?;
    assert_eq!(fs::read(p.dst.join("tree/locked/kept"))?, b"kept");
    let cancel = Cancellation::default();
    cancel.cancel();
    let request = Request::new(&p.src, &p.dst, Scope::Selected(vec!["tree".into()]));
    assert_eq!(
        request.copy(&cancel).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    Ok(())
}

#[test]
fn empty_ranges_stay_empty() -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    let p = Pair::new()?;
    let file = fs::File::create(p.src.join("sparse"))?;
    file.set_len(64 << 20)?;
    file.write_all_at(b"middle", 32 << 20)?;
    file.sync_all()?;
    drop(file);
    assert!(copy(&p, &["sparse"])?.complete());
    assert_eq!(
        fs::read(p.src.join("sparse"))?,
        fs::read(p.dst.join("sparse"))?
    );
    assert!(fs::metadata(p.dst.join("sparse"))?.blocks() < 8 << 10);
    Ok(())
}
