use filetime::{set_file_mtime, FileTime};
use rustix::fs::{flock, FlockOperation};
use std::fs::{self, File};
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::PathBuf;
use tempfile::TempDir;
use whisk::job::Cancellation;
use whisk::sync::{inspect_copy, ApprovedCopy, Mode, Request, Scope};

struct Fixture {
    _root: TempDir,
    request: Request,
    recovery: PathBuf,
    cancel: Cancellation,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut request = Request::new(root.join("source"), root.join("dest"), Scope::All);
        request.mode = Mode::Copy;
        let recovery = root.join("private");
        for dir in [&request.source, &request.destination, &recovery] {
            fs::create_dir(dir).unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(request.source.join("one"), b"data").unwrap();
        fs::set_permissions(
            request.source.join("one"),
            fs::Permissions::from_mode(0o640),
        )
        .unwrap();
        set_file_mtime(
            request.source.join("one"),
            FileTime::from_unix_time(1_700_000_000, 123456789),
        )
        .unwrap();
        Self {
            _root: temp,
            request,
            recovery,
            cancel: Cancellation::default(),
        }
    }

    fn approve(&self) -> ApprovedCopy {
        self.request
            .compare(&self.cancel)
            .unwrap()
            .approve_copy(&self.request)
            .unwrap()
    }
}

#[test]
fn streaming_folder_stages_before_last_listing_then_stops_on_conflict() -> std::io::Result<()> {
    let mut f = Fixture::new();
    let tree = f.request.source.join("Code");
    fs::create_dir_all(tree.join("z"))?;
    for i in 0..768 {
        fs::write(tree.join(format!("a{i}")), b"copy")?;
    }
    fs::write(tree.join("z/blocked"), b"stop")?;
    fs::set_permissions(tree.join("z/blocked"), fs::Permissions::from_mode(0o4700))?;
    f.request.scope = Scope::Selected(vec!["Code".into()]);
    let reviewed = f.request.compare(&f.cancel)?;
    assert!(reviewed.blocked());
    fs::set_permissions(tree.join("z/blocked"), fs::Permissions::from_mode(0o700))?;
    f.request.stream_copy = true;
    let review = f.request.compare(&f.cancel)?;
    assert_eq!(review.len(), 1);
    assert!(review.summary().streaming);
    let job = review.approve_copy(&f.request)?;
    let private = f
        .recovery
        .join(format!(".whisk-preparing-{}/tree/Code/a0", job.id()));
    let mut early = false;
    let error = job
        .execute_with_totals(&f.request, &f.recovery, |_| {
            assert!(!f.request.destination.join("Code").exists());
            if !early && private.exists() {
                assert_eq!(fs::read(&private).unwrap(), b"copy");
                // The bounded queue cannot have reached z yet. Only a later
                // listing can discover this conflict after actual private data.
                fs::set_permissions(tree.join("z/blocked"), fs::Permissions::from_mode(0o4700))
                    .unwrap();
                early = true;
            }
        })
        .unwrap_err();
    assert!(error.to_string().contains("blocked"), "{error}");
    assert!(early);
    assert_eq!(fs::read_dir(&f.recovery)?.count(), 0);
    assert_eq!(fs::read_dir(&f.request.destination)?.count(), 0);
    Ok(())
}

#[test]
fn streaming_authority_requires_the_exact_new_writable_root() -> std::io::Result<()> {
    let mut f = Fixture::new();
    let tree = f.request.source.join("Code");
    fs::create_dir(&tree)?;
    fs::write(tree.join("payload"), b"data")?;
    f.request.stream_copy = true;
    assert!(f.request.compare(&f.cancel).is_err());
    f.request.scope = Scope::Selected(vec!["one".into(), "Code".into()]);
    assert!(f.request.compare(&f.cancel).is_err());
    f.request.scope = Scope::Selected(vec!["one".into()]);
    assert!(!f.request.compare(&f.cancel)?.summary().streaming);
    f.request.scope = Scope::Selected(vec!["Code".into()]);
    for mode in [Mode::Update, Mode::Mirror] {
        f.request.mode = mode;
        assert!(f.request.compare(&f.cancel).is_err());
    }
    f.request.mode = Mode::Copy;
    f.request.excluded.push("payload".into());
    assert!(f.request.compare(&f.cancel).is_err());
    f.request.excluded.clear();
    fs::set_permissions(&tree, fs::Permissions::from_mode(0o500))?;
    let full = f.request.compare(&f.cancel)?;
    assert!(!full.summary().streaming);
    assert_eq!(full.len(), 2);
    fs::set_permissions(&tree, fs::Permissions::from_mode(0o700))?;
    let job = f.approve();
    let mut changed = f.request.clone();
    changed.stream_copy = false;
    assert!(job.execute(&changed, &f.recovery).is_err());
    let job = f.approve();
    fs::rename(&tree, f.request.source.join("moved"))?;
    symlink("moved", &tree)?;
    assert!(job.execute(&f.request, &f.recovery).is_err());
    assert_eq!(fs::read_dir(&f.recovery)?.count(), 0);
    assert_eq!(fs::read_dir(&f.request.destination)?.count(), 0);
    Ok(())
}

#[test]
fn streaming_checks_a_live_folder_when_its_listing_begins() -> std::io::Result<()> {
    let mut f = Fixture::new();
    f.request.scope = Scope::Selected(vec!["Code".into()]);
    f.request.stream_copy = true;
    let tree = f.request.source.join("Code");
    fs::create_dir(&tree)?;
    fs::write(tree.join("temporary"), b"temporary")?;
    fs::write(tree.join("keep"), b"data")?;
    let job = f.approve();
    // Descendants have not been inventoried. The approved folder identity
    // stays the same, even though an editor removed a temporary file.
    fs::remove_file(tree.join("temporary"))?;
    let receipt = job.execute(&f.request, &f.recovery)?;
    assert!(receipt.complete() && receipt.skipped.is_empty());
    assert_eq!(receipt.published, 2);
    assert_eq!(fs::read(f.request.destination.join("Code/keep"))?, b"data");
    assert!(!f.request.destination.join("Code/temporary").try_exists()?);
    Ok(())
}

