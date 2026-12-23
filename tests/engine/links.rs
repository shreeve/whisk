//! Names that share one file at the source also share one in the copy.
use super::*;
use std::os::unix::fs::MetadataExt;

fn inode(path: PathBuf) -> io::Result<u64> {
    Ok(fs::metadata(path)?.ino())
}

#[test]
fn a_changed_group_stays_together() -> io::Result<()> {
    everywhere(|p| {
        for (root, text) in [(p.src(""), "new contents"), (p.dst(""), "old")] {
            Pair::fill(&root, &[("a", text), ("sub/", "")])?;
            fs::hard_link(root.join("a"), root.join("sub/b"))?;
            fs::hard_link(root.join("a"), root.join("sub/c"))?;
        }
        assert_eq!(p.sync()?.bytes, 12);
        let shared = inode(p.dst("a"))?;
        for name in ["a", "sub/b", "sub/c"] {
            assert_eq!(inode(p.dst(name))?, shared, "{}", p.name());
            assert_eq!(fs::read(p.dst(name))?, b"new contents");
        }
        p.settled()
    })
}

#[test]
fn new_details_keep_a_group_and_its_file() -> io::Result<()> {
    everywhere(|p| {
        p.request.quick_mode = false;
        for root in [p.src(""), p.dst("")] {
            Pair::fill(&root, &[("a", "shared")])?;
            fs::hard_link(root.join("a"), root.join("b"))?;
        }
        mode(&p.src("a"), 0o640)?;
        let before = inode(p.dst("a"))?;
        let outcome = p.sync()?;
        assert_eq!((outcome.items, outcome.bytes), (2, 0), "{outcome:?}");
        for name in ["a", "b"] {
            let m = fs::metadata(p.dst(name))?;
            assert_eq!((m.ino(), m.mode() & 0o777), (before, 0o640), "{}", p.name());
        }
        p.settled()
    })
}

/// Splitting such a group would make it a conflict in the next sync.
#[test]
fn a_group_edited_after_the_review_stays_together() -> io::Result<()> {
    everywhere(|p| {
        p.request.quick_mode = false;
        for root in [p.src(""), p.dst("")] {
            Pair::fill(&root, &[("a", "shared")])?;
            fs::hard_link(root.join("a"), root.join("b"))?;
        }
        age(&p.src("a"))?;
        let review = p.compare()?;
        assert_eq!(review.summary().bytes_to_copy, 0);
        fs::write(p.src("a"), b"edited since")?;
        assert_eq!(skips(&p.apply(review)?), []);
        assert_eq!(fs::read(p.dst("b"))?, b"edited since");
        assert_eq!(inode(p.dst("a"))?, inode(p.dst("b"))?, "{}", p.name());
        p.settled()
    })
}

#[test]
fn names_that_part_after_the_review_get_their_own_contents() -> io::Result<()> {
    everywhere(|p| {
        p.source(&[("a", "shared")])?;
        fs::hard_link(p.src("a"), p.src("b"))?;
        fs::hard_link(p.src("a"), p.src("c"))?;
        let review = p.compare()?;
        fs::remove_file(p.src("b"))?;
        p.source(&[("b", "its own")])?;
        assert_eq!(skips(&p.apply(review)?), []);
        assert_eq!(fs::read(p.dst("a"))?, b"shared");
        assert_eq!(fs::read(p.dst("b"))?, b"its own");
        assert_eq!(inode(p.dst("a"))?, inode(p.dst("c"))?, "{}", p.name());
        p.settled()
    })
}

#[test]
fn the_first_name_can_vanish() -> io::Result<()> {
    everywhere(|p| {
        p.source(&[("a", "shared")])?;
        fs::hard_link(p.src("a"), p.src("b"))?;
        fs::hard_link(p.src("a"), p.src("c"))?;
        let review = p.compare()?;
        fs::remove_file(p.src("a"))?;
        assert_eq!(skips(&p.apply(review)?), [("a", GONE)]);
        assert_eq!(fs::read(p.dst("c"))?, b"shared");
        assert_eq!(inode(p.dst("b"))?, inode(p.dst("c"))?, "{}", p.name());
        p.settled()
    })
}

