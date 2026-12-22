//! Black-box checks for the read-only library. No CLI or installed peer.
use filetime::{set_file_mtime, FileTime};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::os::unix::fs::{symlink, FileExt, PermissionsExt};
use std::path::{Path, PathBuf};
use tempfile::{tempdir, TempDir};
use whisk::job::Cancellation;
use whisk::sync::{Action, Mode, Reason, Request, Review, Scope};

struct Pair {
    _temp: TempDir,
    src: PathBuf,
    dst: PathBuf,
}

impl Pair {
    fn new() -> Self {
        let temp = tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let src = root.join("from");
        let dst = root.join("to");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        Self {
            _temp: temp,
            src,
            dst,
        }
    }

    fn request(&self) -> Request {
        Request::new(&self.src, &self.dst, Scope::All)
    }

    fn files(&self, name: &str, a: &[u8], b: &[u8]) {
        for (folder, data) in [(&self.src, a), (&self.dst, b)] {
            let path = folder.join(name);
            fs::write(&path, data).unwrap();
            set_file_mtime(path, FileTime::from_unix_time(1_700_000_000, 123_456_789)).unwrap();
        }
    }
}

fn decisions(review: &Review) -> BTreeMap<PathBuf, (Action, Reason)> {
    review
        .rows()
        .map(|row| {
            let r = row.unwrap();
            (r.path, (r.action, r.reason))
        })
        .collect()
}

