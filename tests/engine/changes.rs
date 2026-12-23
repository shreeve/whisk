//! Files keep changing while Whisk works. It takes them as they are, moves
//! past what is gone, and never replaces or deletes what it did not show.
use super::*;
use std::os::unix::fs::symlink;

#[test]
fn a_changed_source_is_copied_as_it_is_now() -> io::Result<()> {
    everywhere(|p| {
        for name in [
            "edited",
            "date",
            "gone",
            "taken",
            "z-last",
            "folder/child",
            "lost/file",
        ] {
            p.source(&[(name, "first")])?;
        }
        let big = vec![7; 20 << 20];
        for name in ["shrinks", "now-empty"] {
            fs::write(p.src(name), &big)?;
        }
        p.destination(&[("date", "first")])?;
        age(&p.dst("date"))?;
        let review = p.compare()?;
        p.source(&[
            ("edited", "second, longer"),
            ("date", "later"),
            ("folder/later", "new"),
            ("now-empty", ""),
        ])?;
        fs::OpenOptions::new()
            .write(true)
            .open(p.src("shrinks"))?
            .set_len(5 << 20)?;
        fs::remove_file(p.src("gone"))?;
        fs::remove_dir_all(p.src("lost"))?;
        p.destination(&[("taken", "someone else's")])?;
        let outcome = p.apply(review)?;
        let left = skips(&outcome);
        for expected in [("gone", GONE), ("lost", GONE), ("taken", CHANGED)] {
            assert!(left.contains(&expected), "{}: {left:?}", p.name());
        }
        assert!(left
            .iter()
            .all(|(path, _)| { ["gone", "lost", "lost/file", "taken"].contains(path) }));
        assert_eq!(fs::read(p.dst("edited"))?, b"second, longer");
        assert_eq!(fs::read(p.dst("date"))?, b"later");
        assert_eq!(fs::read(p.dst("z-last"))?, b"first");
        assert_eq!(fs::read(p.dst("now-empty"))?, b"");
        assert!(fs::read(p.dst("shrinks"))? == big[..5 << 20]);
        assert_eq!(fs::read(p.dst("taken"))?, b"someone else's");
        assert!(!p.dst("lost").exists());
        // The next sync picks up the rest.
        assert_eq!(skips(&p.sync()?), []);
        assert_eq!(fs::read(p.dst("folder/later"))?, b"new");
        p.settled()
    })
}

#[test]
fn a_changed_copy_is_never_replaced() -> io::Result<()> {
    everywhere(|p| {
        p.request.quick_mode = false;
        p.source(&[("add", "add"), ("replace", "replace"), ("tags", "equal")])?;
        p.destination(&[("replace", "old"), ("tags", "equal"), ("swapped", "old")])?;
        symlink("elsewhere", p.src("swapped"))?;
        mode(&p.src("tags"), 0o640)?;
        let review = p.compare()?;
        p.destination(&[
            ("replace", "new work"),
            ("tags", "other"),
            ("swapped", "work"),
        ])?;
        let outcome = p.apply(review)?;
        let left = ["replace", "swapped", "tags"].map(|name| (name, CHANGED));
        assert_eq!(skips(&outcome), left, "{}", p.name());
        assert_eq!(fs::read(p.dst("add"))?, b"add");
        assert_eq!(fs::read(p.dst("replace"))?, b"new work");
        assert_eq!(fs::read(p.dst("swapped"))?, b"work");
        assert_eq!(fs::read(p.dst("tags"))?, b"other");
        p.tidy()
    })
}

