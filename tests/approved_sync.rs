use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::PathBuf;
use whisk::job::Cancellation;
use whisk::sync::{inspect_copy, Mode, Request, Scope, SyncAuthorization};

struct Pair {
    _temp: tempfile::TempDir,
    request: Request,
    recovery: PathBuf,
}

impl Pair {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for dir in ["src", "dst", "journal"] {
            fs::create_dir(root.join(dir)).unwrap();
        }
        let recovery = root.join("journal");
        fs::set_permissions(&recovery, fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            _temp: temp,
            request: Request::new(root.join("src"), root.join("dst"), Scope::All),
            recovery,
        }
    }

    fn approve(&self, deletions: usize) -> whisk::sync::ApprovedCopy {
        self.request
            .compare(&Cancellation::default())
            .unwrap()
            .approve_sync(
                &self.request,
                SyncAuthorization {
                    quiescent: true,
                    deletions,
                    confirm_empty: false,
                },
            )
            .unwrap()
    }
}

#[test]
fn update_add_replace_and_metadata_without_copying_matched_data() {
    let mut p = Pair::new();
    p.request.quick_mode = false;
    p.request.verify_content = true;
    let (src, dst) = (&p.request.source, &p.request.destination);
    for root in [src, dst] {
        fs::create_dir(root.join("folder")).unwrap();
        fs::write(root.join("folder/same"), b"unchanged").unwrap();
    }
    fs::set_permissions(src.join("folder/same"), fs::Permissions::from_mode(0o640)).unwrap();
    let inode = fs::metadata(dst.join("folder/same")).unwrap().ino();
    fs::write(src.join("folder/new"), b"add").unwrap();
    fs::write(src.join("folder/current"), b"new contents").unwrap();
    fs::write(dst.join("folder/current"), b"old").unwrap();
    fs::write(dst.join("extra"), b"keep").unwrap();
    symlink("one", src.join("link")).unwrap();
    symlink("two", dst.join("link")).unwrap();
    let review = p.request.compare(&Cancellation::default()).unwrap();
    assert_eq!(review.summary().bytes_to_copy, 15);
    assert!(review
        .approve_sync(&p.request, SyncAuthorization::default())
        .is_err());
    let job = p.approve(0);
    let id = job.id().to_owned();
    let result = job.execute(&p.request, &p.recovery).unwrap();
    assert!(result.complete());
    assert_eq!(result.published_bytes, 15);
    assert_eq!(
        fs::read(dst.join("folder/current")).unwrap(),
        b"new contents"
    );
    assert_eq!(fs::read(dst.join("folder/new")).unwrap(), b"add");
    assert_eq!(fs::read(dst.join("extra")).unwrap(), b"keep");
    assert_eq!(
        fs::read_link(dst.join("link")).unwrap(),
        PathBuf::from("one")
    );
    assert_eq!(fs::metadata(dst.join("folder/same")).unwrap().ino(), inode);
    assert_eq!(
        fs::metadata(dst.join("folder/same")).unwrap().mode() & 0o777,
        0o640
    );
    assert_eq!(
        fs::metadata(dst.join("folder"))
            .unwrap()
            .modified()
            .unwrap(),
        fs::metadata(src.join("folder"))
            .unwrap()
            .modified()
            .unwrap()
    );
    assert_eq!(inspect_copy(dst, &p.recovery, &id).unwrap(), result);
}

