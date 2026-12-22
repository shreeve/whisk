//! Which items count as different, and how little is read to find out.
use super::*;
use std::fs::File;
use std::os::unix::fs::{symlink, FileExt, MetadataExt};
use std::os::unix::net::UnixListener;

const KB16: u64 = 16 << 10;
const MB: u64 = 1 << 20;

/// The same name on both sides, with one date.
fn both(p: &Pair, name: &str, a: &str, b: &str) -> io::Result<()> {
    p.source(&[(name, a)])?;
    p.destination(&[(name, b)])?;
    age(&p.src(name))?;
    age(&p.dst(name))
}

#[test]
fn reviews_match_an_independent_inventory_after_random_edits() -> io::Result<()> {
    let mut p = Pair::local()?;
    p.request.mode = Mode::Mirror;
    let mut seed = 0x3054_1963_u64;
    let mut pick = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let name = |n| format!("item-{n:02}");
    for i in 0..24 {
        both(&p, &name(i), "same", "same")?;
    }
    for round in 0..48 {
        for _ in 0..5 {
            let source = pick(2) == 0;
            let place = |n| {
                if source {
                    p.src(&name(n))
                } else {
                    p.dst(&name(n))
                }
            };
            let path = place(pick(32));
            match pick(6) {
                0 if path.exists() => fs::remove_file(path)?,
                1 if path.exists() => fs::rename(path, place(pick(32)))?,
                2 if path.exists() => mode(&path, if pick(2) == 0 { 0o600 } else { 0o640 })?,
                3 if path.exists() => {
                    let time = filetime::FileTime::from_last_modification_time(&path.metadata()?);
                    fs::write(&path, [round; 4])?;
                    filetime::set_file_mtime(path, time)?;
                }
                4 => {
                    let replacement = place(99);
                    fs::write(&replacement, b"same")?;
                    fs::rename(replacement, path)?;
                }
                _ => fs::write(path, vec![round; pick(8) as usize])?,
            }
        }
        for quick in [true, false] {
            p.request.quick_mode = quick;
            let review = p.compare()?;
            let actual = decisions(&review)?;
            for i in 0..32 {
                let (a, b) = (p.src(&name(i)), p.dst(&name(i)));
                let expected = match (a.metadata(), b.metadata()) {
                    (Err(_), Err(_)) => None,
                    (Err(_), Ok(_)) => Some(Action::Delete),
                    (Ok(_), Err(_)) => Some(Action::Add),
                    (Ok(s), Ok(d)) => {
                        let same_time = s.modified()? == d.modified()?;
                        let same_data = (quick && same_time) || fs::read(a)? == fs::read(b)?;
                        Some(if s.len() != d.len() || !same_data {
                            Action::Replace
                        } else if !same_time || s.mode() != d.mode() {
                            Action::Metadata
                        } else {
                            Action::Skip
                        })
                    }
                };
                let found = actual.get(&name(i)).map(|r| r.0);
                assert_eq!(found, expected, "{round} {i} {quick}");
            }
        }
    }
    Ok(())
}

#[test]
fn only_files_of_one_size_are_read() -> io::Result<()> {
    everywhere(|p| {
        both(p, "empty", "", "")?;
        both(p, "size", "a", "long")?;
        both(p, "touch", "same", "same")?;
        both(p, "mode", "ok", "ok")?;
        filetime::set_file_mtime(p.dst("touch"), filetime::FileTime::from_unix_time(9, 9))?;
        mode(&p.dst("mode"), 0o400)?;
        p.source(&[("new", "hello")])?;
        p.destination(&[("extra", "keep")])?;
        p.request.quick_mode = false;
        let review = p.compare()?;
        let rows = decisions(&review)?;
        assert_eq!(rows["empty"], (Action::Skip, Reason::Empty));
        assert_eq!(rows["size"], (Action::Replace, Reason::Size));
        assert_eq!(rows["touch"], (Action::Metadata, Reason::ContentEqual));
        assert_eq!(rows["mode"], (Action::Metadata, Reason::ContentEqual));
        assert_eq!(rows["new"], (Action::Add, Reason::SourceOnly));
        assert_eq!(rows["extra"], (Action::Keep, Reason::DestinationOnly));
        assert_eq!(review.summary().bytes_read_per_side, 6);
        assert_eq!(review.summary().bytes_to_copy, 6);
        assert!(!p.dst("new").exists());
        Ok(())
    })
}

