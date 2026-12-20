//! Read-only inventories. All names below a root are single-component lookups
//! relative to pinned directories. Any incomplete listing invalidates the scan.
use rustix::fs::{self, AtFlags, Mode, OFlags};
use std::collections::{BTreeMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read};
use std::ops::Bound::{Excluded, Unbounded};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::thread;

#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "macos")]
pub(super) fn inhibit_hydration() -> io::Result<impl Drop> {
    darwin::NoHydration::enter()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Dir,
    File,
    Link,
    Special,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Stamp {
    pub(super) kind: Kind,
    pub(super) dev: u64,
    pub(super) ino: u64,
    pub(super) links: u64,
    pub(super) size: u64,
    pub(super) mode: u32,
    pub(super) mtime: (i64, i64),
    pub(super) ctime: (i64, i64),
    pub(super) target: Option<PathBuf>,
    pub(super) digest: Option<[u8; 16]>,
}

type Tree = BTreeMap<PathBuf, Stamp>;

fn changed(path: &Path) -> io::Error {
    io::Error::other(format!("item changed during sync scan: {path:?}"))
}

fn metadata(s: fs::Stat) -> io::Result<Stamp> {
    #[cfg(target_os = "macos")]
    darwin::check_flags(s.st_flags)?;
    // stat field widths differ between Darwin, Linux, and 32-bit targets.
    #[cfg(target_os = "macos")]
    let (dev, mode) = (s.st_dev as u64, u32::from(s.st_mode));
    #[cfg(target_os = "linux")]
    let (dev, mode) = (s.st_dev, s.st_mode);
    fn timestamp(seconds: i64, nanos: impl TryInto<i64>) -> io::Result<(i64, i64)> {
        let n = nanos
            .try_into()
            .ok()
            .filter(|n| (0..1_000_000_000).contains(n))
            .ok_or_else(|| io::Error::other("invalid file timestamp"))?;
        Ok((seconds, n))
    }
    fn links(count: impl Into<u64>) -> u64 {
        count.into()
    }
    Ok(Stamp {
        kind: match mode & 0o170000 {
            0o040000 => Kind::Dir,
            0o100000 => Kind::File,
            0o120000 => Kind::Link,
            _ => Kind::Special,
        },
        dev,
        ino: s.st_ino,
        links: links(s.st_nlink),
        size: s
            .st_size
            .try_into()
            .map_err(|_| io::Error::other("negative file size"))?,
        mode: mode & 0o7777,
        mtime: timestamp(s.st_mtime, s.st_mtime_nsec)?,
        ctime: timestamp(s.st_ctime, s.st_ctime_nsec)?,
        target: None,
        digest: None,
    })
}

fn lookup(dir: &File, name: &OsStr) -> io::Result<Stamp> {
    metadata(fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?)
}

pub(super) fn open_child(dir: &File, name: &OsStr, flags: OFlags) -> io::Result<File> {
    let flags = flags | OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    #[cfg(target_os = "linux")]
    let fd = fs::openat2(dir, name, flags, Mode::empty(), fs::ResolveFlags::NO_XDEV)?;
    #[cfg(not(target_os = "linux"))]
    let fd = fs::openat(dir, name, flags, Mode::empty())?;
    Ok(fd.into())
}

struct Root {
    fd: File,
    initial: Stamp,
}

impl Root {
    fn open(path: &Path) -> io::Result<Self> {
        crate::check_cancelled()?;
        if path.as_os_str().is_empty() {
            return Err(io::Error::other("empty sync root"));
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let mut fd = fs::open(
            if path.is_absolute() { "/" } else { "." },
            flags,
            Mode::empty(),
        )?;
        for component in path.components() {
            if !matches!(component, Component::RootDir | Component::CurDir) {
                fd = fs::openat(&fd, component.as_os_str(), flags, Mode::empty())?;
            }
        }
        let initial = metadata(fs::fstat(&fd)?)?;
        Ok(Self {
            fd: fd.into(),
            initial,
        })
    }

    fn check_device(&self, item: &Stamp, path: &Path) -> io::Result<()> {
        if item.dev != self.initial.dev {
            return Err(io::Error::other(format!(
                "mount boundary in sync tree: {path:?}"
            )));
        }
        Ok(())
    }

    fn directory(&self, rel: &Path) -> io::Result<File> {
        let mut dir = self.fd.try_clone()?;
        for name in rel {
            crate::check_cancelled()?;
            let next = open_child(&dir, name, OFlags::DIRECTORY)?;
            self.check_device(&metadata(fs::fstat(&next)?)?, rel)?;
            dir = next;
        }
        Ok(dir)
    }

    fn entry(dir: &File, path: &Path, packed: Option<Stamp>) -> io::Result<Stamp> {
        let name = path.file_name().unwrap();
        let mut item = match packed {
            Some(item) => item,
            None => lookup(dir, name)?,
        };
        #[cfg(target_os = "linux")]
        if item.kind != Kind::Dir {
            // File bind mounts can share the root's device number. O_PATH
            // checks the mount without opening a device or FIFO for data.
            let fd = fs::openat2(
                dir,
                name,
                OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
                fs::ResolveFlags::NO_XDEV,
            )?;
            if metadata(fs::fstat(fd)?)? != item {
                return Err(changed(path));
            }
        }
        // Preserve multi-link identities for the planner's conflict check.
        if item.links == 0 {
            return Err(changed(path));
        }
        if item.kind == Kind::Link {
            let bytes = fs::readlinkat(dir, name, Vec::new())?.into_bytes();
            if lookup(dir, name)? != item {
                return Err(changed(path));
            }
            item.target = Some(OsString::from_vec(bytes).into());
        }
        Ok(item)
    }

    fn walk(&self, exclusions: &[OsString], staging: bool) -> io::Result<Tree> {
        // A directory sorts before all its descendants. The output map doubles
        // as the work list, with no recursive stack or queue of open folders.
        let mut tree = Tree::new();
        let mut seen = HashSet::new();
        let mut current = PathBuf::new();
        tree.insert(current.clone(), self.initial.clone());
        #[cfg(target_os = "macos")]
        let mut buffer = vec![0; 64 * 1024];
        loop {
            crate::check_cancelled()?;
            let dir = self.directory(&current)?;
            let before = metadata(fs::fstat(&dir)?)?;
            if before != tree[&current] || !seen.insert(before.ino) {
                return Err(changed(&current));
            }
            let mut add = |name: &OsStr, packed| -> io::Result<()> {
                crate::check_cancelled()?;
                if name.is_empty()
                    || matches!(name.as_bytes(), b"." | b"..")
                    || name.as_bytes().contains(&b'/')
                {
                    return Err(io::Error::other("invalid directory entry"));
                }
                let path = current.join(name);
                if name
                    .as_bytes()
                    .eq_ignore_ascii_case(super::TRANSACTION.as_bytes())
                {
                    if staging && current.as_os_str().is_empty() && name == super::TRANSACTION {
                        return Ok(());
                    }
                    return Err(io::Error::other(format!(
                        "reserved or unfinished transaction: {path:?}"
                    )));
                }
                let item = Self::entry(&dir, &path, packed)?;
                self.check_device(&item, &path)?;
                if tree.insert(path, item).is_some() {
                    return Err(changed(&current));
                }
                Ok(())
            };
            #[cfg(target_os = "macos")]
            let packed = darwin::list(&dir, &mut buffer, &mut add)?;
            #[cfg(not(target_os = "macos"))]
            let packed = false;
            if !packed {
                for entry in fs::Dir::read_from(&dir)? {
                    let entry = entry?;
                    let bytes = entry.file_name().to_bytes();
                    if !matches!(bytes, b"." | b"..") {
                        add(OsStr::from_bytes(bytes), None)?;
                    }
                }
            }
            if metadata(fs::fstat(&dir)?)? != before {
                return Err(changed(&current));
            }
            let mut remaining = tree.range((Excluded(current), Unbounded));
            match remaining
                .find(|(path, item)| item.kind == Kind::Dir && !super::excluded(path, exclusions))
            {
                Some((path, _)) => current = path.clone(),
                None => return Ok(tree),
            }
        }
    }

    fn hashes(&self, tree: &mut Tree, exclusions: &[OsString]) -> io::Result<()> {
        // Each endpoint has at most two readers. Pull one job at a time;
        // no per-file threads, pending descriptors, or extra result map.
        let jobs = Mutex::new(
            tree.iter_mut()
                .filter(|(p, s)| s.kind == Kind::File && !super::excluded(p, exclusions)),
        );
        let worker = || -> io::Result<()> {
            #[cfg(target_os = "macos")]
            let _policy = darwin::NoHydration::enter()?;
            let mut buffer = vec![0; 256 * 1024];
            let mut cached = None;
            loop {
                crate::check_cancelled()?;
                let Some((path, item)) = jobs.lock().unwrap().next() else {
                    return Ok(());
                };
                let parent = path.parent().unwrap();
                if !matches!(&cached, Some((p, _)) if *p == parent) {
                    cached = Some((parent, self.directory(parent)?));
                }
                hash(&cached.as_ref().unwrap().1, path, item, &mut buffer)?;
            }
        };
        parallel(worker, worker)?;
        Ok(())
    }
}

fn hash(dir: &File, path: &Path, item: &mut Stamp, buffer: &mut [u8]) -> io::Result<()> {
    let name = path.file_name().unwrap();
    if lookup(dir, name)? != *item {
        return Err(changed(path));
    }
    let mut file = open_child(dir, name, OFlags::NOCTTY)?;
    if metadata(fs::fstat(&file)?)? != *item {
        return Err(changed(path));
    }
    let mut state = xxhash_rust::xxh3::Xxh3::new();
    let mut left = item.size;
    while left > 0 {
        crate::check_cancelled()?;
        let n = left.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..n])?;
        state.update(&buffer[..n]);
        left -= n as u64;
    }
    if metadata(fs::fstat(&file)?)? != *item || lookup(dir, name)? != *item {
        return Err(changed(path));
    }
    item.digest = Some(state.digest128().to_be_bytes());
    Ok(())
}

