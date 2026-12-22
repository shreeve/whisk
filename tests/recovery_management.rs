use std::fs;
use std::io;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::Path;
use whisk::job::Cancellation;
use whisk::sync::{
    acknowledge_interrupted_copy, inspect_copy, inspect_recovery, manage_recovery, Mode,
    RecoveryAction::*, Request, Scope,
};

#[test]
fn cancel_while_rechecking_local_recovery_keeps_the_receipt() -> io::Result<()> {
    use whisk::sync::remote::{Direction, Endpoint, Route};
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let mut req = Request::new(base.join("src"), base.join("dst"), Scope::All);
    req.mode = Mode::Copy;
    let storage = base.join("private");
    for dir in [&req.source, &req.destination, &storage] {
        fs::create_dir(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    for i in 0..4096 {
        fs::write(req.source.join(format!("file-{i}")), b"live")?;
    }
    let job = req.compare(&Cancellation::default())?.approve_copy(&req)?;
    let id = job.id().to_owned();
    assert!(job.execute(&req, &storage)?.complete());
    let local = Endpoint {
        host: "127.0.0.1".into(),
        helper: env!("CARGO_BIN_EXE_whisk-engine").into(),
        control: None,
        route: Route::Ssh,
        direction: Direction::Pull,
    };
    for dispose in [false, true] {
        let report = inspect_recovery(&req.destination, &storage, &id)?;
        let token = Cancellation::default();
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(1));
                token.cancel();
            });
            if dispose {
                local.manage_recovery(
                    &req.destination,
                    &storage,
                    &id,
                    report,
                    DisposeComplete,
                    &token,
                )
            } else {
                local
                    .inspect_recovery(&req.destination, &storage, &id, &token)
                    .map(drop)
            }
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(inspect_copy(&req.destination, &storage, &id)?.complete());
    }
    Ok(())
}