#[test]
fn quick_mode_trusts_an_equal_size_and_date() -> io::Result<()> {
    everywhere(|p| {
        both(p, "edit", "left", "lost")?;
        let quick = p.compare()?;
        assert_eq!(quick.summary().bytes_read_per_side, 0);
        assert_eq!(
            decisions(&quick)?["edit"],
            (Action::Skip, Reason::QuickMatch)
        );
        p.request.quick_mode = false;
        let full = p.compare()?;
        assert_eq!(full.summary().bytes_read_per_side, 4);
        let expected = (Action::Replace, Reason::ContentMismatch);
        assert_eq!(decisions(&full)?["edit"], expected);
        Ok(())
    })
}

#[test]
fn a_large_file_is_checked_at_its_start_and_then_read_once() -> io::Result<()> {
    everywhere(|p| {
        p.request.quick_mode = false;
        let mut expected = Vec::new();
        for i in 0..64 {
            let name = format!("item-{i:02}");
            let size = if i == 1 { 16 * MB } else { MB + 1 };
            let change = match i % 4 {
                0 => Some(0),
                1 => Some(size - 1),
                _ => None,
            };
            for path in [p.src(&name), p.dst(&name)] {
                let file = File::create(&path)?;
                file.set_len(size)?;
                if let Some(at) = change.filter(|_| path == p.src(&name)) {
                    file.write_all_at(b"x", at)?;
                }
                drop(file);
                mode(
                    &path,
                    if i % 4 == 2 && path == p.src(&name) {
                        0o640
                    } else {
                        0o600
                    },
                )?;
                age(&path)?;
            }
            let (action, reason, read) = match i % 4 {
                0 => (Action::Replace, Reason::HeadMismatch, KB16),
                1 => (Action::Replace, Reason::ContentMismatch, KB16 + size),
                2 => (Action::Metadata, Reason::ContentEqual, KB16 + size),
                _ => (Action::Skip, Reason::ContentEqual, KB16 + size),
            };
            expected.push((PathBuf::from(name), action, reason, read));
        }
        let rows: io::Result<Vec<_>> = p.compare()?.rows().collect();
        let found: Vec<_> = rows?
            .into_iter()
            .map(|r| (r.path, r.action, r.reason, r.bytes_read_per_side))
            .collect();
        assert_eq!(found, expected, "{}", p.name());
        Ok(())
    })
}

#[test]
fn a_selection_means_exactly_those_names() -> io::Result<()> {
    everywhere(|p| {
        p.source(&[("present", "new"), ("a\nb/x", "data")])?;
        p.destination(&[("present", "old"), ("sibling", "not selected")])?;
        p.request.mode = Mode::Mirror;
        for invalid in [
            &[][..],
            &["."],
            &[".."],
            &["a\nb/x"],
            &["present", "present"],
        ] {
            p.select(invalid);
            assert!(p.compare().is_err(), "{invalid:?}");
        }
        p.select(&["present", "a\nb"]);
        let rows = decisions(&p.compare()?)?;
        let names: Vec<_> = rows.keys().map(String::as_str).collect();
        assert_eq!(names, ["a\nb", "a\nb/x", "present"]);
        Ok(())
    })
}

#[test]
fn excluded_and_special_items_protect_everything_around_them() -> io::Result<()> {
    everywhere(|p| {
        // A socket's whole path has to be short.
        let bind = |path: &Path| UnixListener::bind(path);
        let _kept = [
            bind(&p.src("sock"))?,
            bind(&p.dst("only"))?,
            bind(&p.dst("busy"))?,
        ];
        p.source(&[("busy", "regular file"), ("excluded", "not copied")])?;
        p.destination(&[
            ("sock/nested/", ""),
            ("extra/sub/excluded", "protected"),
            ("extra/remove", "review"),
        ])?;
        symlink("missing//literal", p.src("link"))?;
        symlink("missing/literal", p.dst("link"))?;
        p.request.excluded.push("excluded".into());
        p.request.mode = Mode::Mirror;
        let review = p.compare()?;
        let rows = decisions(&review)?;
        let action = |name: &str| rows[name].0;
        assert_eq!(action("link"), Action::Replace);
        assert_eq!(action("busy"), Action::Conflict);
        for name in ["sock", "only", "extra", "extra/sub", "extra/sub/excluded"] {
            assert_eq!(action(name), Action::Protect, "{name}");
        }
        assert_eq!(action("extra/remove"), Action::Delete);
        assert!(!rows.contains_key("sock/nested"));
        assert_eq!(review.summary().deletions, 1);
        let skipped: Vec<_> = review.skipped().collect::<io::Result<_>>()?;
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].path, Path::new("sock"));
        assert_eq!(skipped[0].kind, "Unix socket");
        // Without Mirror, an extra folder is not even opened.
        p.request.mode = Mode::Update;
        assert!(!decisions(&p.compare()?)?.contains_key("extra/remove"));
        Ok(())
    })
}

