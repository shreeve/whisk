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

fn protected_root(excluded: bool) -> Pair {
    let mut p = Pair::new();
    p.request.mode = Mode::Mirror;
    let name = p.request.source.join("protected");
    if excluded {
        p.request.excluded.push("protected".into());
        fs::write(name, b"excluded").unwrap();
    } else {
        assert!(std::process::Command::new("mkfifo")
            .arg(name)
            .status()
            .unwrap()
            .success());
    }
    fs::write(p.request.destination.join("extra"), b"keep").unwrap();
    p
}

#[test]
fn review_boundary_mirror_protected_roots_require_empty_consent() {
    for excluded in [false, true] {
        let p = protected_root(excluded);
        let review = p.request.compare(&Cancellation::default()).unwrap();
        assert_eq!(review.summary().deletions, 1);
        assert!(review.summary().empty_source);
        let mut consent = SyncAuthorization {
            quiescent: true,
            deletions: 1,
            confirm_empty: false,
        };
        assert!(review.approve_sync(&p.request, consent).is_err());
        consent.confirm_empty = true;
        let job = p
            .request
            .compare(&Cancellation::default())
            .unwrap()
            .approve_sync(&p.request, consent)
            .unwrap();
        assert!(job.execute(&p.request, &p.recovery).unwrap().complete());
        assert!(!p.request.destination.join("extra").exists());
    }
}

#[test]
fn review_boundary_mirror_protected_roots_are_not_live_witnesses() {
    for excluded in [false, true] {
        let p = protected_root(excluded);
        let extra = p.request.destination.join("extra");
        let live = p.request.source.join("transferable");
        fs::write(&live, b"witness").unwrap();
        let job = p.approve(1);
        fs::remove_file(live).unwrap();
        assert!(job.execute(&p.request, &p.recovery).is_err());
        assert_eq!(fs::read(extra).unwrap(), b"keep");
    }
}

#[test]
fn review_boundary_mirror_destination_equivalence_protects_exclusions_and_conflicts() {
    let mut p = Pair::new();
    p.request.mode = Mode::Mirror;
    let (src, dst) = (&p.request.source, &p.request.destination);
    fs::create_dir(dst.join("FOO")).unwrap();
    fs::write(dst.join("FOO/child"), b"keep").unwrap();
    fs::write(src.join("witness"), b"copy").unwrap();
    let aliases = dst.join("foo").exists();
    p.request.excluded.push("foo".into());
    let result = p.request.compare(&Cancellation::default());
    assert_eq!(result.is_err(), aliases);
    p.request.excluded.clear();
    fs::write(src.join("foo"), b"privileged").unwrap();
    fs::set_permissions(src.join("foo"), fs::Permissions::from_mode(0o4700)).unwrap();
    let result = p.request.compare(&Cancellation::default());
    assert_eq!(result.is_err(), aliases || cfg!(target_os = "macos"));
    assert_eq!(fs::read(dst.join("FOO/child")).unwrap(), b"keep");
}

#[test]
fn skip_conflicts_rechecks_exact_scope_and_protects_aliases_and_subtrees() {
    use whisk::sync::{Action, Reason};
    let mut p = Pair::new();
    p.request.mode = Mode::Mirror;
    let (src, dst) = (&p.request.source, &p.request.destination);
    fs::write(src.join("incoming"), b"new").unwrap();
    fs::write(src.join("blocked"), b"source").unwrap();
    fs::hard_link(src.join("blocked"), src.join("alias")).unwrap();
    fs::create_dir_all(dst.join("blocked/sub")).unwrap();
    fs::write(dst.join("blocked/sub/child"), b"keep").unwrap();
    fs::create_dir(dst.join("extra")).unwrap();
    fs::hard_link(dst.join("blocked/sub/child"), dst.join("extra/link")).unwrap();
    fs::write(dst.join("extra/remove"), b"remove").unwrap();
    let compare = || p.request.compare(&Cancellation::default()).unwrap();
    let auth = SyncAuthorization {
        quiescent: true,
        deletions: 1,
        confirm_empty: false,
    };
    assert_eq!(compare().summary().conflicts, 2);
    assert!(compare().approve_sync(&p.request, auth).is_err());
    assert!(compare().skip_conflicts(&p.request, 1).is_err());
    let mut stale = p.request.clone();
    stale.pane_revisions[0] += 1;
    assert!(compare().skip_conflicts(&stale, 2).is_err());
    let old = compare();
    fs::write(src.join("incoming"), b"edited").unwrap();
    assert!(old.skip_conflicts(&p.request, 2).is_err());
    let reduce = || compare().skip_conflicts(&p.request, 2).unwrap();
    let review = reduce();
    assert_eq!(review.summary().conflicts, 0);
    assert_eq!(review.summary().skipped_conflicts, 3);
    assert_eq!(review.summary().bytes_to_copy, 6);
    assert_eq!(review.summary().deletions, 1);
    let rows = review.page(0, 100).unwrap();
    assert!(!rows.iter().any(|r| r.path.starts_with("blocked/sub")));
    assert!(rows.iter().any(|r| r.path == std::path::Path::new("extra")
        && r.action == Action::Protect
        && r.reason == Reason::ProtectedChild));
    assert!(review
        .approve_sync(
            &p.request,
            SyncAuthorization {
                deletions: 2,
                ..auth
            }
        )
        .is_err());
    let job = reduce().approve_sync(&p.request, auth).unwrap();
    let id = job.id().to_owned();
    let result = job.execute(&p.request, &p.recovery).unwrap();
    assert!(result.complete());
    assert_eq!(result.published, 2);
    assert_eq!(result.skipped.len(), 3);
    assert_eq!(result.skipped[0].kind, "conflict alias");
    assert_eq!(result.skipped[1].kind, "conflict");
    assert_eq!(result.skipped[2].kind, "conflict");
    assert_eq!(inspect_copy(dst, &p.recovery, &id).unwrap(), result);
    assert_eq!(fs::read(dst.join("incoming")).unwrap(), b"edited");
    assert!(!dst.join("extra/remove").exists());
    assert!(!dst.join("alias").exists());
    assert_eq!(fs::read(dst.join("blocked/sub/child")).unwrap(), b"keep");
    assert_eq!(fs::metadata(dst.join("extra/link")).unwrap().nlink(), 2);
}