#[test]
fn streaming_edits_missing_items_and_discovery_cancellation() -> std::io::Result<()> {
    for cancel in [true, false] {
        let mut f = Fixture::new();
        f.request.scope = Scope::Selected(vec!["Code".into()]);
        f.request.stream_copy = true;
        f.request.verify_content = true;
        let tree = f.request.source.join("Code");
        fs::create_dir(&tree)?;
        for i in 0..520 {
            fs::write(tree.join(format!("f{i:03}")), b"data")?;
        }
        let job = f.approve();
        let id = job.id().to_owned();
        let slot = f
            .recovery
            .join(format!(".whisk-preparing-{id}/tree/Code/f000"));
        let mut triggered = false;
        let result = job.execute_with_totals(&f.request, &f.recovery, |_| {
            if !triggered && slot.exists() {
                assert_eq!(f.cancel.progress().phase, whisk::job::Phase::Streaming);
                triggered = true;
                if cancel {
                    f.cancel.cancel();
                } else {
                    fs::remove_file(tree.join("f000")).unwrap();
                    fs::write(tree.join("f300"), b"edit").unwrap();
                    fs::write(tree.join("f501"), b"longer").unwrap();
                    fs::write(tree.join("late"), b"outside").unwrap();
                }
            }
        });
        assert!(triggered);
        let target = f.request.destination.join("Code");
        if cancel {
            let e = result.unwrap_err();
            assert!(whisk::sync::is_unpublished(&e), "{e}");
            assert!(!target.exists());
            assert_eq!(fs::read_dir(&f.recovery)?.count(), 0);
        } else {
            let receipt = result?;
            assert!(receipt.complete());
            assert_eq!((receipt.published, receipt.published_bytes), (519, 518 * 4));
            assert_eq!(receipt.skipped.len(), 2);
            for path in ["late", "f000", "f501"] {
                assert!(!target.join(path).exists());
            }
            assert_eq!(fs::read(target.join("f300"))?, b"edit");
            assert_eq!(fs::read(target.join("f519"))?, b"data");
            assert_eq!(
                inspect_copy(&f.request.destination, &f.recovery, &id)?,
                receipt
            );
        }
    }
    Ok(())
}

#[test]
fn streaming_cancel_cleans_nested_files_with_deferred_links() -> std::io::Result<()> {
    let mut f = Fixture::new();
    f.request.scope = Scope::Selected(vec!["Code".into()]);
    f.request.stream_copy = true;
    let tree = f.request.source.join("Code");
    fs::create_dir(&tree)?;
    fs::write(tree.join("leader"), b"original")?;
    symlink("leader", tree.join("link"))?;
    for i in 0..20 {
        let folder = tree.join(format!("d{i:02}"));
        fs::create_dir(&folder)?;
        for j in 0..128 {
            fs::write(folder.join(format!("f{j:03}")), [i, j])?;
        }
    }
    fs::hard_link(tree.join("leader"), tree.join("d19/alias"))?;
    let job = f.approve();
    let slot = f
        .recovery
        .join(format!(".whisk-preparing-{}/tree/Code", job.id()));
    let mut stopped = false;
    let result = job.execute_with_totals(&f.request, &f.recovery, |_| {
        if !stopped && slot.join("d16/f127").try_exists().unwrap() {
            assert_eq!(fs::read(slot.join("d16/f127")).unwrap(), [16, 127]);
            assert_eq!(
                fs::read_link(slot.join("link")).unwrap(),
                PathBuf::from("leader")
            );
            assert!(!slot.join("leader").try_exists().unwrap());
            stopped = true;
            f.cancel.cancel();
        }
    });
    assert!(stopped);
    let error = result.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
    assert!(whisk::sync::is_unpublished(&error), "{error}");
    assert_eq!(fs::read_dir(&f.recovery)?.count(), 0);
    assert_eq!(fs::read_dir(&f.request.destination)?.count(), 0);
    assert_eq!(fs::metadata(tree.join("leader"))?.nlink(), 2);
    assert_eq!(fs::read(tree.join("d19/alias"))?, b"original");
    assert_eq!(fs::read_link(tree.join("link"))?, PathBuf::from("leader"));
    for i in 0..20 {
        for j in 0..128 {
            assert_eq!(fs::read(tree.join(format!("d{i:02}/f{j:03}")))?, [i, j]);
        }
    }
    Ok(())
}

#[test]
fn streaming_cancel_during_collection_cleans_installed_aliases_and_parallel_files(
) -> std::io::Result<()> {
    let mut f = Fixture::new();
    f.request.scope = Scope::Selected(vec!["Code".into()]);
    f.request.stream_copy = true;
    let tree = f.request.source.join("Code");
    fs::create_dir_all(tree.join("sub"))?;
    fs::write(tree.join("first"), b"linked")?;
    fs::hard_link(tree.join("first"), tree.join("sub/alias"))?;
    symlink("../first", tree.join("sub/link"))?;
    for i in 0..2048u32 {
        fs::write(tree.join(format!("f{i}")), i.to_le_bytes())?;
    }
    // A second deferred leader has only one name in scope. Withdrawing it
    // calls the totals observer inside collect, after the first group lands.
    let outside = f.request.source.join("outside");
    fs::write(&outside, b"outside")?;
    fs::hard_link(&outside, tree.join("z"))?;
    let job = f.approve();
    let slot = f
        .recovery
        .join(format!(".whisk-preparing-{}/tree/Code", job.id()));
    let mut removed = false;
    let mut stopped = false;
    let result = job.execute_with_totals(&f.request, &f.recovery, |totals| {
        if !removed && totals.entries == 2048 + 6 {
            fs::remove_file(tree.join("z")).unwrap();
            removed = true;
        } else if removed && totals.entries == 2048 + 5 {
            let first = fs::metadata(slot.join("first")).unwrap();
            assert_eq!(first.nlink(), 2);
            assert_eq!(
                first.ino(),
                fs::metadata(slot.join("sub/alias")).unwrap().ino()
            );
            assert_eq!(
                fs::read_link(slot.join("sub/link")).unwrap(),
                PathBuf::from("../first")
            );
            assert_eq!(fs::read_dir(&slot).unwrap().count(), 2050);
            stopped = true;
            f.cancel.cancel();
        }
    });
    assert!(removed && stopped, "{result:?}");
    let err = result.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
    assert!(whisk::sync::is_unpublished(&err), "{err}");
    assert_eq!(fs::read_dir(&f.recovery)?.count(), 0);
    assert_eq!(fs::read_dir(&f.request.destination)?.count(), 0);
    assert_eq!(fs::read(&outside)?, b"outside");
    assert_eq!(fs::metadata(tree.join("first"))?.nlink(), 2);
    assert_eq!(fs::read(tree.join("sub/alias"))?, b"linked");
    for i in 0..2048u32 {
        assert_eq!(fs::read(tree.join(format!("f{i}")))?, i.to_le_bytes());
    }
    Ok(())
}

