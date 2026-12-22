//! Run via scripts/profile-sync.py. The driver supplies the SSH fixture and
//! launches one job per process, so profile counters cannot cross jobs.
#![cfg(feature = "profile-sync")]
use serde_json::json;
use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::Instant;
use whisk::job::Cancellation;
use whisk::sync::remote::{Direction, Endpoint, Route};
use whisk::sync::{Mode, Request, Scope, SyncAuthorization};

fn contents(index: usize, mixed: bool) -> Vec<u8> {
    let size = match (mixed, index % 10) {
        (true, 9) => 1_963_136,
        (true, _) => 4096,
        _ => 8,
    };
    (index as u64).to_le_bytes().repeat(size / 8)
}

fn inventory(dir: &Path, expected: usize) -> io::Result<()> {
    let mut count = 0;
    for entry in dir.read_dir()? {
        assert!(!entry?.file_type()?.is_symlink());
        count += 1;
    }
    assert_eq!(count, expected, "unexpected inventory in {dir:?}");
    Ok(())
}

#[test]
#[ignore = "requires an explicit disposable workload"]
fn measure() -> io::Result<()> {
    let var = |name| env::var(name).expect("use scripts/profile-sync.py");
    let case = var("PROFILE_CASE");
    let count: usize = var("PROFILE_COUNT").parse().unwrap();
    let route = var("PROFILE_ROUTE");
    let temp = tempfile::tempdir_in(var("PROFILE_TEMP"))?;
    let base = temp.path().canonicalize()?;
    // Set PROFILE_VOLUME to a folder on a second disposable volume to copy between them.
    let other = env::var_os("PROFILE_VOLUME")
        .map(tempfile::tempdir_in)
        .transpose()?;
    let far = other
        .as_ref()
        .map_or(Ok(base.clone()), |t| t.path().canonicalize())?;
    let (src, dst, recovery) = (base.join("src"), far.join("dst"), far.join("jobs"));
    for dir in [&src, &dst, &recovery] {
        fs::create_dir(dir)?;
    }
    fs::set_permissions(&recovery, fs::Permissions::from_mode(0o700))?;
    let deleting = case == "mirror";
    let incremental = case == "incremental";
    let repeat = case == "repeat";
    // A routine backup of deep project folders: a few files per folder, half
    // with only a different date, and one in thirty with different contents.
    // The same folders again, after a finished backup.
    let unchanged = case == "unchanged";
    let backup = case == "backup" || unchanged;
    let mixed = case == "mixed";
    let roots = if case == "multi" { 4 } else { 1 };
    let per_folder = if case == "folders" { 1 } else { 1000 };
    let names: Vec<_> = (0..roots).map(|i| format!("tree{i}")).collect();
    let relative = |i: usize| {
        format!(
            "{}/d{:06}/f{i:08}",
            names[i % roots],
            i / (roots * per_folder)
        )
    };
    let existing = incremental || repeat || deleting || backup;
    for root in &names {
        fs::create_dir(src.join(root))?;
        if existing {
            fs::create_dir(dst.join(root))?;
        }
    }
    let path = |i| {
        if case == "wide" {
            format!("tree0/f{i:08}")
        } else if backup || case == "deep" {
            format!("tree0/a/b/c/d/e/f/g/h/d{:06}/f{i:08}", i / 5)
        } else {
            relative(i)
        }
    };
    let mut bytes = 0;
    for i in 0..count {
        let file = src.join(path(i));
        let target = dst.join(path(i));
        if backup || case == "deep" || i % (roots * per_folder) < roots {
            fs::create_dir_all(file.parent().unwrap())?;
            if existing {
                fs::create_dir_all(target.parent().unwrap())?;
            }
        }
        let data = contents(i, mixed);
        if !deleting || i == 0 {
            fs::write(&file, &data)?;
        }
        if existing {
            if incremental && i % 100 == 0 || backup && !unchanged && i % 30 == 0 {
                fs::write(&target, b"stale")?;
                bytes += data.len() as u64;
            } else {
                fs::write(&target, &data)?;
            }
            if !deleting || i == 0 {
                let time = filetime::FileTime::from_last_modification_time(&file.metadata()?);
                let time = if backup && !unchanged && i % 2 == 0 {
                    filetime::FileTime::from_unix_time(time.unix_seconds() - 60, 0)
                } else {
                    time
                };
                filetime::set_file_mtime(&target, time)?;
            }
        } else {
            bytes += data.len() as u64;
        }
    }
    if unchanged {
        // Folder dates settle last, as they do after a real sync.
        for i in (0..count).step_by(5) {
            let (from, to) = (src.join(path(i)), dst.join(path(i)));
            let time = from.parent().unwrap().metadata()?;
            let time = filetime::FileTime::from_last_modification_time(&time);
            filetime::set_file_mtime(to.parent().unwrap(), time)?;
        }
    }
    let adjacent = matches!(case.as_str(), "adjacent-update" | "adjacent-mirror");
    let mut selection: Vec<_> = names.iter().map(Into::into).collect();
    let matching = dst.join("matching");
    let original = if adjacent {
        selection.push("matching".into());
        let sibling = src.join("matching");
        fs::write(&sibling, b"untouched")?;
        fs::write(&matching, b"untouched")?;
        filetime::set_file_mtime(
            &matching,
            filetime::FileTime::from_last_modification_time(&sibling.metadata()?),
        )?;
        Some(matching.symlink_metadata()?)
    } else {
        None
    };
    if env::var_os("PROFILE_RSYNC").is_some() {
        let start = Instant::now();
        let status = std::process::Command::new("rsync")
            .arg("-a")
            .arg(src.join("tree0"))
            .arg(&dst)
            .status()?;
        assert!(status.success());
        let result = json!({"case":case, "tool":"rsync -a", "files":count, "receipt_ns":start.elapsed().as_nanos()});
        println!("PROFILE {result}");
        return Ok(());
    }
    if env::var_os("PROFILE_COPY").is_some() {
        let names = names.iter().map(Into::into).collect();
        let start = Instant::now();
        let outcome =
            Request::new(&src, &dst, Scope::Selected(names)).copy(&Cancellation::default())?;
        let elapsed = start.elapsed();
        assert!(outcome.complete() && outcome.skipped.is_empty());
        assert_eq!(outcome.published_bytes, bytes);
        for i in 0..count {
            assert_eq!(fs::read(dst.join(path(i)))?, contents(i, mixed));
        }
        let result = json!({"case":case, "files":count, "receipt_ns":elapsed.as_nanos(),
            "execution":whisk::profile::take()});
        println!("PROFILE {result}");
        return Ok(());
    }
    let mut req = Request::new(&src, &dst, Scope::Selected(selection));
    req.mode = if deleting || case == "adjacent-mirror" {
        Mode::Mirror
    } else if existing || adjacent {
        Mode::Update
    } else {
        Mode::Copy
    };
    req.verify_content = var("PROFILE_VERIFY") == "1";
    req.stream_copy = env::var("PROFILE_STREAM").as_deref() == Ok("1");
    let expected_deletions = if deleting { count - 1 } else { 0 };
    let consent = SyncAuthorization {
        quiescent: true,
        deletions: expected_deletions,
        confirm_empty: false,
    };
    let cancel = Cancellation::default();
    let start = Instant::now();
    // Both review types have identical authorization contracts.
    macro_rules! run {
        ($review:expr, $apply:expr) => {{
            let review = $review?;
            let compared = start.elapsed();
            assert_eq!(review.summary().conflicts, 0);
            assert_eq!(review.summary().deletions, expected_deletions);
            assert_eq!(review.summary().streaming, req.stream_copy);
            if req.stream_copy {
                assert_eq!(review.len(), 1);
                assert_eq!(review.summary().bytes_to_copy, 0);
            } else {
                assert_eq!(review.summary().bytes_to_copy, bytes);
            }
            let rows = review.len();
            let quick = review.summary().quick_matches;
            let comparison = whisk::profile::take();
            let approved = if existing || adjacent { review.approve_sync(&req, consent)? } else { review.approve_copy(&req)? };
            let ready = start.elapsed();
            // Local and loopback fixtures share a filesystem. Observe the
            // first payload independently of sender and receiver counters.
            let first = recovery.join(format!(".whisk-preparing-{}/tree", approved.id())).join(path(0));
            let (outcome, first_ns) = if req.mode == Mode::Copy && roots == 1 {
                std::thread::scope(|scope| -> io::Result<_> {
                    let worker = scope.spawn(|| approved.execute(&req, &recovery));
                    let mut observed = None;
                    while !worker.is_finished() {
                        if fs::read(&first).is_ok_and(|data| data == contents(0, mixed)) {
                            observed = Some(start.elapsed().as_nanos());
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    Ok((worker.join().unwrap()?, observed))
                })?
            } else {
                ($apply(approved)?, None)
            };
            let elapsed = start.elapsed();
            assert!(outcome.complete() && outcome.skipped.is_empty());
            assert_eq!(outcome.published_bytes, bytes);
            json!({"case":case, "route":route, "files":count, "rows":rows, "bytes":bytes,
                "quick":quick, "streaming":req.stream_copy, "first_private_ns":first_ns,
                "compare_ns":compared.as_nanos(), "approval_ns":(ready-compared).as_nanos(),
                "receipt_ns":elapsed.as_nanos(), "comparison":comparison, "execution":whisk::profile::take()})
        }};
    }
    let mut result = if route == "local" {
        run!(
            req.compare(&cancel),
            |a: whisk::sync::ApprovedCopy| if env::var_os("PROFILE_OLD").is_some() {
                a.execute(&req, &recovery)
            } else {
                a.sync(&req)
            }
        )
    } else {
        let ep = Endpoint {
            host: "127.0.0.1".into(),
            helper: var("PROFILE_HELPER").into(),
            control: Some(var("PROFILE_CONTROL").into()),
            route: Route::Ssh,
            direction: if route == "pull" {
                Direction::Pull
            } else {
                Direction::Push
            },
        };
        run!(
            ep.compare(&req, &cancel),
            |a: whisk::sync::remote::RemoteApproved| a.execute(&req, &recovery)
        )
    };
    let validation = Instant::now();
    inventory(&dst, roots + usize::from(adjacent))?;
    if let Some(before) = original {
        let live = matching.symlink_metadata()?;
        let version = |m: &fs::Metadata| (m.dev(), m.ino(), m.ctime(), m.ctime_nsec());
        assert_eq!(version(&live), version(&before));
        assert_eq!(fs::read(&matching)?, b"untouched");
    }
    for (index, root) in names.iter().enumerate() {
        let files = if deleting {
            1
        } else {
            (count - index).div_ceil(roots)
        };
        if backup {
            continue;
        }
        if case == "wide" {
            inventory(&dst.join(root), files)?;
        } else {
            let groups = (count - index).div_ceil(roots).div_ceil(per_folder);
            inventory(&dst.join(root), groups)?;
            for d in 0..groups {
                inventory(
                    &dst.join(root).join(format!("d{d:06}")),
                    files.saturating_sub(d * per_folder).min(per_folder),
                )?;
            }
        }
    }
    for i in 0..if deleting { 1 } else { count } {
        let file = dst.join(path(i));
        assert!(file.symlink_metadata()?.is_file());
        assert_eq!(fs::read(file)?, contents(i, mixed));
    }
    result["independent_ns"] = json!(validation.elapsed().as_nanos());
    println!("PROFILE {result}");
    Ok(())
}
