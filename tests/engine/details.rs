//! Dates, permissions, tags, access rules, and flags.
use super::*;
use rustix::fs::{self as sys, XattrFlags};
use std::os::unix::fs::{symlink, MetadataExt};

fn attr(path: &Path, name: &str) -> io::Result<Vec<u8>> {
    let mut data = vec![0; sys::lgetxattr_query(path, name)?.max(1)];
    let n = sys::lgetxattr(path, name, &mut data[..])?;
    data.truncate(n);
    Ok(data)
}

fn set_attr(path: &Path, name: &str, data: &[u8]) -> io::Result<()> {
    Ok(sys::lsetxattr(path, name, data, XattrFlags::empty())?)
}

#[test]
fn attributes_of_every_kind_arrive() -> io::Result<()> {
    everywhere(|p| {
        p.source(&[("dir/file", "payload")])?;
        for name in ["dir", "dir/file"] {
            set_attr(&p.src(name), "user.empty", &[])?;
            for n in 0..20 {
                set_attr(
                    &p.src(name),
                    &format!("user.whisk.long.name.{n}"),
                    &[n, 0, 255],
                )?;
            }
        }
        p.sync()?;
        for name in ["dir", "dir/file"] {
            assert!(attr(&p.dst(name), "user.empty")?.is_empty());
            for n in 0..20 {
                let value = attr(&p.dst(name), &format!("user.whisk.long.name.{n}"))?;
                assert_eq!(value, [n, 0, 255], "{}", p.name());
            }
        }
        p.request.quick_mode = false;
        p.settled()
    })
}

/// macOS notes in a tag which apps may open an item, for this Mac only. It adds
/// to that tag by itself, so the two sides rarely agree.
#[test]
#[cfg(target_os = "macos")]
fn each_mac_keeps_its_own_record_of_app_access() -> io::Result<()> {
    const ACCESS: &str = "com.apple.macl";
    everywhere(|p| {
        p.source(&[("both/file", "new"), ("only/file", "new"), ("same", "same")])?;
        p.destination(&[("both/file", "older"), ("same", "same")])?;
        mode(&p.src("both"), 0o755)?;
        mode(&p.dst("both"), 0o700)?;
        for path in ["both", "both/file", "only", "only/file", "same"] {
            set_attr(&p.src(path), ACCESS, &[1; 72])?;
            set_attr(&p.src(path), "user.whisk", b"tag")?;
        }
        for path in ["both", "same"] {
            set_attr(&p.dst(path), ACCESS, &[2; 72])?;
        }
        assert_eq!(skips(&p.sync()?), [], "{}", p.name());
        for path in ["both", "same"] {
            assert_eq!(attr(&p.dst(path), ACCESS)?, [2; 72], "{}: {path}", p.name());
        }
        for path in ["both", "both/file", "only", "only/file", "same"] {
            assert_eq!(attr(&p.dst(path), "user.whisk")?, b"tag", "{path}");
        }
        assert_eq!(fs::metadata(p.dst("both"))?.mode() & 0o777, 0o755);
        // Later entries, on either side, are no difference.
        p.request.quick_mode = false;
        set_attr(&p.src("same"), ACCESS, &[3; 72])?;
        set_attr(&p.dst("only"), ACCESS, &[4; 72])?;
        p.settled()
    })
}

#[test]
fn a_new_tag_alone_copies_no_data() -> io::Result<()> {
    everywhere(|p| {
        p.request.quick_mode = false;
        for (path, tag) in [(p.src("file"), "wanted"), (p.dst("file"), "stale!")] {
            fs::write(&path, b"identical")?;
            set_attr(&path, "user.whisk", tag.as_bytes())?;
            age(&path)?;
        }
        let before = fs::metadata(p.dst("file"))?.ino();
        let outcome = p.sync()?;
        assert_eq!((outcome.items, outcome.bytes), (1, 0), "{}", p.name());
        assert_eq!(fs::metadata(p.dst("file"))?.ino(), before);
        assert_eq!(attr(&p.dst("file"), "user.whisk")?, b"wanted");
        p.settled()
    })
}