#[test]
fn streaming_cancel_stops_removing_a_tree_moved_during_cleanup() -> std::io::Result<()> {
    for container in ["tree", "preparation", "recovery"] {
        let mut f = Fixture::new();
        f.request.scope = Scope::Selected(vec!["Code".into()]);
        f.request.stream_copy = true;
        let source = f.request.source.join("Code");
        fs::create_dir(&source)?;
        for i in 0..2304 {
            fs::write(source.join(format!("f{i:04}")), i.to_string())?;
        }
        let job = f.approve();
        let prep = f.recovery.join(format!(".whisk-preparing-{}", job.id()));
        let tree = prep.join("tree");
        let last = tree.join("Code/f2047");
        let moving = match container {
            "tree" => &tree,
            "preparation" => &prep,
            _ => &f.recovery,
        };
        let moved = f.recovery.with_file_name("moved");
        let mut watcher = None;
        let failure = job.execute_with_totals(&f.request, &f.recovery, |_| {
            if watcher.is_some() || !last.try_exists().unwrap() {
                return;
            }
            let (ready, start) = std::sync::mpsc::sync_channel(0);
            let marker = last.clone();
            let from = moving.clone();
            let to = moved.clone();
            watcher = Some(std::thread::spawn(move || {
                assert!(marker.is_file());
                ready.send(()).unwrap();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while marker.try_exists().unwrap() {
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::yield_now();
                }
                fs::rename(from, to).unwrap();
            }));
            start.recv().unwrap();
            f.cancel.cancel();
        });
        watcher.unwrap().join().unwrap();
        let err = failure.unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
        assert!(!whisk::sync::is_unpublished(&err));
        let remaining = moved.join(tree.strip_prefix(moving).unwrap()).join("Code");
        assert!(remaining.join("f0000").is_file(), "{container}: {err}");
        assert_eq!(fs::read(remaining.join("f0000"))?, b"0");
        assert_eq!(fs::read(source.join("f0000"))?, b"0");
        assert_eq!(fs::read_dir(&f.request.destination)?.count(), 0);
        let intent = prep.join("intent");
        assert!(intent
            .strip_prefix(moving)
            .map_or(intent.is_file(), |p| moved.join(p).is_file()));
    }
    Ok(())
}

#[test]
fn streaming_cancel_preserves_unrecognized_private_files() -> std::io::Result<()> {
    for (count, alias) in [(256, false), (256, true), (2048, false), (2048, true)] {
        let mut f = Fixture::new();
        f.request.scope = Scope::Selected(vec!["Code".into()]);
        f.request.stream_copy = true;
        let tree = f.request.source.join("Code");
        fs::create_dir(&tree)?;
        for i in 0..count + 256 {
            fs::write(tree.join(format!("f{i:04}")), b"original")?;
        }
        let job = f.approve();
        let preparation = f.recovery.join(format!(".whisk-preparing-{}", job.id()));
        let slot = preparation.join("tree/Code");
        let name = format!("f{:04}", count / 2);
        let private = slot.join(&name);
        let last = slot.join(format!("f{:04}", count - 1));
        let outside = f.request.source.join("outside");
        let mut stopped = false;
        let result = job.execute_with_totals(&f.request, &f.recovery, |_| {
            if !stopped && last.try_exists().unwrap() {
                assert_eq!(fs::read_dir(&slot).unwrap().count(), count);
                assert_eq!(fs::read(&private).unwrap(), b"original");
                if alias {
                    fs::hard_link(&private, &outside).unwrap();
                } else {
                    fs::rename(&private, &outside).unwrap();
                    fs::write(&private, b"unrecognized").unwrap();
                }
                stopped = true;
                f.cancel.cancel();
            }
        });
        assert!(stopped);
        let error = result.unwrap_err();
        assert!(!whisk::sync::is_unpublished(&error));
        assert_eq!(fs::read_dir(&f.request.destination)?.count(), 0);
        assert_eq!(fs::read(&outside)?, b"original");
        assert_eq!(fs::read(tree.join(name))?, b"original");
        let expected: &[u8] = if alias { b"original" } else { b"unrecognized" };
        assert_eq!(fs::read(&private)?, expected);
        assert!(preparation.join("intent").is_file());
    }
    Ok(())
}

#[test]
#[ignore = "release timing of checked cleanup on disposable storage"]
fn streaming_cancel_after_many_private_files() -> std::io::Result<()> {
    for count in [128, 256, 512, 1_024, 2_048, 8_192, 32_768] {
        let mut f = Fixture::new();
        f.request.scope = Scope::Selected(vec!["Code".into()]);
        f.request.stream_copy = true;
        f.request.verify_content = false;
        let tree = f.request.source.join("Code");
        fs::create_dir(&tree)?;
        for i in 0..count + 256 {
            fs::write(tree.join(format!("f{i:06}")), i.to_string())?;
        }
        for _ in 0..3 {
            f.cancel = Cancellation::default();
            let job = f.approve();
            let slot = f
                .recovery
                .join(format!(".whisk-preparing-{}/tree/Code", job.id()));
            let last = slot.join(format!("f{:06}", count - 1));
            let mut start = None;
            let result = job.execute_with_totals(&f.request, &f.recovery, |_| {
                if start.is_none() && last.try_exists().unwrap() {
                    assert_eq!(fs::read_dir(&slot).unwrap().count(), count);
                    assert_eq!(f.cancel.progress().phase, whisk::job::Phase::Streaming);
                    assert!(!f.request.destination.join("Code").try_exists().unwrap());
                    start = Some(std::time::Instant::now());
                    f.cancel.cancel();
                }
            });
            let elapsed = start.expect("cancellation point not reached").elapsed();
            let error = result.unwrap_err();
            assert!(whisk::sync::is_unpublished(&error), "{error}");
            assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
            assert_eq!(fs::read_dir(&f.recovery)?.count(), 0);
            assert_eq!(fs::read_dir(&f.request.destination)?.count(), 0);
            assert_eq!(fs::read_dir(&tree)?.count(), count + 256);
            for i in 0..count + 256 {
                assert_eq!(
                    fs::read(tree.join(format!("f{i:06}")))?,
                    i.to_string().as_bytes()
                );
            }
            println!(
                "staged={count} cleanup_ms={:.3}",
                elapsed.as_secs_f64() * 1e3
            );
        }
    }
    Ok(())
}