#[test]
fn detailed_recovery_spills_and_prioritizes_uncertainty() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let base = tmp.path().canonicalize()?;
    let mut req = Request::new(base.join("src"), base.join("dst"), Scope::All);
    req.mode = Mode::Copy;
    let store = base.join("private");
    for dir in [&req.source, &req.destination, &store] {
        fs::create_dir(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    for i in 0..260 {
        fs::write(req.source.join(format!("entry-{i:03}")), b"a")?;
    }
    let job = req.compare(&Cancellation::default())?.approve_copy(&req)?;
    let id = job.id().to_owned();
    assert!(job.execute(&req, &store)?.complete());
    let pending = store.join(".whisk-transaction");
    fs::rename(store.join(format!(".whisk-complete-{id}")), &pending)?;
    fs::write(req.destination.join("entry-258"), b"later")?;
    let report = inspect_recovery(&req.destination, &store, &id)?;
    assert_eq!(report.entries.len(), 260);
    assert!(report.entries.spilled());
    let first = report.entries.page(0, 256)?;
    assert_eq!(first[0].path, Path::new("entry-258"));
    assert_eq!(first[0].state, "Uncertain");
    assert_eq!(first[255].path, Path::new("entry-254"));
    let tail = report.entries.page(256, 256)?;
    assert_eq!(tail.len(), 4);
    assert_eq!(tail[3].path, Path::new("entry-259"));
    assert!(report.entries.page(0, 257).is_err());
    let inspect = || inspect_recovery(&req.destination, &store, &id);
    let archive = |review| manage_recovery(&req.destination, &store, &id, review, ArchiveUncertain);
    if std::env::var("WHISK_ENGINE_FIXTURE").as_deref() == Ok("sshd") {
        use whisk::sync::remote::{Direction, Endpoint, Route};
        let mut peer = Endpoint {
            host: "127.0.0.1".into(),
            helper: env!("CARGO_BIN_EXE_whisk-engine").into(),
            control: None,
            route: Route::Ssh,
            direction: Direction::Pull,
        };
        let cancel = Cancellation::default();
        let pull = peer.inspect_recovery(&req.destination, &store, &id, &cancel)?;
        assert!(pull.entries.spilled());
        assert_eq!(pull.entries.page(0, 256)?, first);
        peer.direction = Direction::Push;
        let view = || peer.inspect_recovery(&req.destination, &store, &id, &cancel);
        let release = |review| {
            peer.manage_recovery(
                &req.destination,
                &store,
                &id,
                review,
                ArchiveUncertain,
                &cancel,
            )
        };
        let remote = view()?;
        assert!(remote.entries.spilled());
        assert_eq!(remote.entries.page(0, 256)?, first);
        assert_eq!(remote.entries.page(256, 256)?, tail);
        fs::write(req.destination.join("entry-258"), b"changed again")?;
        assert!(release(remote).is_err());
        assert!(pending.is_dir());
        release(view()?)?;
    } else {
        fs::write(req.destination.join("entry-258"), b"changed again")?;
        assert!(archive(report).is_err());
        assert!(pending.is_dir());
        archive(inspect()?)?;
    }
    assert!(inspect()?.archived);
    assert_eq!(
        fs::read(req.destination.join("entry-258"))?,
        b"changed again"
    );
    Ok(())
}

fn completed(base: &Path) -> io::Result<String> {
    let mut req = Request::new(base.join("src"), base.join("dst"), Scope::All);
    req.mode = Mode::Copy;
    req.verify_content = true;
    let store = base.join("private");
    for dir in [&req.source, &req.destination, &store] {
        fs::create_dir(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    fs::write(req.source.join("a"), b"kept")?;
    fs::hard_link(req.source.join("a"), req.source.join("b"))?;
    symlink("missing", req.source.join("c"))?;
    let approved = req.compare(&Cancellation::default())?.approve_copy(&req)?;
    let id = approved.id().to_owned();
    assert!(approved.execute(&req, &store)?.complete());
    Ok(id)
}

#[test]
fn recovery_ack_rejects_identical_replacement_logs() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let base = tmp.path().canonicalize()?;
    let id = completed(&base)?;
    let dst = base.join("dst");
    let store = base.join("private");
    let pending = store.join(".whisk-transaction");
    fs::rename(store.join(format!(".whisk-complete-{id}")), &pending)?;
    let inspect = || inspect_copy(&dst, &store, &id);
    let ack = |outcome: &whisk::sync::CopyOutcome| {
        acknowledge_interrupted_copy(&dst, &store, &id, outcome)
    };
    for name in ["installed", "intent"] {
        let stale = inspect()?;
        let log = pending.join(name);
        let saved = base.join(name);
        fs::rename(&log, &saved)?;
        fs::copy(&saved, &log)?;
        assert_ne!(fs::metadata(&saved)?.ino(), fs::metadata(&log)?.ino());
        assert!(ack(&stale).is_err());
        assert_eq!(fs::read(&log)?, fs::read(&saved)?);
    }
    ack(&inspect()?)?;
    assert!(!pending.exists());
    Ok(())
}

#[test]
fn recovery_hard_link_edit_marks_every_alias_uncertain() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let base = tmp.path().canonicalize()?;
    let id = completed(&base)?;
    let dst = base.join("dst");
    let store = base.join("private");
    let live = dst.join("a");
    let modified = filetime::FileTime::from_last_modification_time(&fs::metadata(&live)?);
    fs::write(&live, b"edit")?;
    filetime::set_file_mtime(&live, modified)?;
    for pending in [true, false] {
        let complete = store.join(format!(".whisk-complete-{id}"));
        let active = store.join(".whisk-transaction");
        if pending {
            fs::rename(&complete, &active)?;
        } else {
            fs::rename(&active, &complete)?;
        }
        let report = inspect_recovery(&dst, &store, &id)?;
        let out = &report.outcome;
        assert_eq!(out.pending, pending);
        assert_eq!((out.published, out.staged, out.uncertain), (1, 0, 2));
        assert_eq!(out.published_bytes, 0);
        assert_eq!(out.bytes_to_copy, 8);
        assert!(!report.disposable);
        let rows = report.entries.page(0, 3)?;
        assert_eq!(rows[0].state, "Uncertain");
        assert_eq!(rows[1].state, "Uncertain");
        assert_eq!(rows[2].state, "Published");
        let summary = inspect_copy(&dst, &store, &id)?;
        assert_eq!(&summary, out);
        assert!(acknowledge_interrupted_copy(&dst, &store, &id, &summary).is_err());
        assert!(manage_recovery(&dst, &store, &id, report, Acknowledge).is_err());
    }
    Ok(())
}

#[test]
fn recovery_rejects_same_id_in_pending_and_named_folders() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let base = tmp.path().canonicalize()?;
    let id = completed(&base)?;
    let dst = base.join("dst");
    let store = base.join("private");
    let mut named = store.join(format!(".whisk-complete-{id}"));
    let pending = store.join(".whisk-transaction");
    fs::create_dir(&pending)?;
    fs::set_permissions(&pending, fs::Permissions::from_mode(0o700))?;
    for log in ["intent", "installed"] {
        fs::copy(named.join(log), pending.join(log))?;
    }
    for kind in ["complete", "preparing", "interrupted"] {
        let next = store.join(format!(".whisk-{kind}-{id}"));
        if next != named {
            fs::rename(&named, &next)?;
            named = next;
        }
        assert!(inspect_copy(&dst, &store, &id).is_err(), "{kind}");
        assert!(inspect_recovery(&dst, &store, &id).is_err(), "{kind}");
    }
    Ok(())
}