pub(super) fn parallel<T: Send>(
    first: impl FnOnce() -> io::Result<T> + Send,
    second: impl FnOnce() -> io::Result<T>,
) -> io::Result<(T, T)> {
    thread::scope(|scope| {
        let job = thread::Builder::new().spawn_scoped(scope, first)?;
        let right = second();
        let left = job
            .join()
            .map_err(|_| io::Error::other("sync scan worker panicked"))?;
        Ok((left?, right?))
    })
}

fn scan(
    path: &Path,
    checksum: bool,
    exclusions: &[OsString],
    staging: bool,
) -> io::Result<(Root, Tree)> {
    #[cfg(target_os = "macos")]
    let _policy = darwin::NoHydration::enter()?;
    let root = Root::open(path)?;
    let mut tree = root.walk(exclusions, staging)?;
    if checksum {
        root.hashes(&mut tree, exclusions)?;
    }
    if Root::open(path)?.initial != root.initial {
        return Err(changed(path));
    }
    Ok((root, tree))
}

pub(super) fn rescan(root: &Path, exclusions: &[OsString], staging: bool) -> io::Result<Tree> {
    Ok(scan(root, false, exclusions, staging)?.1)
}

pub(super) fn inventory(root: &Path, checksum: bool) -> io::Result<Tree> {
    let (_, tree) = scan(root, checksum, &[], false)?;
    #[cfg(target_os = "macos")]
    darwin::aliases(&tree, &Tree::new())?;
    Ok(tree)
}