/// The size and the date can both survive an edit. The change time does not.
#[test]
fn an_edit_that_keeps_size_and_date_is_still_an_edit() -> io::Result<()> {
    everywhere(|p| {
        p.request.mode = Mode::Mirror;
        p.request.quick_mode = false;
        p.source(&[("replace", "longer"), ("tags", "same")])?;
        mode(&p.src("tags"), 0o640)?;
        let names = ["extra", "replace", "tags"];
        for name in names {
            p.destination(&[(name, "same")])?;
            age(&p.dst(name))?;
        }
        let review = p.compare()?;
        assert_eq!(review.summary().deletions, 1);
        for name in names {
            p.destination(&[(name, "edit")])?;
            age(&p.dst(name))?;
        }
        let outcome = p.apply(review)?;
        for name in names {
            assert_eq!(fs::read(p.dst(name))?, b"edit", "{}: {name}", p.name());
        }
        // The two failed changes also keep the extra.
        let left = [("extra", KEPT), ("replace", CHANGED), ("tags", CHANGED)];
        assert_eq!(skips(&outcome), left);
        // On its own, it is noticed as well.
        for name in ["replace", "tags"] {
            fs::remove_file(p.dst(name))?;
        }
        p.request.mode = Mode::Update;
        p.sync()?;
        p.request.mode = Mode::Mirror;
        let review = p.compare()?;
        p.destination(&[("extra", "late")])?;
        age(&p.dst("extra"))?;
        assert_eq!(skips(&p.apply(review)?), [("extra", CHANGED)]);
        assert_eq!(fs::read(p.dst("extra"))?, b"late");
        Ok(())
    })
}