#[test]
fn fresh_reviews_match_independent_inventory_after_random_edits() -> std::io::Result<()> {
    use std::collections::BTreeSet;
    use std::os::unix::fs::MetadataExt;
    let pair = Pair::new();
    let mut req = pair.request();
    req.mode = Mode::Mirror;
    let mut seed = 0x3054_1963_u64;
    let mut pick = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let name = |n| format!("item-{n:02}");
    for i in 0..24 {
        pair.files(&name(i), b"same", b"same");
    }
    for round in 0..48 {
        // Make several changes between walks, without supplying any events.
        for _ in 0..5 {
            let dir = if pick(2) == 0 { &pair.src } else { &pair.dst };
            let path = dir.join(name(pick(32)));
            match pick(6) {
                0 if path.exists() => fs::remove_file(path)?,
                1 if path.exists() => fs::rename(path, dir.join(name(pick(32))))?,
                2 if path.exists() => {
                    let mode = if pick(2) == 0 { 0o600 } else { 0o640 };
                    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
                }
                3 if path.exists() => {
                    let time = FileTime::from_last_modification_time(&path.metadata()?);
                    fs::write(&path, [round; 4])?;
                    set_file_mtime(path, time)?;
                }
                4 => {
                    let replacement = dir.join("replacement");
                    fs::write(&replacement, b"same")?;
                    fs::rename(replacement, path)?;
                }
                _ => fs::write(path, vec![round; pick(8) as usize])?,
            }
        }
        let mut names = BTreeSet::new();
        for dir in [&pair.src, &pair.dst] {
            for entry in fs::read_dir(dir)? {
                names.insert(entry?.file_name());
            }
        }
        for quick in [true, false] {
            req.quick_mode = quick;
            let review = req.compare(&Cancellation::default())?;
            let actual = decisions(&review);
            assert_eq!(review.len(), names.len());
            assert_eq!(actual.len(), names.len());
            for name in &names {
                let a = pair.src.join(name);
                let b = pair.dst.join(name);
                let expected = if !a.try_exists()? {
                    Action::Delete
                } else if !b.try_exists()? {
                    Action::Add
                } else {
                    let (s, d) = (a.metadata()?, b.metadata()?);
                    let same_time = s.modified()? == d.modified()?;
                    let trust_time = quick && review.summary().quick_mode_available && same_time;
                    if s.len() != d.len() || (!trust_time && fs::read(a)? != fs::read(b)?) {
                        Action::Replace
                    } else if !same_time || s.mode() != d.mode() {
                        Action::Metadata
                    } else {
                        Action::Skip
                    }
                };
                assert_eq!(
                    actual[Path::new(name)].0,
                    expected,
                    "{round} {name:?} {quick}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn filter_before_opening_and_compare_touches_only_once() {
    let p = Pair::new();
    p.files("empty", b"", b"");
    p.files("size", b"a", b"long");
    p.files("touch", b"same", b"same");
    p.files("mode", b"ok", b"ok");
    fs::set_permissions(p.dst.join("mode"), fs::Permissions::from_mode(0o400)).unwrap();
    fs::set_permissions(p.src.join("mode"), fs::Permissions::from_mode(0o600)).unwrap();
    set_file_mtime(
        p.dst.join("touch"),
        FileTime::from_unix_time(1_700_000_000, 123_456_790),
    )
    .unwrap();
    fs::write(p.src.join("new"), b"hello").unwrap();
    fs::write(p.dst.join("extra"), b"keep").unwrap();
    let mut request = p.request();
    request.quick_mode = false;
    let review = request.compare(&Cancellation::default()).unwrap();
    let rows = decisions(&review);
    assert_eq!(rows[Path::new("empty")], (Action::Skip, Reason::Empty));
    assert_eq!(rows[Path::new("size")], (Action::Replace, Reason::Size));
    assert_eq!(
        rows[Path::new("touch")],
        (Action::Metadata, Reason::ContentEqual)
    );
    assert_eq!(
        rows[Path::new("mode")],
        (Action::Metadata, Reason::ContentEqual)
    );
    assert_eq!(rows[Path::new("new")], (Action::Add, Reason::SourceOnly));
    assert_eq!(
        rows[Path::new("extra")],
        (Action::Keep, Reason::DestinationOnly)
    );
    assert_eq!(review.summary().bytes_read_per_side, 6);
    assert_eq!(review.summary().bytes_to_copy, 6);
    assert!(!p.dst.join("new").exists());
    assert_eq!(fs::read(p.dst.join("size")).unwrap(), b"long");
    assert_eq!(fs::read(p.dst.join("extra")).unwrap(), b"keep");
}

#[test]
fn restored_timestamp_is_only_a_quick_match() {
    let p = Pair::new();
    p.files("edit", b"left", b"lost");
    let mut request = p.request();
    let quick = request.compare(&Cancellation::default()).unwrap();
    if quick.summary().quick_mode_available {
        assert_eq!(quick.summary().bytes_read_per_side, 0);
        assert_eq!(
            decisions(&quick)[Path::new("edit")],
            (Action::Skip, Reason::QuickMatch)
        );
    } else {
        assert_eq!(quick.summary().bytes_read_per_side, 4);
        assert_eq!(decisions(&quick)[Path::new("edit")].0, Action::Replace);
    }
    request.quick_mode = false;
    let full = request.compare(&Cancellation::default()).unwrap();
    assert_eq!(full.summary().bytes_read_per_side, 4);
    assert_eq!(
        decisions(&full)[Path::new("edit")],
        (Action::Replace, Reason::ContentMismatch)
    );
}

#[test]
fn mismatches_stop_at_the_first_differing_round() {
    let p = Pair::new();
    let size = 16 * 1024 * 1024;
    let probe = 16 * 1024;
    for (name, offset) in [("head", 0), ("tail", size - 1), ("middle", size / 2)] {
        for folder in [&p.src, &p.dst] {
            let f = File::create(folder.join(name)).unwrap();
            f.set_len(size).unwrap();
            if folder == &p.src {
                f.write_all_at(b"x", offset).unwrap();
            }
        }
    }
    let mut request = p.request();
    request.quick_mode = false;
    let review = request.compare(&Cancellation::default()).unwrap();
    let rows = decisions(&review);
    assert_eq!(rows[Path::new("head")].1, Reason::HeadMismatch);
    assert_eq!(rows[Path::new("tail")].1, Reason::TailMismatch);
    assert_eq!(rows[Path::new("middle")].1, Reason::ContentMismatch);
    assert_eq!(review.summary().bytes_read_per_side, size + 5 * probe);
    assert_eq!(review.summary().bytes_to_copy, 3 * size);
}

#[test]
fn large_local_pairs_preserve_order_and_metadata_decisions() -> std::io::Result<()> {
    let pair = Pair::new();
    let size = 1_048_577;
    let probe = 16_384;
    let mut req = pair.request();
    req.quick_mode = false;
    // A window of 64 equally sized pairs triggers concurrent probes on
    // APFS. Some survivors need only metadata, even after a full reread.
    let mut expected = Vec::new();
    for i in 0..64 {
        let name = format!("item-{i:02}");
        for root in [&pair.src, &pair.dst] {
            let path = root.join(&name);
            let file = File::create(&path)?;
            file.set_len(size)?;
            if root == &pair.src {
                match i % 4 {
                    0 => file.write_all_at(b"x", 0)?,
                    1 => file.write_all_at(b"x", size - 1)?,
                    _ => (),
                }
            }
            let mode = if root == &pair.src && i % 4 == 2 {
                0o640
            } else {
                0o600
            };
            file.set_permissions(fs::Permissions::from_mode(mode))?;
            drop(file);
            set_file_mtime(&path, FileTime::from_unix_time(1_700_000_000, 1))?;
        }
        let (action, reason, bytes) = match i % 4 {
            0 => (Action::Replace, Reason::HeadMismatch, probe),
            1 => (Action::Replace, Reason::ContentMismatch, probe + size),
            2 => (Action::Metadata, Reason::ContentEqual, probe + size),
            _ => (Action::Skip, Reason::ContentEqual, probe + size),
        };
        expected.push((PathBuf::from(name), action, reason, bytes));
    }
    let review = req.compare(&Cancellation::default())?;
    assert_eq!(review.len(), expected.len());
    assert_eq!(review.summary().bytes_read_per_side, 64 * probe + 48 * size);
    assert_eq!(review.summary().bytes_to_copy, 32 * size);
    for (row, want) in review.rows().zip(expected) {
        let row = row?;
        assert_eq!(
            (row.path, row.action, row.reason, row.bytes_read_per_side),
            want
        );
    }
    Ok(())
}

#[test]
fn exact_scope_never_expands_and_copy_never_overwrites() {
    let p = Pair::new();
    p.files("present", b"new", b"old");
    fs::write(p.dst.join("sibling"), b"unselected").unwrap();
    fs::create_dir(p.src.join("a\nb")).unwrap();
    fs::write(p.src.join("a\nb/x"), b"data").unwrap();
    let mut request = p.request();
    for invalid in [
        vec![],
        vec!["missing"],
        vec!["."],
        vec![".."],
        vec!["a\nb/x"],
        vec!["present", "present"],
    ] {
        request.scope = Scope::Selected(invalid.into_iter().map(OsString::from).collect());
        assert!(request.compare(&Cancellation::default()).is_err());
    }
    request.scope = Scope::Selected(vec!["present".into(), "a\nb".into()]);
    request.mode = Mode::Copy;
    let review = request.compare(&Cancellation::default()).unwrap();
    let rows = decisions(&review);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[Path::new("present")].0, Action::Conflict);
    assert_eq!(rows[Path::new("a\nb/x")].0, Action::Add);
    assert_eq!(review.summary().bytes_read_per_side, 0);
    assert!(review.blocked());
    request.mode = Mode::Mirror;
    let review = request.compare(&Cancellation::default()).unwrap();
    assert!(!decisions(&review).contains_key(Path::new("sibling")));
}

#[test]
fn mirror_protects_skipped_trees_and_their_ancestors() {
    use std::os::unix::net::UnixListener;
    let p = Pair::new();
    let _socket = UnixListener::bind(p.src.join("sock")).unwrap();
    let _excluded = UnixListener::bind(p.src.join("excluded")).unwrap();
    let _only = UnixListener::bind(p.dst.join("destination-only")).unwrap();
    let _occupied = UnixListener::bind(p.dst.join("occupied")).unwrap();
    fs::write(p.src.join("occupied"), b"regular file").unwrap();
    fs::create_dir_all(p.dst.join("sock/nested")).unwrap();
    fs::create_dir_all(p.dst.join("extra/sub")).unwrap();
    fs::write(p.dst.join("extra/sub/excluded"), b"protected").unwrap();
    fs::write(p.dst.join("extra/remove"), b"review").unwrap();
    symlink("missing//literal", p.src.join("link")).unwrap();
    symlink("missing/literal", p.dst.join("link")).unwrap();
    let mut request = p.request();
    request.excluded.push("excluded".into());
    let update = request.compare(&Cancellation::default()).unwrap();
    assert!(!decisions(&update).contains_key(Path::new("extra/remove")));
    request.mode = Mode::Mirror;
    let mirror = request.compare(&Cancellation::default()).unwrap();
    let rows = decisions(&mirror);
    assert_eq!(rows[Path::new("link")].0, Action::Replace);
    assert_eq!(rows[Path::new("sock")].0, Action::Protect);
    assert_eq!(rows[Path::new("destination-only")].0, Action::Protect);
    assert_eq!(rows[Path::new("occupied")].0, Action::Conflict);
    assert_eq!(mirror.summary().skipped, 1);
    let skipped = mirror
        .skipped()
        .collect::<std::io::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].path, Path::new("sock"));
    assert_eq!(skipped[0].kind, "Unix socket");
    assert!(!rows.contains_key(Path::new("sock/nested")));
    for path in ["extra", "extra/sub", "extra/sub/excluded"] {
        assert_eq!(rows[Path::new(path)].0, Action::Protect);
    }
    assert_eq!(rows[Path::new("extra/remove")].0, Action::Delete);
    assert_eq!(mirror.summary().deletions, 1);
    assert!(p.dst.join("extra/remove").exists());
}

#[test]
fn overlaps_links_and_cancelled_jobs_do_not_produce_reviews() {
    let p = Pair::new();
    fs::create_dir(p.src.join("child")).unwrap();
    symlink(&p.src, p.dst.join("alias")).unwrap();
    let cancel = Cancellation::default();
    for target in [&p.src, &p.src.join("child"), &p.dst.join("alias")] {
        assert!(Request::new(&p.src, target, Scope::All)
            .compare(&cancel)
            .is_err());
    }
    cancel.clone().cancel();
    assert_eq!(
        p.request().compare(&cancel).unwrap_err().kind(),
        std::io::ErrorKind::Interrupted
    );
    assert!(p.request().compare(&Cancellation::default()).is_ok());
}

#[test]
fn interrupted_transaction_cannot_become_a_mirror_deletion_or_a_root() {
    let p = Pair::new();
    fs::write(p.src.join("source"), b"data").unwrap();
    let journal = p.dst.join("extra/.whisk-transaction");
    fs::create_dir_all(&journal).unwrap();
    fs::write(journal.join("receipt"), b"inspect").unwrap();
    let mut request = p.request();
    request.mode = Mode::Mirror;
    assert!(request.compare(&Cancellation::default()).is_err());
    request.destination = journal.clone();
    assert!(request.compare(&Cancellation::default()).is_err());
    assert_eq!(fs::read(journal.join("receipt")).unwrap(), b"inspect");
}

#[test]
fn empty_source_and_unhandled_relationships_block_the_review() {
    let p = Pair::new();
    let mut request = p.request();
    request.mode = Mode::Mirror;
    fs::write(p.dst.join("item"), b"precious").unwrap();
    let empty = request.compare(&Cancellation::default()).unwrap();
    assert!(empty.summary().empty_source);
    assert_eq!(empty.summary().deletions, 1);
    assert!(empty.blocked());
    fs::create_dir(p.src.join("item")).unwrap();
    fs::write(p.src.join("group"), b"data").unwrap();
    fs::hard_link(p.src.join("group"), p.src.join("alias")).unwrap();
    let conflicts = request.compare(&Cancellation::default()).unwrap();
    assert_eq!(conflicts.summary().conflicts, 1);
    assert_eq!(conflicts.summary().deletions, 0);
    assert!(conflicts.blocked());
    assert_eq!(
        decisions(&conflicts)[Path::new("item")].1,
        Reason::TypeMismatch
    );
    assert_eq!(
        decisions(&conflicts)[Path::new("alias")],
        (Action::Add, Reason::HardLink)
    );
    assert_eq!(
        decisions(&conflicts)[Path::new("group")],
        (Action::Add, Reason::HardLink)
    );
    assert_eq!(fs::read(p.dst.join("item")).unwrap(), b"precious");
}

#[cfg(target_os = "macos")]
#[test]
fn spelling_collisions_include_unchosen_destination_siblings() {
    for (source, destination) in [("Name", "name"), ("café", "CAFE\u{301}")] {
        let p = Pair::new();
        fs::write(p.src.join(source), b"new").unwrap();
        fs::write(p.dst.join(destination), b"old").unwrap();
        let mut request = p.request();
        request.scope = Scope::Selected(vec![source.into()]);
        assert!(request.compare(&Cancellation::default()).is_err());
    }
}

#[test]
fn sibling_listings_preserve_nested_review_order_and_fail_on_errors() {
    let p = Pair::new();
    let mut expected = Vec::new();
    for i in 0..32 {
        let folder = format!("dir-{i:02}");
        for side in [&p.src, &p.dst] {
            fs::create_dir_all(side.join(&folder).join("child")).unwrap();
        }
        p.files(&format!("{folder}/child/entry"), b"", b"");
        expected.push(PathBuf::from(folder));
    }
    for i in 0..32 {
        let child = PathBuf::from(format!("dir-{i:02}/child"));
        expected.push(child.clone());
        expected.push(child.join("entry"));
    }
    let request = p.request();
    let review = request.compare(&Cancellation::default()).unwrap();
    let paths: Vec<_> = review.rows().map(|r| r.unwrap().path).collect();
    assert_eq!(paths, expected);
    for path in [p.src.join("dir-01"), p.dst.join("dir-01")] {
        let reserved = path.join(".whisk-transaction");
        fs::create_dir(&reserved).unwrap();
        assert!(request.compare(&Cancellation::default()).is_err());
        fs::remove_dir(reserved).unwrap();
    }
}

#[test]
#[ignore = "disposable wide-directory memory and ordering check"]
fn measure_wide_directory() {
    let p = Pair::new();
    for i in (0..131_073).rev() {
        File::create(p.src.join(format!("item-{i:06}"))).unwrap();
    }
    for i in [0, 32_767, 32_768, 65_535, 131_072] {
        fs::write(p.dst.join(format!("item-{i:06}")), b"x").unwrap();
    }
    File::create(p.dst.join("other")).unwrap();
    let mut req = p.request();
    req.mode = Mode::Mirror;
    let start = std::time::Instant::now();
    let review = req.compare(&Cancellation::default()).unwrap();
    let elapsed = start.elapsed();
    let mut usage = std::mem::MaybeUninit::uninit();
    // SAFETY: getrusage initializes the output on success.
    let usage = unsafe {
        assert_eq!(libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()), 0);
        usage.assume_init()
    };
    let bytes = usage.ru_maxrss as f64
        * if cfg!(target_os = "macos") {
            1.0
        } else {
            1024.0
        };
    println!("wide: {elapsed:?}, process peak {:.2} MB", bytes / 1e6);
    assert_eq!(review.len(), 131_074);
    assert_eq!(review.summary().deletions, 1);
    for (i, row) in review.rows().enumerate() {
        let row = row.unwrap();
        let expected = match i {
            0 | 32_767 | 32_768 | 65_535 | 131_072 => Action::Replace,
            131_073 => Action::Delete,
            _ => Action::Add,
        };
        assert_eq!(row.action, expected);
        if i < 131_073 {
            assert_eq!(row.path, PathBuf::from(format!("item-{i:06}")));
        }
    }
    req.scope = Scope::Selected(vec!["item-000000".into(), "item-131072".into()]);
    let selected = req.compare(&Cancellation::default()).unwrap();
    assert_eq!(selected.len(), 2);
    assert_eq!(selected.summary().deletions, 0);
    #[cfg(target_os = "macos")]
    {
        File::create(p.dst.join("ITEM-100000")).unwrap();
        assert!(req.compare(&Cancellation::default()).is_err());
    }
}