#[test]
fn mirror_requires_exact_deletions_and_never_follows_links() {
    let mut p = Pair::new();
    p.request.mode = Mode::Mirror;
    p.request.excluded.push("preserve".into());
    let (src, dst) = (&p.request.source, &p.request.destination);
    fs::write(src.join("new"), b"new").unwrap();
    fs::create_dir_all(dst.join("old/sub")).unwrap();
    fs::write(dst.join("old/sub/data"), b"remove").unwrap();
    symlink(src, dst.join("old/link")).unwrap();
    fs::create_dir(dst.join("protected")).unwrap();
    fs::write(dst.join("protected/preserve"), b"keep").unwrap();
    fs::write(dst.join("protected/extra"), b"remove").unwrap();
    let review = p.request.compare(&Cancellation::default()).unwrap();
    assert_eq!(review.summary().deletions, 5);
    assert!(review
        .approve_sync(
            &p.request,
            SyncAuthorization {
                quiescent: true,
                deletions: 4,
                confirm_empty: false
            }
        )
        .is_err());
    let job = p.approve(5);
    let id = job.id().to_owned();
    let result = job.execute(&p.request, &p.recovery).unwrap();
    assert!(result.complete());
    assert_eq!(result.published, 6);
    assert!(!dst.join("old").try_exists().unwrap());
    assert_eq!(fs::read(dst.join("protected/preserve")).unwrap(), b"keep");
    assert!(!dst.join("protected/extra").try_exists().unwrap());
    assert_eq!(fs::read(src.join("new")).unwrap(), b"new");
    assert_eq!(inspect_copy(dst, &p.recovery, &id).unwrap(), result);
    fs::create_dir(dst.join("old")).unwrap();
    assert!(!inspect_copy(dst, &p.recovery, &id).unwrap().complete());
}

#[test]
fn empty_mirror_requires_explicit_confirmation_and_rejects_late_arrival() {
    let mut p = Pair::new();
    p.request.mode = Mode::Mirror;
    let (src, dst) = (&p.request.source, &p.request.destination);
    fs::write(dst.join("data"), b"keep").unwrap();
    let compare = || p.request.compare(&Cancellation::default()).unwrap();
    let mut consent = SyncAuthorization {
        quiescent: true,
        deletions: 1,
        confirm_empty: false,
    };
    assert!(compare().approve_sync(&p.request, consent).is_err());
    consent.confirm_empty = true;
    let job = compare().approve_sync(&p.request, consent).unwrap();
    fs::write(src.join("data"), b"arrived").unwrap();
    assert!(job.execute(&p.request, &p.recovery).is_err());
    assert_eq!(fs::read(dst.join("data")).unwrap(), b"keep");
    fs::remove_file(src.join("data")).unwrap();
    let job = compare().approve_sync(&p.request, consent).unwrap();
    assert!(job.execute(&p.request, &p.recovery).unwrap().complete());
    assert!(!dst.join("data").try_exists().unwrap());
}

#[test]
fn child_changes_restore_parent_even_when_the_reviewed_times_match() {
    let p = Pair::new();
    let src = p.request.source.join("tree");
    let dst = p.request.destination.join("tree");
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    fs::write(src.join("new"), b"data").unwrap();
    let when = filetime::FileTime::from_unix_time(1_700_000_000, 987654321);
    for dir in [&src, &dst] {
        filetime::set_file_mtime(dir, when).unwrap();
    }
    let review = p.request.compare(&Cancellation::default()).unwrap();
    assert_eq!(
        review.page(0, 1).unwrap()[0].action,
        whisk::sync::Action::Metadata
    );
    assert!(p
        .approve(0)
        .execute(&p.request, &p.recovery)
        .unwrap()
        .complete());
    assert_eq!(
        fs::metadata(dst).unwrap().modified().unwrap(),
        fs::metadata(src).unwrap().modified().unwrap()
    );
    assert!(p
        .request
        .compare(&Cancellation::default())
        .unwrap()
        .rows()
        .all(|row| row.unwrap().action == whisk::sync::Action::Skip));
}