#[test]
fn streaming_withdraws_an_unlisted_subtree_and_keeps_its_sibling() -> std::io::Result<()> {
    let mut f = Fixture::new();
    f.request.scope = Scope::Selected(vec!["Code".into()]);
    f.request.stream_copy = true;
    let tree = f.request.source.join("Code");
    fs::create_dir_all(tree.join("a"))?;
    fs::create_dir_all(tree.join("z"))?;
    fs::write(tree.join("z/keep"), b"keep")?;
    // Block further discovery on the one-page queue until the receiver
    // sees the first page. Only the name of "a" has been offered.
    for i in 0..512 {
        fs::write(tree.join(format!("b{i}")), b"x")?;
    }
    let job = f.approve();
    let id = job.id().to_owned();
    let mut removed = false;
    let receipt = job.execute_with_totals(&f.request, &f.recovery, |totals| {
        if !removed && totals.entries > 1 {
            fs::remove_dir(tree.join("a")).unwrap();
            removed = true;
        }
    })?;
    assert!(removed && receipt.complete());
    assert_eq!((receipt.published, receipt.published_bytes), (515, 516));
    assert_eq!(receipt.skipped.len(), 1);
    assert_eq!(receipt.skipped[0].path, PathBuf::from("Code/a"));
    assert!(!f.request.destination.join("Code/a").try_exists()?);
    assert_eq!(
        fs::read(f.request.destination.join("Code/z/keep"))?,
        b"keep"
    );
    assert_eq!(
        inspect_copy(&f.request.destination, &f.recovery, &id)?,
        receipt
    );
    Ok(())
}

#[test]
fn changed_reservation_during_discovery_preserves_private_evidence() -> std::io::Result<()> {
    let mut f = Fixture::new();
    f.request.scope = Scope::Selected(vec!["Code".into()]);
    f.request.stream_copy = true;
    fs::create_dir(f.request.source.join("Code"))?;
    fs::write(f.request.source.join("Code/file"), b"private")?;
    let job = f.approve();
    let dir = f.recovery.join(format!(".whisk-preparing-{}", job.id()));
    let intent = dir.join("intent");
    let mut changed = false;
    let result = job.execute_with_totals(&f.request, &f.recovery, |totals| {
        if !changed && totals.entries > 1 {
            fs::write(&intent, b"changed").unwrap();
            changed = true;
        }
    });
    assert!(changed);
    assert!(!whisk::sync::is_unpublished(&result.unwrap_err()));
    assert!(!f.request.destination.join("Code").try_exists()?);
    assert_eq!(fs::read(intent)?, b"changed");
    assert_eq!(fs::read(dir.join("tree/Code/file"))?, b"private");
    Ok(())
}

#[test]
fn interrupted_discovery_has_inspectable_read_only_reservation() -> std::io::Result<()> {
    let mut f = Fixture::new();
    f.request.scope = Scope::Selected(vec!["Code".into()]);
    f.request.stream_copy = true;
    let tree = f.request.source.join("Code");
    fs::create_dir(&tree)?;
    for i in 0..270 {
        fs::write(tree.join(i.to_string()), b"file")?;
    }
    let job = f.approve();
    let id = job.id().to_owned();
    let folder = f.recovery.join(format!(".whisk-preparing-{id}"));
    let slot = folder.join("tree/Code/0");
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        job.execute_with_totals(&f.request, &f.recovery, |_| {
            if slot.exists() {
                panic!("interrupt during private staging");
            }
        })
    }));
    assert!(stopped.is_err());
    let dest = &f.request.destination;
    let report = whisk::sync::inspect_recovery(dest, &f.recovery, &id)?;
    assert!(!report.outcome.complete() && !report.outcome.pending && !report.disposable);
    assert_eq!(report.outcome.uncertain, 1);
    let staged = slot.parent().unwrap();
    let count = fs::read_dir(staged)?.count();
    assert!(count > 0);
    assert_eq!(report.retained_count, count + 1);
    assert_eq!(report.retained_bytes, count as u64 * 4);
    let nested = staged.join("nested");
    fs::create_dir(&nested)?;
    fs::hard_link(&slot, nested.join("alias"))?;
    std::os::unix::fs::symlink("/outside", nested.join("link"))?;
    fs::write(nested.join("data"), b"more")?;
    let report = whisk::sync::inspect_recovery(dest, &f.recovery, &id)?;
    assert_eq!(report.retained_count, count + 5);
    assert_eq!(report.retained_bytes, count as u64 * 4 + 8 + 4);
    assert_eq!(
        report.entries.page(0, 1)?[0].retained,
        Some(report.retained_bytes)
    );
    assert_eq!(
        report.entries.page(0, 1)?[0].path,
        std::path::Path::new("Code")
    );
    use whisk::sync::RecoveryAction;
    for action in [
        RecoveryAction::Acknowledge,
        RecoveryAction::ArchiveUncertain,
        RecoveryAction::DisposeComplete,
    ] {
        let inspected = whisk::sync::inspect_recovery(dest, &f.recovery, &id)?;
        assert!(whisk::sync::manage_recovery(dest, &f.recovery, &id, inspected, action).is_err());
    }
    assert!(!dest.join("Code").exists());
    assert_eq!(fs::read(&slot)?, b"file");
    fs::write(folder.join("intent"), b"broken")?;
    assert!(inspect_copy(dest, &f.recovery, &id).is_err());
    assert_eq!(fs::read(slot)?, b"file");
    Ok(())
}