// A different byte spelling may still resolve on the other filesystem.
// Only ENOENT under a verified parent establishes absence.
fn check_missing(tree: &Tree, other: &Root, peers: &Tree) -> io::Result<()> {
    let mut cached = None;
    for (path, item) in tree {
        crate::check_cancelled()?;
        if item.kind == Kind::Dir && (item.dev, item.ino) == (other.initial.dev, other.initial.ino)
        {
            return Err(io::Error::other("overlapping sync roots"));
        }
        if peers.contains_key(path) {
            continue;
        }
        let parent = path.parent().unwrap();
        let Some(expected) = peers.get(parent).filter(|s| s.kind == Kind::Dir) else {
            continue;
        };
        if !matches!(&cached, Some((p, _)) if *p == parent) {
            let dir = other.directory(parent)?;
            if metadata(fs::fstat(&dir)?)? != *expected {
                return Err(changed(parent));
            }
            cached = Some((parent, dir));
        }
        let dir = &cached.as_ref().unwrap().1;
        match fs::statat(dir, path.file_name().unwrap(), AtFlags::SYMLINK_NOFOLLOW) {
            Err(rustix::io::Errno::NOENT) => (),
            Err(e) => return Err(e.into()),
            Ok(_) => return Err(io::Error::other(format!("sync name collision: {path:?}"))),
        }
    }
    Ok(())
}