#[test]
fn a_folder_cannot_be_synced_with_itself_or_its_contents() -> io::Result<()> {
    let p = Pair::local()?;
    p.source(&[("child/", "")])?;
    symlink(p.src(""), p.dst("alias"))?;
    for target in [p.src(""), p.src("child"), p.dst("alias")] {
        let request = Request::new(p.src(""), target, Scope::All);
        assert!(request.compare(&Cancellation::default()).is_err());
    }
    p.compare().map(drop)
}

/// PairSync and older versions of Whisk kept unfinished jobs like this.
#[test]
fn an_older_unfinished_job_is_never_deleted_or_synced() -> io::Result<()> {
    everywhere(|p| {
        let job = "extra/.whisk-transaction";
        p.source(&[("file", "data")])?;
        p.destination(&[("extra/.whisk-transaction/receipt", "inspect")])?;
        p.request.mode = Mode::Mirror;
        if let Ok(review) = p.compare() {
            let _ = p.apply(review);
        }
        assert_eq!(fs::read(p.dst(job).join("receipt"))?, b"inspect");
        p.request.destination = p.dst(job);
        assert!(p.compare().is_err());
        Ok(())
    })
}

#[test]
fn a_long_review_has_stable_pages_in_order() -> io::Result<()> {
    everywhere(|p| {
        let mut expected = Vec::new();
        for i in 0..32 {
            let name = format!("dir-{i:02}/child/entry");
            both(p, &name, "", "")?;
            expected.push(format!("dir-{i:02}"));
        }
        for i in 0..32 {
            expected.push(format!("dir-{i:02}/child"));
            expected.push(format!("dir-{i:02}/child/entry"));
        }
        for i in 0..1200 {
            let name = format!("z-{i:04}");
            fs::write(p.src(&name), b"")?;
            expected.insert(32 + i, name);
        }
        let review = p.compare()?;
        assert_eq!(review.len(), expected.len());
        let rows: io::Result<Vec<_>> = review.rows().collect();
        let rows = rows?;
        let paths: Vec<_> = rows.iter().map(|r| r.path.to_str().unwrap()).collect();
        assert_eq!(paths, expected);
        assert_eq!(review.page(1000, 1024)?, rows[1000..]);
        assert_eq!(review.page(rows.len(), 10)?, []);
        Ok(())
    })
}

#[test]
fn an_invalid_host_or_login_is_refused_before_connecting() {
    let mut peer = endpoint(Direction::Pull);
    let request = Request::new("/source", "/target", Scope::All);
    for (host, control) in [
        ("-oBad", None),
        ("mac.local", Some("/missing")),
        ("127.0.0.1", Some("relative")),
    ] {
        peer.host = host.into();
        peer.control = control.map(Into::into);
        let cancel = Cancellation::default();
        assert!(transfer::compare(&request, Some(&peer), &cancel).is_err());
    }
}

/// Folders beside more files than fit in one listing have to update like any other.
#[test]
fn folders_inside_a_huge_folder_are_compared() -> io::Result<()> {
    everywhere(|p| {
        for i in 0..33_000 {
            fs::File::create(p.src(&format!("file-{i:05}")))?;
        }
        p.source(&[("a/deep/file", "new"), ("zz/deep/file", "new")])?;
        p.sync()?;
        p.source(&[("a/deep/file", "newer"), ("zz/deep/file", "newer")])?;
        let outcome = p.sync()?;
        assert_eq!(
            (outcome.bytes, skips(&outcome)),
            (10, vec![]),
            "{}",
            p.name()
        );
        assert_eq!(fs::read(p.dst("zz/deep/file"))?, b"newer");
        p.settled()
    })
}
