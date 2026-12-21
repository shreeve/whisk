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
    assert!(f.approve().execute(&f.request, &f.recovery).is_err());
    assert!(!f.request.destination.join("one").exists());
}