#[test]
fn skip_conflicts_keeps_complete_groups_and_the_original_selection() {
    let mut p = Pair::new();
    p.request.mode = Mode::Copy;
    p.request.scope = Scope::Selected(vec!["a".into(), "b".into(), "occupied".into()]);
    let (src, dst) = (&p.request.source, &p.request.destination);
    fs::write(src.join("a"), b"copy").unwrap();
    fs::hard_link(src.join("a"), src.join("b")).unwrap();
    fs::write(src.join("unselected"), b"outside").unwrap();
    fs::write(src.join("occupied"), b"source").unwrap();
    fs::write(dst.join("occupied"), b"keep").unwrap();
    let review = p
        .request
        .compare(&Cancellation::default())
        .unwrap()
        .skip_conflicts(&p.request, 1)
        .unwrap();
    assert_eq!(review.summary().skipped_conflicts, 1);
    let job = review.approve_copy(&p.request).unwrap();
    let receipt = job.execute(&p.request, &p.recovery).unwrap();
    assert!(receipt.complete());
    assert_eq!(receipt.published, 2);
    assert_eq!(fs::read(dst.join("a")).unwrap(), b"copy");
    assert_eq!(
        fs::metadata(dst.join("a")).unwrap().ino(),
        fs::metadata(dst.join("b")).unwrap().ino()
    );
    assert!(!dst.join("unselected").exists());
    assert_eq!(fs::read(dst.join("occupied")).unwrap(), b"keep");
}

#[test]
fn unrelated_conflict_preserves_selected_links_and_unchanged_matches() {
    use whisk::sync::Action;
    for mode in [Mode::Copy, Mode::Update, Mode::Mirror] {
        let mut p = Pair::new();
        p.request.mode = mode;
        let (src, dst) = (&p.request.source, &p.request.destination);
        fs::write(src.join("a"), b"copy").unwrap();
        fs::hard_link(src.join("a"), src.join("outside")).unwrap();
        fs::write(src.join("blocked"), b"source").unwrap();
        fs::create_dir(dst.join("blocked")).unwrap();
        let mut names = vec!["a".into(), "blocked".into()];
        if mode != Mode::Copy {
            names.push("equal".into());
            fs::write(src.join("equal"), b"same").unwrap();
            fs::hard_link(src.join("equal"), src.join("another")).unwrap();
            fs::copy(src.join("equal"), dst.join("equal")).unwrap();
            for root in [src, dst] {
                filetime::set_file_mtime(
                    root.join("equal"),
                    filetime::FileTime::from_unix_time(1_700_000_000, 0),
                )
                .unwrap();
            }
        }
        p.request.scope = Scope::Selected(names);
        let review = p
            .request
            .compare(&Cancellation::default())
            .unwrap()
            .skip_conflicts(&p.request, 1)
            .unwrap();
        assert_eq!(review.summary().skipped_conflicts, 1, "{mode:?}");
        let rows = review.page(0, 3).unwrap();
        assert_eq!(rows[0].action, Action::Add);
        assert_eq!(rows[1].action, Action::Protect);
        let job = if mode == Mode::Copy {
            review.approve_copy(&p.request).unwrap()
        } else {
            assert_eq!(rows[2].action, Action::Skip);
            review
                .approve_sync(&p.request, SyncAuthorization::default())
                .unwrap()
        };
        let receipt = job.execute(&p.request, &p.recovery).unwrap();
        assert!(receipt.complete());
        assert_eq!((receipt.published, receipt.skipped.len()), (1, 1));
        assert_eq!(fs::read(dst.join("a")).unwrap(), b"copy");
        assert_eq!(dst.join("a").metadata().unwrap().nlink(), 1);
        assert!(!dst.join("outside").exists());
        assert!(dst.join("blocked").is_dir());
    }
}