#[test]
fn a_folder_that_appears_after_the_review_is_left_alone() -> io::Result<()> {
    everywhere(|p| {
        p.source(&[("new/inside", "ours"), ("z", "copied")])?;
        let review = p.compare()?;
        p.destination(&[("new/theirs", "theirs")])?;
        mode(&p.dst("new"), 0o700)?;
        let outcome = p.apply(review)?;
        assert_eq!(skips(&outcome), [("new", CHANGED)], "{}", p.name());
        assert!(!p.dst("new/inside").exists());
        assert_eq!(
            fs::metadata(p.dst("new"))?.permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(fs::read(p.dst("z"))?, b"copied");
        // The next sync shows the folder as it is, and fills it.
        p.sync()?;
        assert_eq!(fs::read(p.dst("new/inside"))?, b"ours");
        assert_eq!(fs::read(p.dst("new/theirs"))?, b"theirs");
        p.settled()
    })
}

/// An item can move at the source to a place that cannot be read. Then the
/// extra is its only copy.
#[test]
fn extras_stay_while_something_else_cannot_be_copied() -> io::Result<()> {
    everywhere(|p| {
        p.request.mode = Mode::Mirror;
        p.source(&[("new/photo", "photo"), ("same", "same")])?;
        p.destination(&[("old/photo", "photo"), ("same", "same")])?;
        // Known in advance, so the review does not offer to delete anything.
        mode(&p.src("new"), 0o000)?;
        let review = p.compare()?;
        assert_eq!((review.summary().deletions, review.summary().kept), (0, 2));
        assert_eq!(decisions(&review)?["old/photo"].0, Action::Keep);
        p.apply(review)?;
        assert_eq!(fs::read(p.dst("old/photo"))?, b"photo", "{}", p.name());
        mode(&p.src("new"), 0o755)?;
        // Found out only while copying.
        fs::remove_dir_all(p.dst("new")).or(Ok::<_, io::Error>(()))?;
        let review = p.compare()?;
        assert_eq!((review.summary().deletions, review.summary().kept), (2, 0));
        mode(&p.src("new/photo"), 0o000)?;
        let outcome = p.apply(review)?;
        let left = [("new/photo", DENIED), ("old", KEPT), ("old/photo", KEPT)];
        assert_eq!(skips(&outcome), left, "{}", p.name());
        assert_eq!(fs::read(p.dst("old/photo"))?, b"photo");
        // Once everything can be copied, the extras go.
        mode(&p.src("new/photo"), 0o644)?;
        assert_eq!(skips(&p.sync()?), []);
        assert!(!p.dst("old").exists());
        p.settled()
    })
}

#[test]
fn only_reviewed_items_that_are_still_extra_are_deleted() -> io::Result<()> {
    everywhere(|p| {
        p.request.mode = Mode::Mirror;
        p.source(&[("keep", "keep")])?;
        for name in ["a-extra", "b-edited", "c-returned", "folder/old", "gone"] {
            p.destination(&[(name, "extra")])?;
        }
        let review = p.compare()?;
        assert_eq!(review.summary().deletions, 6);
        p.destination(&[
            ("b-edited", "new work here"),
            ("folder/unseen", "not reviewed"),
        ])?;
        p.source(&[("c-returned", "back")])?;
        fs::remove_file(p.dst("gone"))?;
        let outcome = p.apply(review)?;
        let left = ["b-edited", "c-returned", "folder"].map(|name| (name, CHANGED));
        assert_eq!(skips(&outcome), left, "{}", p.name());
        assert!(!p.dst("a-extra").exists() && !p.dst("folder/old").exists());
        assert_eq!(fs::read(p.dst("b-edited"))?, b"new work here");
        assert_eq!(fs::read(p.dst("folder/unseen"))?, b"not reviewed");
        Ok(())
    })
}

/// If the source folder can no longer be read, an extra may not be one.
#[test]
fn an_extra_is_kept_when_the_source_cannot_tell() -> io::Result<()> {
    everywhere(|p| {
        p.request.mode = Mode::Mirror;
        p.source(&[("folder/file", "data")])?;
        p.destination(&[("folder/file", "data"), ("folder/extra", "extra")])?;
        let review = p.compare()?;
        assert_eq!(review.summary().deletions, 1);
        mode(&p.src("folder"), 0o000)?;
        let outcome = p.apply(review);
        mode(&p.src("folder"), 0o755)?;
        let outcome = outcome?;
        let why = skips(&outcome).into_iter().find(|s| s.0 == "folder/extra");
        assert!(
            why.is_some_and(|(_, why)| [DENIED, KEPT].contains(&why)),
            "{outcome:?}"
        );
        assert_eq!(fs::read(p.dst("folder/extra"))?, b"extra");
        Ok(())
    })
}

#[test]
fn a_missing_source_never_looks_empty() -> io::Result<()> {
    everywhere(|p| {
        p.request.mode = Mode::Mirror;
        p.source(&[("keep", "keep")])?;
        p.destination(&[("extra", "extra")])?;
        let review = p.compare()?;
        let unplugged = p.src("").with_file_name("unplugged");
        fs::rename(p.src(""), &unplugged)?;
        let error = p.apply(review).unwrap_err().to_string();
        assert!(error.contains("no longer there"), "{error}");
        assert_eq!(fs::read(p.dst("extra"))?, b"extra");
        // Another folder with the same name is not the reviewed one either.
        fs::rename(&unplugged, p.src(""))?;
        let review = p.compare()?;
        fs::rename(p.src(""), &unplugged)?;
        fs::create_dir(p.src(""))?;
        assert!(p.apply(review).is_err());
        assert_eq!(fs::read(p.dst("extra"))?, b"extra");
        Ok(())
    })
}

#[test]
fn a_folder_swapped_for_a_link_leads_nowhere() -> io::Result<()> {
    everywhere(|p| {
        let outside = p.src("").with_file_name("outside");
        fs::create_dir(&outside)?;
        p.source(&[("inner/file", "data")])?;
        p.destination(&[("inner/", "")])?;
        let review = p.compare()?;
        fs::remove_dir(p.dst("inner"))?;
        symlink(&outside, p.dst("inner"))?;
        let outcome = p.apply(review)?;
        assert!(skips(&outcome).iter().any(|s| s.0 == "inner/file"));
        assert_eq!(fs::read_dir(&outside)?.count(), 0);

        fs::remove_file(p.dst("inner"))?;
        let review = p.compare()?;
        fs::write(outside.join("file"), b"private")?;
        fs::rename(p.src("inner"), p.src("moved"))?;
        symlink(&outside, p.src("inner"))?;
        let outcome = p.apply(review)?;
        assert!(skips(&outcome).iter().any(|s| s.0.starts_with("inner")));
        assert!(!p.dst("inner/file").exists());
        Ok(())
    })
}

#[test]
fn a_review_names_an_unreadable_folder_even_if_the_rest_matches() -> io::Result<()> {
    everywhere(|p| {
        p.source(&[("locked/inside", "hidden"), ("z", "same")])?;
        p.sync()?;
        let locked = [p.src("locked"), p.dst("locked")];
        mode(&locked[0], 0o000)?;
        // Between computers, only a clearly newer copy is trusted.
        std::thread::sleep(std::time::Duration::from_millis(1500));
        mode(&locked[1], 0o000)?;
        let review = p.compare()?;
        let same = |row: &(Action, Reason)| row.0 == Action::Skip;
        assert!(decisions(&review)?.values().all(same), "{}", p.name());
        assert_eq!(review.summary().attention, 1);
        let skipped = review.skipped().collect::<io::Result<Vec<_>>>()?;
        assert_eq!(skipped.len(), review.summary().skipped);
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].path, Path::new("locked"));
        assert_eq!(skipped[0].kind, DENIED);
        locked.iter().try_for_each(|path| mode(path, 0o700))
    })
}