#[test]
fn publish_only_reviewed_files_and_query_after_lost_acknowledgment() {
    let mut f = Fixture::new();
    fs::write(f.request.source.join("two\nnames"), b"second").unwrap();
    fs::write(f.request.source.join("unselected"), b"unselected").unwrap();
    fs::write(f.request.destination.join("sibling"), b"leave alone").unwrap();
    f.request.scope = Scope::Selected(vec!["one".into(), "two\nnames".into()]);
    let approved = f.approve();
    let id = approved.id().to_owned();
    assert!(!f.request.destination.join("one").exists());
    let outcome = approved.execute(&f.request, &f.recovery).unwrap();
    assert_eq!(outcome.published, 2);
    assert!(outcome.complete());
    assert_eq!(
        inspect_copy(&f.request.destination, &f.recovery, &id).unwrap(),
        outcome
    );
    assert!(inspect_copy(&f.request.destination, &f.recovery, "../bad").is_err());
    for name in ["one", "two\nnames"] {
        let from = f.request.source.join(name);
        let to = f.request.destination.join(name);
        assert_eq!(fs::read(&from).unwrap(), fs::read(&to).unwrap());
        let a = fs::metadata(from).unwrap();
        let b = fs::metadata(to).unwrap();
        assert_ne!(a.ino(), b.ino());
        assert_eq!(a.mode(), b.mode());
        assert_eq!(a.modified().unwrap(), b.modified().unwrap());
    }
    assert!(!f.request.destination.join("unselected").exists());
    assert_eq!(
        fs::read(f.request.destination.join("sibling")).unwrap(),
        b"leave alone"
    );
}

#[test]
fn mixed_parallel_stage_keeps_scope_order_and_missing_totals() {
    let mut f = Fixture::new();
    f.request.verify_content = true;
    let src = &f.request.source;
    let dst = &f.request.destination;
    for i in 0..257 {
        let folder = src.join(format!("dir-{i:04}"));
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("data"), i.to_string()).unwrap();
        symlink("data", folder.join("link")).unwrap();
    }
    let approved = f.approve();
    let id = approved.id().to_owned();
    for i in [0, 127, 128, 255, 256] {
        fs::remove_file(src.join(format!("dir-{i:04}/data"))).unwrap();
    }
    let result = approved.execute(&f.request, &f.recovery).unwrap();
    assert!(result.complete());
    assert_eq!(result.published, 767);
    assert_eq!(result.skipped.len(), 5);
    assert_eq!(inspect_copy(dst, &f.recovery, &id).unwrap(), result);
    for i in 0..257 {
        let folder = dst.join(format!("dir-{i:04}"));
        assert_eq!(
            fs::read_link(folder.join("link")).unwrap(),
            PathBuf::from("data")
        );
        if [0, 127, 128, 255, 256].contains(&i) {
            assert!(!folder.join("data").try_exists().unwrap());
        } else {
            assert_eq!(
                fs::read(folder.join("data")).unwrap(),
                i.to_string().as_bytes()
            );
        }
    }
}

#[test]
#[ignore = "disposable full local copy measurement"]
fn measure_recursive_copy() {
    let mut f = Fixture::new();
    fs::remove_file(f.request.source.join("one")).unwrap();
    for dir in 0..32 {
        let folder = f.request.source.join(format!("dir-{dir:02}"));
        fs::create_dir(&folder).unwrap();
        for i in 0..64 {
            fs::write(folder.join(format!("f-{i:02}")), [i as u8; 4096]).unwrap();
        }
        symlink("f-00", folder.join("link")).unwrap();
    }
    let mut samples = [Vec::new(), Vec::new()];
    for round in 0..6 {
        for offset in 0..2 {
            let verify = (round + offset) % 2;
            f.request.verify_content = verify != 0;
            let start = std::time::Instant::now();
            let approved = f.approve();
            let id = approved.id().to_owned();
            let result = approved.execute(&f.request, &f.recovery).unwrap();
            let elapsed = start.elapsed();
            assert!(result.complete());
            assert_eq!((result.published, result.published_bytes), (2112, 8388608));
            let dst = &f.request.destination;
            assert_eq!(inspect_copy(dst, &f.recovery, &id).unwrap(), result);
            for dir in 0..32 {
                let folder = dst.join(format!("dir-{dir:02}"));
                for i in 0..64 {
                    assert_eq!(
                        fs::read(folder.join(format!("f-{i:02}"))).unwrap(),
                        [i as u8; 4096]
                    );
                }
                assert_eq!(
                    fs::read_link(folder.join("link")).unwrap(),
                    PathBuf::from("f-00")
                );
            }
            if round > 0 {
                samples[verify].push(elapsed);
            }
            fs::remove_dir_all(dst).unwrap();
            fs::create_dir(dst).unwrap();
        }
    }
    for (verify, times) in samples.iter_mut().enumerate() {
        times.sort_unstable();
        println!("verify={verify} median={:?} samples={times:?}", times[2]);
    }
}

#[test]
fn spilled_review_drives_the_same_copy_across_page_boundaries() {
    let f = Fixture::new();
    for i in 0..1025 {
        fs::write(f.request.source.join(format!("row{i:04}")), i.to_string()).unwrap();
    }
    let review = f.request.compare(&f.cancel).unwrap();
    assert!(review.spilled());
    let approved = review.approve_copy(&f.request).unwrap();
    let outcome = approved.execute(&f.request, &f.recovery).unwrap();
    assert!(outcome.complete());
    assert_eq!(outcome.published, 1026);
    for i in 0..1025 {
        let name = format!("row{i:04}");
        assert_eq!(
            fs::read(f.request.destination.join(name)).unwrap(),
            i.to_string().as_bytes()
        );
    }
}

#[test]
fn approval_and_execution_bind_request_and_original_job() {
    let mut f = Fixture::new();
    let review = f.request.compare(&f.cancel).unwrap();
    f.request.quick_mode = false;
    assert!(review.approve_copy(&f.request).is_err());
    let approved = f.approve();
    f.request.pane_revisions[0] += 1;
    assert!(approved.execute(&f.request, &f.recovery).is_err());
    let approved = f.approve();
    f.cancel.cancel();
    assert!(approved.execute(&f.request, &f.recovery).is_err());
    assert!(!f.request.destination.join("one").exists());
    assert_eq!(fs::read_dir(f.recovery).unwrap().count(), 0);
}