/// Finder can add a tag right after a sync, in the same tick of a coarse clock.
#[test]
fn a_tag_added_right_after_a_sync_is_found() -> io::Result<()> {
    everywhere(|p| {
        p.source(&[("file", "data")])?;
        p.sync()?;
        set_attr(&p.src("file"), "user.whisk", b"tag")?;
        p.sync()?;
        assert_eq!(attr(&p.dst("file"), "user.whisk")?, b"tag", "{}", p.name());
        p.settled()
    })
}

#[test]
fn a_shared_folder_keeps_its_group_rule() -> io::Result<()> {
    everywhere(|p| {
        p.source(&[("dir/sub/file", "payload")])?;
        for name in ["dir", "dir/sub"] {
            mode(&p.src(name), 0o2775)?;
        }
        for bits in [0o2775, 0o775, 0o2775] {
            mode(&p.src("dir"), bits)?;
            assert_eq!(skips(&p.sync()?), []);
            assert_eq!(fs::metadata(p.dst("dir"))?.mode() & 0o7777, bits);
            assert_eq!(fs::metadata(p.dst("dir/sub"))?.mode() & 0o7777, 0o2775);
        }
        p.settled()
    })
}

#[test]
fn privileged_programs_are_conflicts() -> io::Result<()> {
    everywhere(|p| {
        p.request.mode = Mode::Mirror;
        for root in [p.src(""), p.dst("")] {
            for (name, bits) in [("file", 0o4755), ("file", 0o2755), ("dir/", 0o6755)] {
                Pair::fill(&root, &[(name, "payload")])?;
                mode(&root.join(name), bits)?;
                let rows = decisions(&p.compare()?)?;
                let expected = (Action::Conflict, Reason::PrivilegedMode);
                assert_eq!(rows[name.trim_end_matches('/')], expected);
                if name.ends_with('/') {
                    fs::remove_dir(root.join(name))?;
                } else {
                    fs::remove_file(root.join(name))?;
                }
            }
        }
        Ok(())
    })
}

/// Changes inside a folder update its date, even if both dates matched.
#[test]
fn a_folder_keeps_its_date_after_its_contents_change() -> io::Result<()> {
    everywhere(|p| {
        p.source(&[("tree/new", "data")])?;
        p.destination(&[("tree/", "")])?;
        age(&p.src("tree"))?;
        age(&p.dst("tree"))?;
        p.sync()?;
        let date = |path: PathBuf| fs::metadata(path)?.modified();
        assert_eq!(date(p.src("tree"))?, date(p.dst("tree"))?, "{}", p.name());
        p.settled()
    })
}