#[test]
fn unselected_source_aliases_do_not_block_repeat_or_reviewed_changes() {
    for paired in [false, true] {
        let mut p = Pair::new();
        let (src, dst) = (&p.request.source, &p.request.destination);
        p.request.scope = Scope::Selected(vec!["tree".into()]);
        p.request.verify_content = true;
        fs::create_dir(src.join("tree")).unwrap();
        let file = src.join("tree/item");
        let copy = dst.join("tree/item");
        fs::write(&file, b"data").unwrap();
        fs::hard_link(&file, src.join("outside")).unwrap();
        if paired {
            fs::hard_link(&file, src.join("tree/other")).unwrap();
        }
        assert!(p
            .approve(0)
            .execute(&p.request, &p.recovery)
            .unwrap()
            .complete());
        for quick in [true, false] {
            p.request.quick_mode = quick;
            let review = p.request.compare(&Cancellation::default()).unwrap();
            assert!(review
                .rows()
                .all(|r| r.unwrap().action == whisk::sync::Action::Skip));
        }
        let ino = fs::metadata(&copy).unwrap().ino();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(p
            .approve(0)
            .execute(&p.request, &p.recovery)
            .unwrap()
            .complete());
        assert_eq!(fs::metadata(&copy).unwrap().ino(), ino);
        assert_eq!(fs::metadata(&copy).unwrap().mode() & 0o777, 0o640);
        fs::write(&file, b"edit").unwrap();
        assert!(p
            .approve(0)
            .execute(&p.request, &p.recovery)
            .unwrap()
            .complete());
        assert_eq!(fs::read(&copy).unwrap(), b"edit");
        assert_eq!(fs::metadata(&copy).unwrap().nlink(), 1 + u64::from(paired));
        assert!(!dst.join("outside").exists());
        fs::hard_link(&copy, dst.join("outside")).unwrap();
        fs::write(&file, b"change").unwrap();
        assert!(p
            .request
            .compare(&Cancellation::default())
            .unwrap()
            .blocked());
        assert_eq!(fs::read(dst.join("outside")).unwrap(), b"edit");
    }
}

#[test]
fn matching_link_groups_converge_but_external_destination_aliases_remain_protected() {
    let p = Pair::new();
    let (src, dst) = (&p.request.source, &p.request.destination);
    fs::write(src.join("a"), b"data").unwrap();
    fs::hard_link(src.join("a"), src.join("b")).unwrap();
    assert!(p
        .approve(0)
        .execute(&p.request, &p.recovery)
        .unwrap()
        .complete());
    let repeat = p.request.compare(&Cancellation::default()).unwrap();
    assert!(!repeat.blocked());
    assert!(repeat
        .rows()
        .all(|row| row.unwrap().action == whisk::sync::Action::Skip));
    let outside = dst.with_file_name("outside");
    fs::hard_link(dst.join("a"), &outside).unwrap();
    fs::write(src.join("a"), b"changed").unwrap();
    assert!(p
        .request
        .compare(&Cancellation::default())
        .unwrap()
        .blocked());
    assert_eq!(fs::read(outside).unwrap(), b"data");
}

#[test]
fn linked_metadata_requires_complete_review_and_preserves_the_inode() {
    let mut p = Pair::new();
    p.request.verify_content = true;
    let (src, dst) = (&p.request.source, &p.request.destination);
    for dir in [src, dst] {
        fs::write(dir.join("a"), b"shared").unwrap();
        fs::hard_link(dir.join("a"), dir.join("b")).unwrap();
    }
    fs::set_permissions(src.join("a"), fs::Permissions::from_mode(0o640)).unwrap();
    fs::set_permissions(dst.join("a"), fs::Permissions::from_mode(0o600)).unwrap();
    let ino = fs::metadata(dst.join("a")).unwrap().ino();
    p.request.scope = Scope::Selected(vec!["b".into()]);
    let partial = p.request.compare(&Cancellation::default()).unwrap();
    assert!(partial.blocked());
    assert_eq!(
        partial.rows().next().unwrap().unwrap().action,
        whisk::sync::Action::Conflict
    );
    p.request.scope = Scope::All;
    let review = p.request.compare(&Cancellation::default()).unwrap();
    assert!(review
        .rows()
        .all(|r| r.unwrap().action == whisk::sync::Action::Metadata));
    assert_eq!(review.summary().bytes_to_copy, 0);
    let stale = p.approve(0);
    fs::rename(dst.join("b"), dst.with_file_name("external")).unwrap();
    assert!(stale.execute(&p.request, &p.recovery).is_err());
    assert_eq!(fs::metadata(dst.join("a")).unwrap().mode() & 0o777, 0o600);
    fs::rename(dst.with_file_name("external"), dst.join("b")).unwrap();
    let job = p.approve(0);
    let id = job.id().to_owned();
    let outcome = job.execute(&p.request, &p.recovery).unwrap();
    assert!(outcome.complete());
    assert_eq!((outcome.published, outcome.published_bytes), (2, 0));
    assert_eq!(inspect_copy(dst, &p.recovery, &id).unwrap(), outcome);
    for name in ["a", "b"] {
        let m = fs::metadata(dst.join(name)).unwrap();
        assert_eq!((m.ino(), m.nlink(), m.mode() & 0o777), (ino, 2, 0o640));
    }
    assert!(p
        .request
        .compare(&Cancellation::default())
        .unwrap()
        .rows()
        .all(|r| r.unwrap().action == whisk::sync::Action::Skip));
}