#[test]
fn names_outside_the_selection_are_left_alone() -> io::Result<()> {
    for paired in [false, true] {
        everywhere(|p| {
            p.select(&["tree"]);
            p.source(&[("tree/item", "data")])?;
            fs::hard_link(p.src("tree/item"), p.src("outside"))?;
            if paired {
                fs::hard_link(p.src("tree/item"), p.src("tree/other"))?;
            }
            p.sync()?;
            p.settled()?;
            p.source(&[("tree/item", "edited")])?;
            p.sync()?;
            assert_eq!(fs::read(p.dst("tree/item"))?, b"edited");
            let names = 1 + u64::from(paired);
            assert_eq!(fs::metadata(p.dst("tree/item"))?.nlink(), names);
            assert!(!p.dst("outside").exists());
            // Another name in the copy never changes without being shown.
            fs::hard_link(p.dst("tree/item"), p.dst("outside"))?;
            p.source(&[("tree/item", "again")])?;
            p.sync()?;
            assert_eq!(fs::read(p.dst("tree/item"))?, b"again");
            assert_eq!(fs::read(p.dst("outside"))?, b"edited");
            fs::hard_link(p.dst("tree/item"), p.dst("mine"))?;
            mode(&p.src("tree/item"), 0o600)?;
            p.sync()?;
            let bits = |name| fs::metadata(p.dst(name)).map(|m| m.mode() & 0o777);
            assert_eq!((bits("tree/item")?, bits("mine")?), (0o600, 0o644));
            assert_eq!(fs::metadata(p.dst("tree/item"))?.nlink(), names);
            p.settled()
        })?;
    }
    Ok(())
}

/// One more name for a file that is already in the copy.
#[test]
fn a_new_name_shares_the_matching_file() -> io::Result<()> {
    everywhere(|p| {
        p.source(&[("m", "shared")])?;
        p.sync()?;
        let first = inode(p.dst("m"))?;
        fs::hard_link(p.src("m"), p.src("a"))?;
        fs::hard_link(p.src("m"), p.src("z"))?;
        let outcome = p.sync()?;
        assert_eq!(
            (outcome.bytes, skips(&outcome)),
            (0, vec![]),
            "{}",
            p.name()
        );
        assert_eq!((inode(p.dst("a"))?, inode(p.dst("z"))?), (first, first));
        p.settled()?;
        // Not if that file has changed since it was compared.
        fs::hard_link(p.src("m"), p.src("late"))?;
        let review = p.compare()?;
        fs::write(p.dst("m"), b"my own work")?;
        p.apply(review)?;
        assert_eq!(fs::read(p.dst("late"))?, b"shared", "{}", p.name());
        assert_eq!(fs::read(p.dst("m"))?, b"my own work");
        Ok(())
    })
}

/// Another tool may have copied every name on its own.
#[test]
fn separate_copies_of_one_file_are_no_conflict() -> io::Result<()> {
    everywhere(|p| {
        p.source(&[("a", "shared")])?;
        fs::hard_link(p.src("a"), p.src("b"))?;
        fs::hard_link(p.src("a"), p.src("c"))?;
        p.destination(&[("a", "shared"), ("b", "shared"), ("c", "older")])?;
        p.request.quick_mode = false;
        assert_eq!(skips(&p.sync()?), []);
        for name in ["a", "b", "c"] {
            assert_eq!(fs::read(p.dst(name))?, b"shared", "{}", p.name());
        }
        p.settled()
    })
}

/// Everything matches, except that two files share one in the copy. An edit of
/// one name there would change the other.
#[test]
fn equal_files_joined_only_in_the_copy_come_apart() -> io::Result<()> {
    everywhere(|p| {
        for quick in [true, false] {
            p.request.quick_mode = quick;
            p.source(&[("a", "equal"), ("b", "equal"), ("c", "equal")])?;
            fs::remove_file(p.src("c"))?;
            fs::hard_link(p.src("a"), p.src("c"))?;
            let _ = fs::remove_file(p.dst("a"));
            p.destination(&[("a", "equal")])?;
            for name in ["b", "c"] {
                let _ = fs::remove_file(p.dst(name));
                fs::hard_link(p.dst("a"), p.dst(name))?;
            }
            for path in [p.src("a"), p.src("b"), p.dst("a")] {
                age(&path)?;
            }
            let review = p.compare()?;
            let changes = decisions(&review)?
                .values()
                .filter(|(action, _)| *action == Action::Replace)
                .count();
            assert_eq!(changes, 1, "{}", p.name());
            p.apply(review)?;
            assert_ne!(inode(p.dst("a"))?, inode(p.dst("b"))?, "{}", p.name());
            assert_eq!(inode(p.dst("a"))?, inode(p.dst("c"))?, "{}", p.name());
            p.settled()?;
        }
        Ok(())
    })
}

/// Two files at the source, one with both names in the copy.
#[test]
fn names_joined_only_in_the_copy_come_apart() -> io::Result<()> {
    everywhere(|p| {
        p.request.quick_mode = false;
        p.source(&[("a", "equal"), ("b", "equal")])?;
        p.destination(&[("a", "equal")])?;
        fs::hard_link(p.dst("a"), p.dst("b"))?;
        mode(&p.src("a"), 0o600)?;
        age(&p.src("b"))?;
        p.sync()?;
        assert_ne!(inode(p.dst("a"))?, inode(p.dst("b"))?, "{}", p.name());
        p.settled()
    })
}