#[test]
fn conflict_subtree_can_hide_a_source_alias() {
    let p = Pair::new();
    let (src, dst) = (&p.request.source, &p.request.destination);
    fs::write(src.join("a"), b"keep").unwrap();
    fs::create_dir(src.join("blocked")).unwrap();
    fs::hard_link(src.join("a"), src.join("blocked/alias")).unwrap();
    fs::write(dst.join("blocked"), b"untouched").unwrap();
    let review = p
        .request
        .compare(&Cancellation::default())
        .unwrap()
        .skip_conflicts(&p.request, 1)
        .unwrap();
    assert_eq!(review.summary().skipped_conflicts, 2);
    assert_eq!(review.summary().bytes_to_copy, 0);
    assert_eq!(
        review.page(0, 1).unwrap()[0].reason,
        whisk::sync::Reason::ConflictAlias
    );
}

#[test]
fn skip_conflicts_never_counts_a_protected_name_as_a_live_mirror_witness() {
    let mut p = Pair::new();
    p.request.mode = Mode::Mirror;
    let (src, dst) = (&p.request.source, &p.request.destination);
    fs::write(src.join("blocked"), b"source").unwrap();
    fs::create_dir(dst.join("blocked")).unwrap();
    fs::write(src.join("remaining"), b"only surviving name").unwrap();
    fs::write(dst.join("remove"), b"extra").unwrap();
    let review = p
        .request
        .compare(&Cancellation::default())
        .unwrap()
        .skip_conflicts(&p.request, 1)
        .unwrap();
    assert!(!review.summary().empty_source);
    let job = review
        .approve_sync(
            &p.request,
            SyncAuthorization {
                quiescent: true,
                deletions: 1,
                confirm_empty: false,
            },
        )
        .unwrap();
    fs::remove_file(src.join("remaining")).unwrap();
    assert!(job.execute(&p.request, &p.recovery).is_err());
    assert_eq!(fs::read(dst.join("remove")).unwrap(), b"extra");
}

#[test]
fn skip_conflicts_drops_parent_timestamp_restore_for_withheld_alias() {
    let p = Pair::new();
    let (src, dst) = (&p.request.source, &p.request.destination);
    fs::create_dir(src.join("folder")).unwrap();
    fs::create_dir(dst.join("folder")).unwrap();
    fs::write(src.join("blocked"), b"source").unwrap();
    fs::create_dir(dst.join("blocked")).unwrap();
    fs::hard_link(src.join("blocked"), src.join("folder/alias")).unwrap();
    for root in [src, dst] {
        filetime::set_file_mtime(
            root.join("folder"),
            filetime::FileTime::from_unix_time(1_700_000_000, 0),
        )
        .unwrap();
    }
    let review = p
        .request
        .compare(&Cancellation::default())
        .unwrap()
        .skip_conflicts(&p.request, 1)
        .unwrap();
    let folder = review.page(1, 1).unwrap().pop().unwrap();
    assert_eq!(folder.path, PathBuf::from("folder"));
    assert_eq!(folder.action, whisk::sync::Action::Skip);
}

#[test]
fn skip_conflicts_requires_empty_consent_when_only_protected_source_remains() {
    let mut p = Pair::new();
    p.request.mode = Mode::Mirror;
    fs::write(p.request.source.join("blocked"), b"source").unwrap();
    fs::create_dir(p.request.destination.join("blocked")).unwrap();
    fs::write(p.request.destination.join("remove"), b"extra").unwrap();
    let review = p
        .request
        .compare(&Cancellation::default())
        .unwrap()
        .skip_conflicts(&p.request, 1)
        .unwrap();
    assert!(review.summary().empty_source);
    assert!(review
        .approve_sync(
            &p.request,
            SyncAuthorization {
                quiescent: true,
                deletions: 1,
                confirm_empty: false,
            }
        )
        .is_err());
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