#[test]
fn conflicting_scopes_and_unsupported_kinds_stop_before_writing() {
    let mut f = Fixture::new();
    for mode in [Mode::Update, Mode::Mirror] {
        f.request.mode = mode;
        assert!(f
            .request
            .compare(&f.cancel)
            .unwrap()
            .approve_copy(&f.request)
            .is_err());
    }
    f.request.mode = Mode::Copy;
    fs::create_dir(f.request.source.join("nested")).unwrap();
    fs::set_permissions(
        f.request.source.join("one"),
        fs::Permissions::from_mode(0o4640),
    )
    .unwrap();
    assert!(f
        .request
        .compare(&f.cancel)
        .unwrap()
        .approve_copy(&f.request)
        .is_err());
    assert_eq!(fs::read_dir(f.request.destination).unwrap().count(), 0);
}

#[test]
fn copy_groups_selected_aliases_without_linking_back_to_the_source() {
    let mut f = Fixture::new();
    let (src, dst) = (&f.request.source, &f.request.destination);
    fs::create_dir(src.join("nested")).unwrap();
    for path in ["nested/alias", "external"] {
        fs::hard_link(src.join("one"), src.join(path)).unwrap();
    }
    for i in 0..135 {
        fs::write(src.join(format!("other-{i}")), b"data").unwrap();
    }
    f.request.excluded.push("external".into());
    f.request.verify_content = true;
    let approved = f.approve();
    let id = approved.id().to_owned();
    let report = approved.execute(&f.request, &f.recovery).unwrap();
    assert!(report.complete());
    assert_eq!(report.published, 138);
    assert_eq!(inspect_copy(dst, &f.recovery, &id).unwrap(), report);
    let a = fs::metadata(dst.join("one")).unwrap();
    let b = fs::metadata(dst.join("nested/alias")).unwrap();
    assert_eq!((a.ino(), a.nlink()), (b.ino(), 2));
    assert_ne!(a.ino(), fs::metadata(src.join("one")).unwrap().ino());
    assert!(!dst.join("external").exists());
    fs::write(dst.join("nested/alias"), b"edit").unwrap();
    assert_eq!(fs::read(dst.join("one")).unwrap(), b"edit");
    assert_eq!(fs::read(src.join("external")).unwrap(), b"data");
    assert!(!inspect_copy(dst, &f.recovery, &id).unwrap().complete());
}

#[test]
fn recursive_copy_preserves_metadata_links_and_exact_scope() {
    let mut f = Fixture::new();
    f.request.verify_content = true;
    let src = &f.request.source;
    let dst = &f.request.destination;
    for dir in ["a/child/empty", "a-1", "z"] {
        fs::create_dir_all(src.join(dir)).unwrap();
    }
    for path in ["a/z", "a/child/data", "a-1/item", "z/data", "a/ignore"] {
        fs::write(src.join(path), b"bytes").unwrap();
    }
    symlink("../../a-1//item", src.join("a/child/link")).unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(src.join("a/child/socket")).unwrap();
    fs::set_permissions(src.join("a/child"), fs::Permissions::from_mode(0o750)).unwrap();
    set_file_mtime(
        src.join("a"),
        FileTime::from_unix_time(1700000000, 123456789),
    )
    .unwrap();
    f.request.scope = Scope::Selected(vec!["a".into(), "a-1".into(), "z".into()]);
    f.request.excluded.push("ignore".into());
    let approved = f.approve();
    let id = approved.id().to_owned();
    let outcome = approved.execute(&f.request, &f.recovery).unwrap();
    assert!(outcome.complete());
    assert_eq!((outcome.published, outcome.published_bytes), (10, 20));
    assert_eq!(outcome.skipped.len(), 1);
    assert_eq!(outcome.skipped[0].path, PathBuf::from("a/child/socket"));
    for path in ["a", "a/child", "a/child/empty", "a-1", "z"] {
        let a = fs::metadata(src.join(path)).unwrap();
        let b = fs::metadata(dst.join(path)).unwrap();
        assert_eq!(a.mode(), b.mode());
        assert_eq!(a.modified().unwrap(), b.modified().unwrap());
    }
    for path in ["a/z", "a/child/data", "a-1/item", "z/data"] {
        assert_eq!(fs::read(dst.join(path)).unwrap(), b"bytes");
    }
    assert_eq!(
        fs::read_link(dst.join("a/child/link")).unwrap().as_os_str(),
        "../../a-1//item"
    );
    for path in ["one", "a/ignore", "a/child/socket"] {
        assert!(!dst.join(path).try_exists().unwrap());
    }
    assert_eq!(inspect_copy(dst, &f.recovery, &id).unwrap(), outcome);
    fs::write(dst.join("a/child/data"), b"other").unwrap();
    assert!(!inspect_copy(dst, &f.recovery, &id).unwrap().complete());
}

#[test]
fn vanished_subtree_and_late_children_adjust_only_reviewed_work() {
    let f = Fixture::new();
    let src = &f.request.source;
    let dst = &f.request.destination;
    fs::create_dir_all(src.join("folder/sub")).unwrap();
    fs::write(src.join("folder/sub/file"), b"gone").unwrap();
    fs::write(src.join("folder/delete"), b"removed").unwrap();
    fs::write(src.join("folder/keep"), b"yes").unwrap();
    let approved = f.approve();
    let id = approved.id().to_owned();
    fs::remove_dir_all(src.join("folder/sub")).unwrap();
    fs::remove_file(src.join("folder/delete")).unwrap();
    fs::write(src.join("folder/new"), b"later").unwrap();
    let mut totals = vec![];
    let outcome = approved
        .execute_with_totals(&f.request, &f.recovery, |t| {
            totals.push((t.entries, t.bytes));
        })
        .unwrap();
    assert!(outcome.complete());
    assert_eq!(totals[0], (6, 18));
    assert_eq!(totals.last(), Some(&(3, 7)));
    assert_eq!(outcome.skipped.len(), 3);
    assert_eq!(fs::read(dst.join("folder/keep")).unwrap(), b"yes");
    assert_eq!(fs::read_dir(dst.join("folder")).unwrap().count(), 1);
    assert_eq!(inspect_copy(dst, &f.recovery, &id).unwrap(), outcome);
}