#[test]
fn ten_thousand_literal_selections_have_stable_pages() {
    let p = Pair::new();
    let names: Vec<OsString> = (0..10_000)
        .rev()
        .map(|i| format!("n{i:05}").into())
        .collect();
    for name in &names {
        File::create(p.src.join(name)).unwrap();
    }
    File::create(p.src.join("not selected")).unwrap();
    File::create(p.dst.join("extra")).unwrap();
    let mut request = p.request();
    request.scope = Scope::Selected(names);
    request.mode = Mode::Mirror;
    let review = request.compare(&Cancellation::default()).unwrap();
    assert_eq!(review.len(), 10_000);
    assert!(review.spilled());
    assert_eq!(review.page(0, usize::MAX).unwrap().len(), 1024);
    assert_eq!(review.summary().deletions, 0);
    assert_eq!(review.summary().bytes_read_per_side, 0);
    for start in (0..10_000).step_by(257) {
        let page = review.page(start, 257).unwrap();
        assert_eq!(page.len(), (10_000 - start).min(257));
        for (i, row) in page.iter().enumerate() {
            assert_eq!(row.action, Action::Add);
            assert_eq!(row.path, PathBuf::from(format!("n{:05}", start + i)));
        }
    }
    assert_eq!(review.page(9_999, usize::MAX).unwrap().len(), 1);
    assert!(review.page(usize::MAX, 1).unwrap().is_empty());
    assert!(review.page(0, 0).unwrap().is_empty());
    assert!(p.dst.join("extra").exists());
}