#[test]
fn release_uncertain_requires_unchanged_slots_and_no_pending_acl_repair() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let base = tmp.path().canonicalize()?;
    let id = completed(&base)?;
    let dst = base.join("dst");
    let store = base.join("private");
    let pending = store.join(".whisk-transaction");
    let archive = store.join(format!(".whisk-interrupted-{id}"));
    fs::rename(store.join(format!(".whisk-complete-{id}")), &pending)?;
    for (name, slot) in [("a", "0"), ("b", "1"), ("c", "2")] {
        fs::rename(dst.join(name), pending.join(slot))?;
    }
    fs::write(dst.join("a"), b"later")?;
    let inspect = || inspect_recovery(&dst, &store, &id);
    let act = |report, action| manage_recovery(&dst, &store, &id, report, action);
    let inspected = inspect()?;
    assert_eq!(inspected.outcome.uncertain, 3);
    assert_eq!(inspected.entries.len(), 3);
    assert_eq!(inspected.retained_count, 3);
    assert_eq!(inspected.retained_bytes, 4 + 7);
    let rows = inspected.entries.page(0, 3)?;
    assert!(rows[0].expected.contains("4 bytes"));
    assert!(rows[0].observed.as_ref().unwrap().contains("5 bytes"));
    assert!(act(inspect()?, Acknowledge).is_err());
    assert!(act(inspect()?, DisposeComplete).is_err());
    fs::set_permissions(pending.join("0"), fs::Permissions::from_mode(0o400))?;
    assert!(act(inspected, ArchiveUncertain).is_err());
    let before = inspect()?;
    let marker = pending.join("restore-delete-acl-123");
    fs::create_dir(&marker)?;
    assert!(inspect()
        .unwrap_err()
        .to_string()
        .contains("delete protection"));
    assert!(act(before, ArchiveUncertain).is_err());
    assert!(marker.is_dir());
    fs::remove_dir(marker)?;
    let before = inspect()?;
    fs::create_dir(&archive)?;
    assert!(act(before, ArchiveUncertain).is_err());
    fs::remove_dir(&archive)?;
    let original = fs::metadata(pending.join("0"))?.ino();
    let intent = fs::read(pending.join("intent"))?;
    let installed = fs::read(pending.join("installed"))?;
    act(inspect()?, ArchiveUncertain)?;
    assert!(!pending.exists());
    assert_eq!(fs::metadata(archive.join("0"))?.ino(), original);
    assert_eq!(fs::metadata(archive.join("1"))?.ino(), original);
    assert_eq!(fs::read_link(archive.join("2"))?, Path::new("missing"));
    assert_eq!(fs::read(archive.join("intent"))?, intent);
    assert_eq!(fs::read(archive.join("installed"))?, installed);
    assert_eq!(fs::read(dst.join("a"))?, b"later");
    let archived = inspect()?;
    assert!(!archived.outcome.pending && !archived.outcome.complete());
    assert!(act(archived, DisposeComplete).is_err());
    assert!(act(inspect()?, ArchiveUncertain).is_err());
    Ok(())
}