#[test]
fn replaced_source_ancestor_cannot_redirect_reviewed_children() {
    let f = Fixture::new();
    let src = &f.request.source;
    fs::create_dir(src.join("dir")).unwrap();
    fs::write(src.join("dir/file"), b"reviewed").unwrap();
    let approved = f.approve();
    fs::rename(src.join("dir"), src.join("aside")).unwrap();
    symlink("aside", src.join("dir")).unwrap();
    assert!(approved.execute(&f.request, &f.recovery).is_err());
    assert_eq!(fs::read_dir(&f.request.destination).unwrap().count(), 0);
}

#[test]
fn literal_links_and_special_file_receipts_survive_reopening() {
    use std::os::unix::net::UnixListener;
    let f = Fixture::new();
    let src = &f.request.source;
    let dst = &f.request.destination;
    let _socket = UnixListener::bind(src.join("socket")).unwrap();
    assert!(std::process::Command::new("mkfifo")
        .arg(src.join("pipe"))
        .status()
        .unwrap()
        .success());
    fs::create_dir(dst.join("pipe")).unwrap();
    fs::write(dst.join("pipe/valuable"), b"untouched").unwrap();
    let links = [
        ("broken", "missing//./target/"),
        ("absolute", "/absent/./target"),
        ("loop", "loop"),
        ("pipe-link", "pipe"),
    ];
    for (name, target) in links {
        symlink(target, src.join(name)).unwrap();
    }
    let review = f.request.compare(&f.cancel).unwrap();
    assert_eq!(review.summary().skipped, 2);
    let skips = review
        .skipped()
        .collect::<std::io::Result<Vec<_>>>()
        .unwrap();
    let approved = review.approve_copy(&f.request).unwrap();
    let id = approved.id().to_owned();
    let result = approved.execute(&f.request, &f.recovery).unwrap();
    assert_eq!(result.published, 5);
    assert_eq!(result.skipped.len(), 2);
    assert_eq!(result.skipped, skips);
    for (skip, (name, kind)) in result
        .skipped
        .iter()
        .zip([("pipe", "named pipe"), ("socket", "Unix socket")])
    {
        assert_eq!(skip.path, PathBuf::from(name));
        assert_eq!(skip.kind, kind);
    }
    for (name, target) in links {
        let copy = dst.join(name);
        let meta = fs::symlink_metadata(&copy).unwrap();
        assert!(meta.is_symlink());
        assert_eq!(fs::read_link(&copy).unwrap().as_os_str(), target);
        assert_eq!(
            meta.modified().unwrap(),
            fs::symlink_metadata(src.join(name))
                .unwrap()
                .modified()
                .unwrap()
        );
    }
    assert!(!dst.join("socket").exists());
    assert_eq!(fs::read(dst.join("pipe/valuable")).unwrap(), b"untouched");
    assert_eq!(inspect_copy(dst, &f.recovery, &id).unwrap(), result);
}

#[test]
fn all_skipped_reports_zero_published_without_creating_targets() {
    let mut f = Fixture::new();
    let _socket = std::os::unix::net::UnixListener::bind(f.request.source.join("skip")).unwrap();
    f.request.scope = Scope::Selected(vec!["skip".into()]);
    let report = f.approve().execute(&f.request, &f.recovery).unwrap();
    assert_eq!(report.published, 0);
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.skipped[0].kind, "Unix socket");
    assert_eq!(fs::read_dir(f.request.destination).unwrap().count(), 0);
}

#[test]
fn missing_after_review_skips_only_the_missing_names() {
    let f = Fixture::new();
    fs::write(f.request.source.join("two"), b"keep").unwrap();
    symlink("two", f.request.source.join("link")).unwrap();
    let approved = f.approve();
    let id = approved.id().to_owned();
    fs::remove_file(f.request.source.join("one")).unwrap();
    fs::remove_file(f.request.source.join("link")).unwrap();
    fs::write(f.request.source.join("unreviewed"), b"new").unwrap();
    fs::write(f.request.destination.join("other"), b"unrelated").unwrap();
    let mut totals = Vec::new();
    let report = approved
        .execute_with_totals(&f.request, &f.recovery, |t| {
            totals.push((t.entries, t.bytes));
        })
        .unwrap();
    assert_eq!(totals, [(3, 8), (2, 8), (1, 4)]);
    assert_eq!((report.bytes_to_copy, report.published_bytes), (4, 4));
    assert!(report.complete());
    assert_eq!((report.planned, report.published), (1, 1));
    assert_eq!(report.skipped.len(), 2);
    for name in ["one", "link"] {
        assert!(report
            .skipped
            .iter()
            .any(|s| s.path == std::path::Path::new(name) && s.kind == "missing source"));
        assert!(fs::symlink_metadata(f.request.destination.join(name)).is_err());
    }
    assert!(!f.request.destination.join("unreviewed").exists());
    assert_eq!(
        fs::read(f.request.destination.join("two")).unwrap(),
        b"keep"
    );
    assert_eq!(
        fs::read(f.request.destination.join("other")).unwrap(),
        b"unrelated"
    );
    assert_eq!(
        inspect_copy(&f.request.destination, &f.recovery, &id).unwrap(),
        report
    );
}

#[test]
fn damaged_skip_evidence_cannot_erase_a_publication() {
    let f = Fixture::new();
    let approved = f.approve();
    let id = approved.id().to_owned();
    assert!(approved
        .execute(&f.request, &f.recovery)
        .unwrap()
        .complete());
    let installed = f.recovery.join(format!(".whisk-complete-{id}/installed"));
    fs::write(installed, b"[0,null]\n").unwrap();
    assert!(inspect_copy(&f.request.destination, &f.recovery, &id).is_err());
    assert_eq!(
        fs::read(f.request.destination.join("one")).unwrap(),
        b"data"
    );
}

