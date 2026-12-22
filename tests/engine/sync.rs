//! Copy and sync when nothing else changes.
use super::*;
use std::os::unix::fs::{symlink, FileExt, MetadataExt};

fn same_details(p: &Pair, name: &str) -> io::Result<()> {
    let (a, b) = (fs::metadata(p.src(name))?, fs::metadata(p.dst(name))?);
    let details = |m: &fs::Metadata| (m.mode(), m.mtime(), m.mtime_nsec());
    assert_eq!(details(&a), details(&b), "{} {name}", p.name());
    Ok(())
}

#[test]
fn mirror_makes_the_destination_match() -> io::Result<()> {
    for verify in [false, true] {
        everywhere(|p| {
            p.request.mode = Mode::Mirror;
            p.request.verify_content = verify;
            let big: Vec<u8> = (0..(9 << 20) + 77_u32).map(|i| (i >> 7) as u8).collect();
            p.source(&[
                ("new/deep/empty/", ""),
                ("new/none", ""),
                ("same/replace", "new contents"),
                ("same/date", "equal"),
                ("same/first", "linked"),
            ])?;
            p.destination(&[
                ("same/replace", "old"),
                ("same/date", "equal"),
                ("was-a-link", "a file"),
                ("extra/deep/file", "extra"),
                ("extra/.hidden", "extra"),
            ])?;
            fs::write(p.src("new/deep/file"), &big)?;
            fs::write(p.src("new/deep/middle"), &big[..3 << 20])?;
            mode(&p.src("new/deep/file"), 0o640)?;
            symlink("../dangling//target", p.src("new/link"))?;
            symlink("missing", p.src("was-a-link"))?;
            fs::hard_link(p.src("same/first"), p.src("same/second"))?;
            for i in 0..300 {
                fs::write(p.src(&format!("new/deep/{i:03}")), format!("small {i}"))?;
            }
            mode(&p.src("new/deep"), 0o750)?;
            for name in ["same/date", "new/deep", "same"] {
                age(&p.src(name))?;
            }
            let review = p.compare()?;
            let (bytes, deletions) = (review.summary().bytes_to_copy, review.summary().deletions);
            assert_eq!(deletions, 4);
            let outcome = p.apply(review)?;
            assert_eq!(skips(&outcome), []);
            assert_eq!(outcome.bytes, bytes - 6, "a second name copies no data");
            assert!(fs::read(p.dst("new/deep/file"))? == big);
            assert!(fs::read(p.dst("new/deep/middle"))? == big[..3 << 20]);
            assert_eq!(fs::read(p.dst("new/deep/299"))?, b"small 299");
            assert_eq!(fs::read(p.dst("same/replace"))?, b"new contents");
            let target = |name| fs::read_link(p.dst(name));
            assert_eq!(target("new/link")?.as_os_str(), "../dangling//target");
            assert_eq!(target("was-a-link")?, Path::new("missing"));
            let inode = |name| fs::metadata(p.dst(name)).map(|m| m.ino());
            assert_eq!(inode("same/first")?, inode("same/second")?);
            for name in [
                "new/deep/file",
                "new/deep",
                "new/deep/empty",
                "same",
                "same/date",
            ] {
                same_details(p, name)?;
            }
            assert!(!p.dst("extra").exists());
            p.settled()
        })?;
    }
    Ok(())
}

#[test]
fn update_keeps_extras_and_copies_no_matching_data() -> io::Result<()> {
    everywhere(|p| {
        p.request.quick_mode = false;
        p.source(&[
            ("folder/same", "unchanged"),
            ("folder/current", "new"),
            ("folder/add", "add"),
        ])?;
        p.destination(&[
            ("folder/same", "unchanged"),
            ("folder/current", "old"),
            ("extra", "keep"),
        ])?;
        mode(&p.src("folder/same"), 0o640)?;
        let inode = fs::metadata(p.dst("folder/same"))?.ino();
        let outcome = p.sync()?;
        assert_eq!((outcome.items, outcome.bytes), (4, 6), "{}", p.name());
        assert_eq!(fs::read(p.dst("extra"))?, b"keep");
        assert_eq!(fs::metadata(p.dst("folder/same"))?.ino(), inode);
        same_details(p, "folder/same")?;
        same_details(p, "folder")?;
        p.settled()
    })
}