#[test]
fn a_read_only_copy_can_get_new_details() -> io::Result<()> {
    everywhere(|p| {
        p.request.quick_mode = false;
        for path in [p.src("file"), p.dst("file")] {
            fs::write(&path, b"same")?;
        }
        set_attr(&p.src("file"), "user.whisk", b"tag")?;
        mode(&p.src("file"), 0o444)?;
        mode(&p.dst("file"), 0o444)?;
        assert_eq!(skips(&p.sync()?), [], "{}", p.name());
        assert_eq!(attr(&p.dst("file"), "user.whisk")?, b"tag");
        assert_eq!(fs::metadata(p.dst("file"))?.mode() & 0o777, 0o444);
        p.settled()
    })
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use std::os::macos::fs::MetadataExt;

    fn flags(path: &Path, bits: u32) -> io::Result<()> {
        run("/usr/bin/chflags", &["-h", &format!("{bits:o}")], path)
    }

    fn acl(path: &Path) -> io::Result<Vec<String>> {
        let out = Command::new("/bin/ls").arg("-lde").arg(path).output()?;
        let text = String::from_utf8(out.stdout).unwrap();
        Ok(text.lines().skip(1).map(str::to_owned).collect())
    }

    #[test]
    fn everything_finder_shows_arrives_and_links_are_not_followed() -> io::Result<()> {
        everywhere(|p| {
            let target = p.src("").with_file_name("outside");
            fs::write(&target, b"outside")?;
            set_attr(&target, "user.whisk", b"untouched")?;
            let before = fs::metadata(&target)?;
            p.source(&[("dir/file", "payload")])?;
            symlink(&target, p.src("dir/link"))?;
            symlink("missing", p.src("dir/dangling"))?;
            let fork: Vec<u8> = (0..800_001).map(|i| (i % 251) as u8).collect();
            set_attr(&p.src("dir/file"), "com.apple.ResourceFork", &fork)?;
            let names = ["dir/file", "dir/link", "dir/dangling", "dir"];
            for name in names {
                let path = p.src(name);
                set_attr(&path, "user.whisk", name.as_bytes())?;
                run(
                    "/bin/chmod",
                    &["-h", "+a", "everyone allow readattr,readextattr"],
                    &path,
                )?;
                flags(&path, libc::UF_HIDDEN | libc::UF_NODUMP)?;
            }
            assert_eq!(skips(&p.sync()?), []);
            for name in names {
                let (a, b) = (p.src(name), p.dst(name));
                assert_eq!(attr(&b, "user.whisk")?, name.as_bytes());
                assert_eq!((acl(&a)?.len(), acl(&b)?), (1, acl(&a)?));
                let (a, b) = (a.symlink_metadata()?, b.symlink_metadata()?);
                assert_eq!(b.st_flags(), libc::UF_HIDDEN | libc::UF_NODUMP);
                assert_eq!((a.modified()?, a.st_mode()), (b.modified()?, b.st_mode()));
            }
            assert!(attr(&p.dst("dir/file"), "com.apple.ResourceFork")? == fork);
            assert_eq!(fs::read_link(p.dst("dir/link"))?, target);
            assert_eq!(attr(&target, "user.whisk")?, b"untouched");
            let changed = |m: &fs::Metadata| (m.st_ctime(), m.st_ctime_nsec());
            assert_eq!(changed(&fs::metadata(&target)?), changed(&before));
            p.request.quick_mode = false;
            p.settled()
        })
    }

    /// macOS marks some documents for its own use. That mark never travels.
    #[test]
    fn document_tracking_stays_with_each_file() -> io::Result<()> {
        everywhere(|p| {
            p.request.quick_mode = false;
            p.source(&[("document", "tracked")])?;
            let (src, dst) = (p.src("document"), p.dst("document"));
            flags(&src, libc::UF_TRACKED | libc::UF_HIDDEN)?;
            p.sync()?;
            assert_eq!(dst.metadata()?.st_flags(), libc::UF_HIDDEN, "{}", p.name());
            p.settled()?;
            flags(&src, libc::UF_NODUMP)?;
            flags(&dst, libc::UF_TRACKED | libc::UF_HIDDEN)?;
            assert_eq!(p.sync()?.bytes, 0);
            let expected = libc::UF_TRACKED | libc::UF_NODUMP;
            assert_eq!(dst.metadata()?.st_flags(), expected);
            assert_eq!(src.metadata()?.st_flags(), libc::UF_NODUMP);
            Ok(())
        })
    }

    /// Folders such as Documents carry the rule "everyone deny delete".
    #[test]
    fn a_protected_folder_can_be_copied_and_later_removed() -> io::Result<()> {
        everywhere(|p| {
            p.request.mode = Mode::Mirror;
            p.source(&[("Documents/file", "text"), ("keep", "keep")])?;
            let rule = ["+a", "everyone deny delete"];
            run("/bin/chmod", &rule, &p.src("Documents"))?;
            run("/bin/chmod", &rule, &p.src("Documents/file"))?;
            assert_eq!(skips(&p.sync()?), []);
            assert_eq!(acl(&p.dst("Documents"))?, acl(&p.src("Documents"))?);
            p.source(&[("Documents/file", "edited")])?;
            assert_eq!(skips(&p.sync()?), [], "{}", p.name());
            assert_eq!(fs::read(p.dst("Documents/file"))?, b"edited");
            p.settled()?;
            // Only this exact rule is lifted.
            p.destination(&[("Other/file", "extra")])?;
            let other = ["+a", "everyone deny delete,writeattr"];
            run("/bin/chmod", &other, &p.dst("Other"))?;
            run("/bin/chmod", &["-N"], &p.src("Documents/file"))?;
            assert_eq!(skips(&p.sync()?), [("Other", DENIED)]);
            run("/bin/chmod", &["-N"], &p.src("Documents"))?;
            fs::remove_dir_all(p.src("Documents"))?;
            let outcome = p.sync()?;
            run("/bin/chmod", &["-N"], &p.dst("Other"))?;
            assert!(
                skips(&outcome).iter().any(|s| s.0 == "Other"),
                "{outcome:?}"
            );
            assert!(p.dst("Other").exists());
            assert!(!p.dst("Documents").exists());
            Ok(())
        })
    }
}