#[test]
fn unreadable_items_are_listed_and_the_rest_is_copied() -> io::Result<()> {
    everywhere(|p| {
        p.source(&[
            ("tree/locked/inside", "hidden"),
            ("tree/secret", "x"),
            ("tree/z", "copied"),
        ])?;
        mode(&p.src("tree/locked"), 0o000)?;
        mode(&p.src("tree/secret"), 0o000)?;
        let outcome = p.copy(&["tree"])?;
        let left = [("tree/locked", DENIED), ("tree/secret", DENIED)];
        assert_eq!(skips(&outcome), left, "{}", p.name());
        assert_eq!(fs::read(p.dst("tree/z"))?, b"copied");
        // What cannot be read at the source is not extra in the copy.
        p.destination(&[("tree/locked/kept", "kept")])?;
        p.request.scope = Scope::All;
        p.request.mode = Mode::Mirror;
        let review = p.compare()?;
        assert_eq!(review.summary().deletions, 0);
        let outcome = p.apply(review)?;
        assert!(
            skips(&outcome).contains(&("tree/locked", DENIED)),
            "{outcome:?}"
        );
        assert_eq!(fs::read(p.dst("tree/locked/kept"))?, b"kept");
        mode(&p.src("tree/locked"), 0o700)
    })
}

/// The first copy of a home folder often meets folders that refuse writing.
#[test]
fn a_read_only_folder_arrives_with_its_contents() -> io::Result<()> {
    everywhere(|p| {
        p.source(&[("readonly/inner/child", "child")])?;
        mode(&p.src("readonly/inner"), 0o500)?;
        mode(&p.src("readonly"), 0o500)?;
        let outcome = p.sync()?;
        assert_eq!(skips(&outcome), []);
        assert_eq!(fs::read(p.dst("readonly/inner/child"))?, b"child");
        p.settled()?;
        for path in [p.src("readonly"), p.dst("readonly")] {
            mode(&path, 0o700)?;
            mode(&path.join("inner"), 0o700)?;
        }
        Ok(())
    })
}

#[test]
fn copy_never_replaces_a_name_that_appears_later() -> io::Result<()> {
    let mut p = Pair::local()?;
    p.source(&[("tree/file", "data")])?;
    assert_eq!(p.copy(&["tree"])?.items, 2);
    fs::write(p.dst("tree/file"), b"mine")?;
    let outcome = p.copy(&["tree"])?;
    assert_eq!((outcome.items, skips(&outcome)), (0, vec![("tree", TAKEN)]));
    assert_eq!(fs::read(p.dst("tree/file"))?, b"mine");
    Ok(())
}