#[test]
fn copy_brings_whole_folders_and_leaves_existing_names_alone() -> io::Result<()> {
    for verify in [false, true] {
        everywhere(|p| {
            p.request.verify_content = verify;
            // Folders that a Mac can clone whole, beside ones that need care.
            p.source(&[
                ("tree/plain/inner/empty/", ""),
                ("tree/plain/a", "alpha"),
                ("tree/linked/one", "shared"),
                ("tree/special/beside", "beside"),
                ("tree/wide/", ""),
                ("loose", "loose"),
                ("taken/new", "new"),
            ])?;
            p.destination(&[("taken/", "")])?;
            fs::write(p.src("tree/plain/inner/big"), vec![3; 5_000_000])?;
            symlink("missing/target", p.src("tree/plain/inner/link"))?;
            fs::hard_link(p.src("tree/linked/one"), p.src("tree/wide/two"))?;
            run("mkfifo", &[], &p.src("tree/special/pipe"))?;
            for i in 0..300 {
                fs::write(p.src(&format!("tree/wide/{i:03}")), format!("{i}"))?;
            }
            mode(&p.src("tree/plain/a"), 0o640)?;
            #[cfg(target_os = "macos")]
            for name in ["tree/plain/inner", "tree/special/beside"] {
                run("/bin/chmod", &["+a", "everyone deny delete"], &p.src(name))?;
            }
            for name in [
                "tree/plain/inner/empty",
                "tree/plain/inner",
                "tree/plain",
                "tree",
            ] {
                age(&p.src(name))?;
            }
            let outcome = p.copy(&["tree", "loose", "taken", "nowhere"])?;
            let left = [
                ("nowhere", GONE),
                ("taken", TAKEN),
                ("tree/special/pipe", "named pipe"),
            ];
            assert_eq!(skips(&outcome), left, "{}", p.name());
            // Seven folders, 300 numbered files, and seven others.
            assert_eq!(outcome.items, 314);
            assert!(!p.dst("taken/new").exists());
            assert!(fs::read(p.dst("tree/plain/inner/big"))? == vec![3; 5_000_000]);
            let inode = |name| fs::metadata(p.dst(name)).map(|m| m.ino());
            assert_eq!(inode("tree/linked/one")?, inode("tree/wide/two")?);
            // A full comparison agrees on everything.
            fs::remove_dir_all(p.src("taken"))?;
            p.request.scope = Scope::All;
            p.request.mode = Mode::Update;
            p.request.quick_mode = false;
            p.settled()
        })?;
    }
    Ok(())
}