#[test]
#[ignore = "warm recursive discovery, joins, and review storage"]
fn measure_discovery() {
    for (dirs, files, prefix) in [
        (1, 16384, "item"),
        (256, 64, "item"),
        (2048, 8, "item"),
        (1, 16384, "Résumé"),
    ] {
        let p = Pair::new();
        for parent in 0..dirs {
            let dir = format!("dir-{parent:04}");
            for root in [&p.src, &p.dst] {
                fs::create_dir(root.join(&dir)).unwrap();
            }
            for child in 0..files {
                let rel = format!("{dir}/{prefix}-{:05}", (child * 437) % files);
                p.files(&rel, b"", b"");
            }
        }
        let request = p.request();
        let mut times = Vec::new();
        for run in 0..8 {
            let start = std::time::Instant::now();
            let review = request.compare(&Cancellation::default()).unwrap();
            let elapsed = start.elapsed();
            assert_eq!(review.len(), dirs * (files + 1));
            assert_eq!(review.summary().bytes_read_per_side, 0);
            assert_eq!(review.summary().conflicts, 0);
            assert_eq!(
                review
                    .rows()
                    .filter(|r| r.as_ref().unwrap().reason == Reason::Empty)
                    .count(),
                dirs * files
            );
            if run > 0 {
                times.push(elapsed);
            }
        }
        times.sort_unstable();
        println!(
            "{prefix} {dirs} x {files} median={:?} samples={times:?}",
            times[3]
        );
        if dirs == 2048 {
            fs::rename(&p.dst, p.dst.with_file_name("aside")).unwrap();
            fs::create_dir(&p.dst).unwrap();
            let mut times = Vec::new();
            for run in 0..8 {
                let start = std::time::Instant::now();
                let review = request.compare(&Cancellation::default()).unwrap();
                let elapsed = start.elapsed();
                assert_eq!(review.len(), dirs * (files + 1));
                assert!(review.rows().all(|r| r.unwrap().action == Action::Add));
                if run > 0 {
                    times.push(elapsed);
                }
            }
            times.sort_unstable();
            println!("source only median={:?} samples={times:?}", times[3]);
        }
    }
}