#[test]
#[cfg(target_os = "macos")]
fn protected_second_log_leaves_the_complete_receipt_inspectable() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let base = tmp.path().canonicalize()?;
    let id = completed(&base)?;
    let storage = base.join("private");
    let target = base.join("dst");
    let receipt = storage.join(format!(".whisk-complete-{id}"));
    let intent = receipt.join("intent");
    let installed = receipt.join("installed");
    let saved = fs::read(&installed)?;
    let flags = |value: &str| -> io::Result<()> {
        assert!(std::process::Command::new("/usr/bin/chflags")
            .arg(value)
            .arg(&intent)
            .status()?
            .success());
        Ok(())
    };
    flags("uchg")?;
    let result = inspect_recovery(&target, &storage, &id)
        .and_then(|report| manage_recovery(&target, &storage, &id, report, DisposeComplete));
    flags("nouchg")?;
    assert!(result.is_err());
    assert_eq!(fs::read(installed)?, saved);
    assert!(inspect_copy(&target, &storage, &id)?.complete());
    Ok(())
}

#[test]
fn disposal_does_not_replace_a_previous_cleanup() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let id = completed(&base)?;
    let storage = base.join("private");
    let target = base.join("dst");
    let other = storage.join(format!(".whisk-disposing-{id}"));
    fs::create_dir(&other)?;
    fs::write(other.join("intent"), b"preserve")?;
    let report = inspect_recovery(&target, &storage, &id)?;
    assert!(manage_recovery(&target, &storage, &id, report, DisposeComplete).is_err());
    assert_eq!(fs::read(other.join("intent"))?, b"preserve");
    assert!(inspect_copy(&target, &storage, &id)?.complete());
    Ok(())
}

#[test]
fn only_an_unchanged_complete_receipt_is_disposable() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let base = tmp.path().canonicalize()?;
    let id = completed(&base)?;
    let dst = base.join("dst");
    let store = base.join("private");
    let receipt = store.join(format!(".whisk-complete-{id}"));
    let inspect = || inspect_recovery(&dst, &store, &id);
    let dispose = |report| manage_recovery(&dst, &store, &id, report, DisposeComplete);
    let log = receipt.join("installed");
    let outside = base.join("outside");
    fs::write(&outside, b"sentinel")?;
    let stale = inspect()?;
    let saved = base.join("saved");
    fs::rename(&log, &saved)?;
    fs::copy(&saved, &log)?;
    assert!(dispose(stale).is_err());
    assert_eq!(fs::read(&log)?, fs::read(&saved)?);
    let stale = inspect()?;
    symlink(&outside, receipt.join("untracked"))?;
    assert!(dispose(stale).is_err());
    assert!(inspect().is_err());
    fs::remove_file(receipt.join("untracked"))?;
    let stale = inspect()?;
    fs::hard_link(&log, base.join("alias"))?;
    assert!(dispose(stale).is_err());
    fs::remove_file(base.join("alias"))?;
    let stale = inspect()?;
    fs::write(&log, b"damaged")?;
    assert!(dispose(stale).is_err());
    assert!(inspect().is_err());
    fs::rename(saved, &log)?;
    let active = store.join(".whisk-transaction");
    fs::create_dir(&active)?;
    assert!(dispose(inspect()?).is_err());
    fs::remove_dir(&active)?;
    let stale = inspect()?;
    fs::rename(dst.join("c"), base.join("original"))?;
    symlink("later", dst.join("c"))?;
    assert!(dispose(stale).is_err());
    assert!(dispose(inspect()?).is_err());
    assert!(receipt.join("intent").is_file() && log.is_file());
    assert_eq!(fs::read_link(dst.join("c"))?, Path::new("later"));
    assert_eq!(fs::read(outside)?, b"sentinel");

    let next = base.join("next");
    fs::create_dir(&next)?;
    let key = completed(&next)?;
    let storage = next.join("private");
    let target = next.join("dst");
    fs::write(storage.join("archive"), b"kept")?;
    let report = inspect_recovery(&target, &storage, &key)?;
    assert!(report.outcome.complete());
    assert_eq!(report.retained_count, 0);
    assert!(report.journal_bytes > 0);
    manage_recovery(&target, &storage, &key, report, DisposeComplete)?;
    assert!(inspect_copy(&target, &storage, &key).is_err());
    assert_eq!(fs::read_dir(&storage)?.count(), 1);
    assert_eq!(fs::read(storage.join("archive"))?, b"kept");
    assert_eq!(fs::read(target.join("a"))?, b"kept");
    assert_eq!(fs::read_link(target.join("c"))?, Path::new("missing"));
    Ok(())
}