#[test]
fn empty_ranges_stay_empty() -> io::Result<()> {
    // APFS joins ranges that are closer than about 33 MB.
    const GAP: u64 = 40 << 20;
    for verify in [false, true] {
        everywhere(|p| {
            p.request.verify_content = verify;
            let file = fs::File::create(p.src("sparse"))?;
            file.set_len(3 * GAP)?;
            file.write_all_at(b"first", GAP)?;
            file.write_all_at(b"second", 2 * GAP)?;
            fs::File::create(p.src("empty"))?.set_len(GAP)?;
            drop(file);
            assert_eq!(p.copy(&["sparse", "empty"])?.bytes, 4 * GAP);
            for name in ["sparse", "empty"] {
                assert!(fs::read(p.src(name))? == fs::read(p.dst(name))?);
                assert!(
                    fs::metadata(p.dst(name))?.blocks() * 512 < GAP / 2,
                    "{}",
                    p.name()
                );
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn deleting_needs_agreement_to_the_exact_number() -> io::Result<()> {
    everywhere(|p| {
        p.request.mode = Mode::Mirror;
        p.request.excluded.push("preserve".into());
        p.source(&[("new", "new")])?;
        p.destination(&[
            ("old/sub/data", "remove"),
            ("partly/preserve", "keep"),
            ("partly/extra", "remove"),
        ])?;
        symlink(p.src(""), p.dst("old/link"))?;
        let consent = |deletions| Consent {
            deletions,
            confirm_empty: false,
        };
        for wrong in [0, 4, 6] {
            assert!(p.compare()?.apply(&p.request, consent(wrong)).is_err());
            assert!(p.dst("old/sub/data").exists());
        }
        let outcome = p.compare()?.apply(&p.request, consent(5))?;
        assert_eq!((outcome.items, outcome.skipped.len()), (6, 0));
        assert!(!p.dst("old").exists() && !p.dst("partly/extra").exists());
        assert_eq!(fs::read(p.dst("partly/preserve"))?, b"keep");
        assert_eq!(fs::read(p.src("new"))?, b"new");
        p.settled()
    })
}

#[test]
fn an_empty_source_needs_its_own_agreement() -> io::Result<()> {
    for source in ["nothing", "excluded", "special"] {
        everywhere(|p| {
            p.request.mode = Mode::Mirror;
            p.destination(&[("extra", "keep")])?;
            match source {
                "excluded" => {
                    p.source(&[("private", "excluded")])?;
                    p.request.excluded.push("private".into());
                }
                "special" => run("mkfifo", &[], &p.src("pipe"))?,
                _ => {}
            }
            let mut consent = Consent {
                deletions: 1,
                confirm_empty: false,
            };
            let review = p.compare()?;
            assert!(review.summary().empty_source, "{source}");
            assert!(review.apply(&p.request, consent).is_err());
            assert_eq!(fs::read(p.dst("extra"))?, b"keep");
            consent.confirm_empty = true;
            p.compare()?.apply(&p.request, consent)?;
            assert!(!p.dst("extra").exists());
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn conflicts_block_a_sync_until_they_are_left_out() -> io::Result<()> {
    everywhere(|p| {
        p.request.mode = Mode::Mirror;
        p.source(&[("incoming", "new"), ("blocked", "source")])?;
        fs::hard_link(p.src("blocked"), p.src("alias"))?;
        p.destination(&[("blocked/sub/child", "keep"), ("extra/remove", "remove")])?;
        fs::hard_link(p.dst("blocked/sub/child"), p.dst("extra/link"))?;
        let consent = Consent {
            deletions: 3,
            confirm_empty: false,
        };
        assert_eq!(p.compare()?.summary().conflicts, 1);
        assert!(p.compare()?.apply(&p.request, consent).is_err());
        assert!(p.compare()?.skip_conflicts(&p.request, 2).is_err());
        let mut other = p.request.clone();
        other.quick_mode = false;
        assert!(p.compare()?.skip_conflicts(&other, 1).is_err());
        let review = p.compare()?.skip_conflicts(&p.request, 1)?;
        let s = review.summary();
        assert_eq!((s.conflicts, s.skipped_conflicts, s.deletions), (0, 1, 3));
        assert_eq!(s.bytes_to_copy, 9);
        assert!(!decisions(&review)?.contains_key("blocked/sub"));
        let outcome = review.apply(&p.request, consent)?;
        assert_eq!(skips(&outcome), [("blocked", "conflict")], "{}", p.name());
        assert_eq!(outcome.items, 5);
        assert_eq!(fs::read(p.dst("incoming"))?, b"new");
        assert_eq!(fs::read(p.dst("alias"))?, b"source");
        assert!(!p.dst("extra").exists());
        assert_eq!(fs::read(p.dst("blocked/sub/child"))?, b"keep");
        p.tidy()
    })
}

#[test]
fn only_conflicts_left_at_the_source_count_as_empty() -> io::Result<()> {
    everywhere(|p| {
        p.request.mode = Mode::Mirror;
        p.source(&[("blocked", "source")])?;
        p.destination(&[("blocked/", ""), ("remove", "extra")])?;
        let review = p.compare()?.skip_conflicts(&p.request, 1)?;
        assert!(review.summary().empty_source);
        let consent = Consent {
            deletions: 1,
            confirm_empty: false,
        };
        assert!(review.apply(&p.request, consent).is_err());
        assert_eq!(fs::read(p.dst("remove"))?, b"extra");
        Ok(())
    })
}

#[test]
fn a_review_answers_only_its_own_request() -> io::Result<()> {
    everywhere(|p| {
        p.source(&[("file", "data")])?;
        let review = p.compare()?;
        let mut other = p.request.clone();
        other.mode = Mode::Mirror;
        assert!(review.apply(&other, Consent::default()).is_err());
        assert!(!p.dst("file").exists());
        // Copy never replaces anything, so it has nothing to agree to.
        p.request.mode = Mode::Copy;
        let review = p.compare()?;
        assert!(review.apply(&p.request, Consent::default()).is_err());
        assert!(!p.dst("file").exists());
        Ok(())
    })
}