/// Optional local measurement. Time only a complete read-only comparison,
/// including discovery, decisions, review construction, and worker shutdown.
#[test]
#[ignore = "disposable warm-cache measurement; run with --release --ignored --nocapture"]
fn measure_equal_tree() {
    let p = Pair::new();
    const COUNT: usize = 10_000;
    let data = [42; 4096];
    for i in 0..COUNT {
        p.files(&format!("file-{i}"), &data, &data);
    }
    let mut request = p.request();
    let mut samples = [Vec::new(), Vec::new()];
    for run in 0..6 {
        for quick in [run % 2 == 0, run % 2 != 0] {
            request.quick_mode = quick;
            let token = Cancellation::default();
            let start = std::time::Instant::now();
            let review = request.compare(&token).unwrap();
            let elapsed = start.elapsed();
            assert_eq!(review.len(), COUNT);
            assert!(review.rows().all(|row| row.unwrap().action == Action::Skip));
            let shortcuts = if quick && review.summary().quick_mode_available {
                COUNT
            } else {
                0
            };
            assert_eq!(review.summary().quick_matches, shortcuts);
            assert_eq!(
                review.summary().bytes_read_per_side,
                ((COUNT - shortcuts) * data.len()) as u64
            );
            if run > 0 {
                samples[usize::from(quick)].push(elapsed);
            }
            println!("quick={quick} matches={shortcuts} elapsed={elapsed:?}");
        }
    }
    for (quick, times) in samples.iter_mut().enumerate() {
        times.sort_unstable();
        println!("quick={quick} median={:?}", times[times.len() / 2]);
    }
}