#[cfg(test)]
fn pair(src: &Path, dst: &Path, checksum: bool) -> io::Result<(Tree, Tree)> {
    scoped_pair(src, dst, checksum, &[], false)
}

pub(super) fn scoped_pair(
    src: &Path,
    dst: &Path,
    checksum: bool,
    exclusions: &[OsString],
    staging: bool,
) -> io::Result<(Tree, Tree)> {
    let ((a, left), (b, right)) = parallel(
        || scan(src, checksum, exclusions, false),
        || scan(dst, checksum, exclusions, staging),
    )?;
    #[cfg(target_os = "macos")]
    let _policy = darwin::NoHydration::enter()?;
    #[cfg(target_os = "macos")]
    darwin::aliases(&left, &right)?;
    check_missing(&left, &b, &right)?;
    check_missing(&right, &a, &left)?;
    Ok((left, right))
}

// The caller has already walked and checked every parent by descriptor.
pub(super) fn at(dir: &File, name: &Path, checksum: bool) -> io::Result<Stamp> {
    if name.file_name() != Some(name.as_os_str()) {
        return Err(io::Error::other("expected a single component"));
    }
    let mut item = Root::entry(dir, name, None)?;
    if checksum && item.kind == Kind::File {
        let len = item.size.min(256 * 1024) as usize;
        hash(dir, name, &mut item, &mut vec![0; len])?;
    }
    Ok(item)
}

#[cfg(test)]
fn stamp(root: &Path, rel: &Path, checksum: bool) -> io::Result<Stamp> {
    #[cfg(target_os = "macos")]
    let _policy = darwin::NoHydration::enter()?;
    let pinned = Root::open(root)?;
    if rel.as_os_str().is_empty() {
        return Ok(pinned.initial);
    }
    if rel
        .as_os_str()
        .as_bytes()
        .split(|&b| b == b'/')
        .any(|s| matches!(s, b"" | b"." | b".."))
    {
        return Err(io::Error::other("invalid relative sync path"));
    }
    let parent = rel.parent().unwrap();
    let dir = pinned.directory(parent)?;
    let before = metadata(fs::fstat(&dir)?)?;
    let item = at(&dir, Path::new(rel.file_name().unwrap()), checksum)?;
    pinned.check_device(&item, rel)?;
    let fresh = Root::open(root)?;
    if fresh.initial != pinned.initial || metadata(fs::fstat(fresh.directory(parent)?)?)? != before
    {
        return Err(changed(rel));
    }
    Ok(item)
}

#[cfg(test)]
mod tests;