#[test]
fn missing_only_selection_completes_without_publishing() {
    let mut f = Fixture::new();
    f.request.scope = Scope::Selected(vec!["one".into()]);
    let approved = f.approve();
    let id = approved.id().to_owned();
    fs::remove_file(f.request.source.join("one")).unwrap();
    let report = approved.execute(&f.request, &f.recovery).unwrap();
    assert!(report.complete());
    assert_eq!(
        (report.planned, report.published, report.published_bytes),
        (0, 0, 0)
    );
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(fs::read_dir(&f.request.destination).unwrap().count(), 0);
    assert_eq!(
        inspect_copy(&f.request.destination, &f.recovery, &id).unwrap(),
        report
    );
}

#[test]
fn root_recheck_rejects_an_intermediate_link_even_to_the_reviewed_inode() {
    let mut f = Fixture::new();
    let base = f.request.destination.with_file_name("parent");
    fs::create_dir(&base).unwrap();
    let dst = base.join("dest");
    fs::rename(&f.request.destination, &dst).unwrap();
    f.request.destination = dst.clone();
    let approved = f.approve();
    let moved = base.with_file_name("moved");
    fs::rename(&base, &moved).unwrap();
    symlink(&moved, &base).unwrap();
    assert!(approved.execute(&f.request, &f.recovery).is_err());
    assert_eq!(fs::read_dir(dst).unwrap().count(), 0);
}

#[test]
fn replaced_source_root_is_not_a_missing_file() {
    let f = Fixture::new();
    let approved = f.approve();
    fs::rename(
        &f.request.source,
        f.request.source.with_file_name("original"),
    )
    .unwrap();
    fs::create_dir(&f.request.source).unwrap();
    assert!(approved.execute(&f.request, &f.recovery).is_err());
    assert_eq!(fs::read_dir(&f.request.destination).unwrap().count(), 0);
}

#[test]
fn data_directories_remain_unlocked_during_copy_and_inspection() {
    let f = Fixture::new();
    let source = File::open(&f.request.source).unwrap();
    let dest = File::open(&f.request.destination).unwrap();
    flock(&source, FlockOperation::NonBlockingLockExclusive).unwrap();
    flock(&dest, FlockOperation::NonBlockingLockExclusive).unwrap();
    let approved = f.approve();
    let id = approved.id().to_owned();
    let report = approved.execute(&f.request, &f.recovery).unwrap();
    assert!(report.complete());
    assert_eq!(
        inspect_copy(&f.request.destination, &f.recovery, &id).unwrap(),
        report
    );
}

#[test]
fn stage_retries_same_length_edits_once_and_skips_growth() {
    let mut f = Fixture::new();
    f.request.verify_content = true;
    let src = &f.request.source;
    fs::write(src.join("second"), b"stable").unwrap();
    fs::write(src.join("z"), b"gone").unwrap();
    let approved = f.approve();
    let id = approved.id().to_owned();
    fs::remove_file(src.join("z")).unwrap();
    let mut totals = Vec::new();
    let outcome = approved
        .execute_with_totals(&f.request, &f.recovery, |t| {
            totals.push((t.entries, t.bytes));
            if t.entries == 2 {
                // Both earlier entries passed the initial version check.
                fs::write(src.join("one"), b"edit").unwrap();
                fs::write(src.join("second"), b"still growing").unwrap();
            }
        })
        .unwrap();
    assert_eq!(totals, [(3, 14), (2, 10), (1, 4)]);
    assert!(outcome.complete());
    assert_eq!(outcome.published, 1);
    assert_eq!(outcome.skipped.len(), 2);
    assert_eq!(outcome.skipped[0].kind, "changed source");
    assert_eq!(outcome.skipped[1].kind, "missing source");
    assert_eq!(
        fs::read(f.request.destination.join("one")).unwrap(),
        b"edit"
    );
    assert!(!f.request.destination.join("second").exists());
    assert_eq!(
        inspect_copy(&f.request.destination, &f.recovery, &id).unwrap(),
        outcome
    );
}

#[test]
fn same_length_edit_with_restored_mtime_invalidates_approval() {
    let f = Fixture::new();
    let approved = f.approve();
    let file = f.request.source.join("one");
    let stamp = FileTime::from_last_modification_time(&fs::metadata(&file).unwrap());
    fs::write(&file, b"late").unwrap();
    set_file_mtime(&file, stamp).unwrap();
    assert!(approved.execute(&f.request, &f.recovery).is_err());
    assert!(!f.request.destination.join("one").exists());
}

#[test]
fn refuse_occupied_targets_changed_roots_and_concurrent_writers() {
    let f = Fixture::new();
    {
        let locked = File::open(&f.recovery).unwrap();
        flock(&locked, FlockOperation::NonBlockingLockExclusive).unwrap();
        assert!(f.approve().execute(&f.request, &f.recovery).is_err());
    }
    let approved = f.approve();
    let occupied = f.request.destination.join("one");
    fs::write(&occupied, b"late occupant").unwrap();
    assert!(approved.execute(&f.request, &f.recovery).is_err());
    assert_eq!(fs::read(&occupied).unwrap(), b"late occupant");
    fs::remove_file(&occupied).unwrap();
    let approved = f.approve();
    fs::rename(
        &f.request.destination,
        f.request.destination.with_file_name("original"),
    )
    .unwrap();
    fs::create_dir(&f.request.destination).unwrap();
    assert!(approved.execute(&f.request, &f.recovery).is_err());
    assert!(!occupied.exists());
}

#[test]
fn require_private_disjoint_storage_and_no_outstanding_journal() {
    let f = Fixture::new();
    assert!(f.approve().execute(&f.request, &f.request.source).is_err());
    assert!(f
        .approve()
        .execute(&f.request, &f.request.destination)
        .is_err());
    fs::set_permissions(&f.recovery, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(f.approve().execute(&f.request, &f.recovery).is_err());
    fs::set_permissions(&f.recovery, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(f.recovery.join(".stage-unresolved"), b"inspect").unwrap();
    let error = f.approve().execute(&f.request, &f.recovery).unwrap_err();
    assert!(error.to_string().contains(".stage-"), "{error}");
    assert_eq!(
        fs::read(f.recovery.join(".stage-unresolved")).unwrap(),
        b"inspect"
    );
    assert!(!f.request.destination.join("one").exists());
}
