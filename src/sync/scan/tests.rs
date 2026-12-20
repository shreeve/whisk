use super::*;
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt};

#[test]
fn whole_tree_and_single_entry_agree() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    fs::create_dir_all(root.join("dir/empty"))?;
    fs::create_dir(root.join("dir.other"))?;
    fs::write(root.join(".hidden"), [])?;
    fs::write(root.join("dir.other/a\nb"), vec![7; 512 * 1024 + 1])?;
    fs::hard_link(root.join(".hidden"), root.join("dir/alias"))?;
    symlink("//missing/./child", root.join("link"))?;
    let pipe = std::ffi::CString::new(root.join("pipe").as_os_str().as_bytes())?;
    // SAFETY: the fixture path is NUL-terminated and live for this call.
    if unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let tree = inventory(&root, true)?;
    assert_eq!(tree.len(), 9);
    assert_eq!(tree[Path::new("dir/alias")].links, 2);
    assert_eq!(
        tree[Path::new("dir/alias")].ino,
        tree[Path::new(".hidden")].ino
    );
    assert_eq!(tree[Path::new("pipe")].kind, Kind::Special);
    assert_eq!(
        tree[Path::new("link")]
            .target
            .as_ref()
            .unwrap()
            .as_os_str()
            .as_bytes(),
        b"//missing/./child"
    );
    for (rel, item) in &tree {
        assert_eq!(&stamp(&root, rel, true)?, item);
        let path = root.join(rel);
        let stat = fs::symlink_metadata(&path)?;
        assert_eq!(
            (item.dev, item.ino, item.size),
            (stat.dev(), stat.ino(), stat.size())
        );
        assert_eq!(item.mtime, (stat.mtime(), stat.mtime_nsec()));
        assert_eq!(item.ctime, (stat.ctime(), stat.ctime_nsec()));
        if item.kind == Kind::File {
            let data = fs::read(path)?;
            let expected = xxhash_rust::xxh3::xxh3_128(&data).to_be_bytes();
            assert_eq!(item.digest.unwrap(), expected);
        } else {
            assert!(item.digest.is_none());
        }
    }
    assert!(inventory(&root, false)?
        .values()
        .all(|v| v.digest.is_none()));
    Ok(())
}

#[test]
fn rejects_traversal_and_substituted_entries() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let root = base.join("tree");
    fs::create_dir_all(root.join("sub"))?;
    fs::write(root.join("sub/data"), b"old")?;
    let pinned = Root::open(&root)?;
    let mut tree = pinned.walk(&[], false)?;
    fs::rename(root.join("sub"), base.join("moved"))?;
    symlink("../moved", root.join("sub"))?;
    for rel in [
        "../moved/data",
        "/moved/data",
        "sub/data",
        "sub/.",
        "sub//data",
        "sub/",
    ] {
        assert!(stamp(&root, Path::new(rel), true).is_err(), "{rel}");
    }
    assert!(pinned.hashes(&mut tree, &[]).is_err());
    assert!(inventory(&root.join("sub"), false).is_err());
    assert!(pair(&base, &root, false).is_err());
    assert_eq!(inventory(&root, true)?.len(), 2);
    Ok(())
}

#[test]
fn paired_walk_across_many_batches() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let (a, b) = (base.join("a"), base.join("b"));
    fs::create_dir(&a)?;
    fs::create_dir(&b)?;
    for n in 0..700 {
        fs::write(a.join(format!("payload {n}")), n.to_string())?;
    }
    fs::write(b.join("payload 1"), b"2")?;
    fs::write(b.join("payload 2"), b"2")?;
    let (one, two) = pair(&a, &b, true)?;
    assert_eq!((one.len(), two.len()), (701, 3));
    assert_ne!(
        one[Path::new("payload 1")].digest,
        two[Path::new("payload 1")].digest
    );
    assert_eq!(
        one[Path::new("payload 2")].digest,
        two[Path::new("payload 2")].digest
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn byte_names_are_not_lossy() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let name = OsStr::from_bytes(b"\xff");
    fs::write(root.join(name), b"bytes")?;
    fs::write(root.join("\u{fffd}"), b"replacement")?;
    let tree = inventory(&root, false)?;
    assert_eq!(tree.len(), 3);
    assert_eq!(tree[Path::new(name)].size, 5);
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn aliases_across_sides_are_ambiguous() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let (a, b) = (base.join("a"), base.join("b"));
    fs::create_dir_all(a.join("nested/Folder"))?;
    fs::create_dir_all(b.join("nested/folder"))?;
    assert!(pair(&a, &b, false).is_err());
    fs::remove_dir(b.join("nested/folder"))?;
    fs::write(a.join("nested/é"), [])?;
    fs::write(b.join("nested/e\u{301}"), [])?;
    assert!(pair(&a, &b, false).is_err());
    Ok(())
}