#[test]
fn changed_link_group_requires_every_destination_alias() {
    let mut p = Pair::new();
    p.request.verify_content = true;
    let (src, dst) = (&p.request.source, &p.request.destination);
    for (root, value) in [(src, "new contents"), (dst, "old")] {
        fs::create_dir(root.join("sub")).unwrap();
        fs::write(root.join("a"), value).unwrap();
        fs::hard_link(root.join("a"), root.join("sub/b")).unwrap();
        fs::hard_link(root.join("a"), root.join("sub/c")).unwrap();
    }
    p.request.scope = Scope::Selected(vec!["a".into()]);
    let partial = p.request.compare(&Cancellation::default()).unwrap();
    assert!(partial.blocked());
    assert_eq!(partial.summary().bytes_to_copy, 0);
    assert_eq!(fs::read(dst.join("sub/b")).unwrap(), b"old");
    p.request.scope = Scope::All;
    let job = p.approve(0);
    let id = job.id().to_owned();
    let outcome = job.execute(&p.request, &p.recovery).unwrap();
    assert!(outcome.complete());
    assert_eq!(inspect_copy(dst, &p.recovery, &id).unwrap(), outcome);
    let live = fs::metadata(dst.join("a")).unwrap();
    assert_eq!(live.nlink(), 3);
    assert_ne!(live.ino(), fs::metadata(src.join("a")).unwrap().ino());
    for path in ["a", "sub/b", "sub/c"] {
        assert_eq!(fs::metadata(dst.join(path)).unwrap().ino(), live.ino());
        assert_eq!(fs::read(dst.join(path)).unwrap(), b"new contents");
    }
    assert!(p
        .request
        .compare(&Cancellation::default())
        .unwrap()
        .rows()
        .all(|r| r.unwrap().action == whisk::sync::Action::Skip));
}

#[test]
fn file_and_link_replacements_keep_literal_targets() {
    let p = Pair::new();
    let (src, dst) = (&p.request.source, &p.request.destination);
    fs::write(src.join("a"), b"new contents").unwrap();
    symlink("../missing//link", src.join("b")).unwrap();
    symlink(src.join("a"), dst.join("a")).unwrap();
    fs::write(dst.join("b"), b"old").unwrap();
    let job = p.approve(0);
    let id = job.id().to_owned();
    let state = job.execute(&p.request, &p.recovery).unwrap();
    assert!(state.complete());
    assert_eq!(inspect_copy(dst, &p.recovery, &id).unwrap(), state);
    assert_eq!(fs::read(dst.join("a")).unwrap(), b"new contents");
    assert_eq!(
        fs::read_link(dst.join("b")).unwrap().as_os_str(),
        "../missing//link"
    );
}

#[test]
fn stale_replacement_does_not_publish_additions_or_remove_other_data() {
    let mut p = Pair::new();
    p.request.mode = Mode::Mirror;
    let (src, dst) = (&p.request.source, &p.request.destination);
    fs::write(src.join("a"), b"add").unwrap();
    fs::write(src.join("b"), b"replace").unwrap();
    fs::write(dst.join("b"), b"old").unwrap();
    fs::write(dst.join("c"), b"remove").unwrap();
    let job = p.approve(1);
    fs::write(dst.join("b"), b"someone else").unwrap();
    assert!(job.execute(&p.request, &p.recovery).is_err());
    assert_eq!(fs::read(dst.join("b")).unwrap(), b"someone else");
    assert_eq!(fs::read(dst.join("c")).unwrap(), b"remove");
    assert!(!dst.join("a").exists());
}
