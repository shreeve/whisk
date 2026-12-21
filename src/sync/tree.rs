//! Directory identities for reviewed additions. Never pass a multi-component
//! review or journal path to a syscall that can resolve intermediate links.
use super::scan::{self, Root, Stamp};
use super::stage;
use rustix::fs::{self, Mode};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub(super) struct Tree {
    identities: BTreeMap<PathBuf, (u64, u64)>,
    #[cfg(target_os = "macos")]
    recent: Mutex<Option<Arc<Chain>>>,
}

// Pin only the most recent short chain. Each use still checks each live
// name relative to its pinned parent. Linux keeps openat2's mount checks.
#[cfg(target_os = "macos")]
struct Chain {
    path: PathBuf,
    pins: Vec<((u64, u64), Arc<File>)>,
}

pub(super) fn validate(path: &Path) -> io::Result<()> {
    for part in path.as_os_str().as_bytes().split(|&b| b == b'/') {
        scan::check_name(OsStr::from_bytes(part))?;
    }
    Ok(())
}

impl Tree {
    pub(super) fn remember(&mut self, path: &Path, stamp: &Stamp) -> io::Result<()> {
        if self
            .identities
            .insert(path.to_owned(), (stamp.dev, stamp.ino))
            .is_some()
        {
            return Err(io::Error::other("duplicate reviewed directory"));
        }
        Ok(())
    }

    pub(super) fn parent<'a>(&self, root: &'a Root, path: &Path) -> io::Result<Parent<'a>> {
        self.relative(&root.fd, path)
    }

    pub(super) fn relative<'a>(&self, root: &'a File, path: &Path) -> io::Result<Parent<'a>> {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid path"))?;
        if parent.as_os_str().is_empty() {
            return Ok(Parent::Root(root));
        }
        #[cfg(target_os = "macos")]
        let mut pins = {
            let cached = self
                .recent
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(chain) = cached.filter(|c| c.path.as_os_str() == parent.as_os_str()) {
                let mut dir = root;
                for (part, (id, pin)) in parent.iter().zip(&chain.pins) {
                    let live =
                        scan::metadata(fs::statat(dir, part, fs::AtFlags::SYMLINK_NOFOLLOW)?)?;
                    if live.kind != scan::Kind::Dir
                        || live.links == 0
                        || (live.dev, live.ino) != *id
                    {
                        return Err(io::Error::other("reviewed ancestor changed"));
                    }
                    dir = pin;
                }
                return Ok(Parent::Pinned(chain.pins.last().unwrap().1.clone()));
            }
            (parent.iter().take(9).count() <= 8).then(Vec::new)
        };
        let mut dir = Parent::Root(root);
        let mut prefix = PathBuf::new();
        for part in parent {
            prefix.push(part);
            let id = *self
                .identities
                .get(&prefix)
                .ok_or_else(|| io::Error::other("unreviewed parent"))?;
            let child = scan::open_directory(&dir, part, id)?;
            #[cfg(target_os = "macos")]
            if let Some(pins) = &mut pins {
                let pin = Arc::new(child);
                pins.push((id, pin.clone()));
                dir = Parent::Pinned(pin);
                continue;
            }
            dir = Parent::Child(child);
        }
        #[cfg(target_os = "macos")]
        if let Some(pins) = pins {
            *self.recent.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(Arc::new(Chain { path: prefix, pins }));
        }
        Ok(dir)
    }
}

// A fresh, singly selected tree has a single landing name. Keep the private
// namespace separate from the two journal files, even for a selection named
// "intent" or "installed". Other jobs use numbered transaction slots.
pub(super) struct Branch {
    pub(super) base: File,
    pub(super) parents: Tree,
    pub(super) name: std::ffi::OsString,
    children: BTreeMap<PathBuf, usize>,
}

pub(super) fn count_children(dir: &File) -> io::Result<usize> {
    let mut count = 0;
    for entry in fs::Dir::read_from(dir)? {
        if !matches!(entry?.file_name().to_bytes(), b"." | b"..") {
            count += 1;
        }
    }
    Ok(count)
}

impl Branch {
    pub(super) fn new(dir: &File, name: &OsStr) -> io::Result<Self> {
        fs::mkdirat(dir, "tree", Mode::from_raw_mode(0o700))?;
        let stamp = scan::lookup(dir, OsStr::new("tree"))?;
        let base = scan::open_directory(dir, OsStr::new("tree"), (stamp.dev, stamp.ino))?;
        Ok(Self {
            base,
            name: name.to_owned(),
            parents: Tree::default(),
            children: BTreeMap::new(),
        })
    }

    pub(super) fn check(&self, dir: &File, roots: usize) -> io::Result<()> {
        let stamp = scan::lookup(dir, OsStr::new("tree"))?;
        scan::check_dir(&self.base, &stamp)?;
        if stamp.mode != 0o700 || count_children(&self.base)? != roots {
            return Err(io::Error::other("private tree changed"));
        }
        Ok(())
    }

    pub(super) fn remove_empty(&self, dir: &File) -> io::Result<()> {
        self.check(dir, 0)?;
        fs::unlinkat(dir, "tree", fs::AtFlags::REMOVEDIR)?;
        Ok(())
    }

    pub(super) fn parent(&self, path: &Path) -> io::Result<Parent<'_>> {
        if !path.starts_with(&self.name) {
            return Err(io::Error::other("outside selected tree"));
        }
        self.parents.relative(&self.base, path)
    }

    pub(super) fn validate_child(&mut self, path: &Path, expected: &Stamp) -> io::Result<()> {
        let parent = self.parent(path)?;
        let live = scan::lookup(&parent, path.file_name().unwrap())?;
        if live != *expected
            && !(expected.kind == scan::Kind::Dir
                && (live.kind, live.dev, live.ino, live.mode)
                    == (expected.kind, expected.dev, expected.ino, expected.mode))
        {
            return Err(io::Error::other("private tree entry changed"));
        }
        drop(parent);
        if let Some(parent) = self.children.get_mut(path.parent().unwrap()) {
            *parent += 1;
        } else if path != Path::new(&self.name) {
            return Err(io::Error::other("missing private parent"));
        }
        if expected.kind == scan::Kind::Dir {
            self.children.insert(path.to_owned(), 0);
        }
        Ok(())
    }

    pub(super) fn seal(&self, path: &Path, staged: &Stamp, src: &Stamp) -> io::Result<Stamp> {
        let parent = self.parent(path)?;
        let name = path.file_name().unwrap();
        let dir = scan::open_directory(&parent, name, (staged.dev, staged.ino))?;
        if count_children(&dir)? != self.children[path] {
            return Err(io::Error::other("unexpected private tree entries"));
        }
        finalize(&parent, name, staged, src)?;
        let live = scan::lookup(&parent, name)?;
        scan::check_dir(&dir, &live)?;
        if (live.mode, live.mtime) != (src.mode, src.mtime) {
            return Err(io::Error::other("private directory metadata mismatch"));
        }
        Ok(live)
    }

    // Only before publication. Sealing can have taken away owner write
    // permission. Restore private access only on our exact sealed directories.
    pub(super) fn unseal(&self, readonly: &[(PathBuf, Stamp)]) -> io::Result<()> {
        for (path, stamp) in readonly.iter().rev() {
            let parent = self.parent(path)?;
            let dir =
                scan::open_directory(&parent, path.file_name().unwrap(), (stamp.dev, stamp.ino))?;
            scan::check_dir(&dir, stamp)?;
            fs::fchmod(&dir, Mode::from_raw_mode(0o700))?;
        }
        Ok(())
    }

    // Only a directory known to us may have changed during child removal.
    // rmdir refuses an extra occupant; never recurse into an unchecked name.
    pub(super) fn remove(&self, path: &Path, expected: &Stamp) -> io::Result<()> {
        let parent = self.parent(path)?;
        let name = path.file_name().unwrap();
        if expected.kind != scan::Kind::Dir {
            return stage::remove_slot(&parent, name, expected);
        }
        let live = scan::lookup(&parent, name)?;
        if (live.kind, live.dev, live.ino) != (expected.kind, expected.dev, expected.ino) {
            return Err(io::Error::other("private directory changed"));
        }
        stage::remove_new_slot(&parent, name, &live)
    }
}

pub(super) fn slot<'a>(
    dir: &'a File,
    branch: Option<&'a Branch>,
    path: &'a Path,
    index: usize,
) -> io::Result<(Parent<'a>, std::borrow::Cow<'a, OsStr>)> {
    use std::borrow::Cow;
    Ok(match branch {
        Some(tree) => (tree.parent(path)?, Cow::Borrowed(path.file_name().unwrap())),
        None => (Parent::Root(dir), Cow::Owned(index.to_string().into())),
    })
}

pub(super) enum Parent<'a> {
    Root(&'a File),
    Child(File),
    #[cfg(target_os = "macos")]
    Pinned(Arc<File>),
}

impl std::ops::Deref for Parent<'_> {
    type Target = File;
    fn deref(&self) -> &File {
        match self {
            Self::Root(f) => f,
            Self::Child(f) => f,
            #[cfg(target_os = "macos")]
            Self::Pinned(f) => f,
        }
    }
}

// Local and peer writers create the same owner-only slot before installing
// any attributes. Final permissions are applied after all children exist.
pub(super) fn new_directory(
    dir: &File,
    slot: &OsStr,
    expected: &Stamp,
) -> io::Result<(File, Stamp)> {
    if expected.kind != scan::Kind::Dir
        || expected.mode & 0o500 != 0o500
        || expected.privileged_mode()
    {
        return Err(io::Error::other("unsupported directory permissions"));
    }
    fs::mkdirat(dir, slot, Mode::from_raw_mode(0o700))?;
    let actual = scan::lookup(dir, slot)?;
    if actual.kind != scan::Kind::Dir || actual.mode != 0o700 {
        return Err(io::Error::other("unexpected private directory mode"));
    }
    let output = scan::open_directory(dir, slot, (actual.dev, actual.ino))?;
    #[cfg(target_os = "macos")]
    if expected.mode & 0o2000 != 0 {
        use std::os::unix::fs::{fchown, MetadataExt};
        // Darwin inherits the staging parent's group, which can be wheel.
        // fchmod silently drops setgid for a group we cannot use. Probe on
        // the empty private directory before applying ACLs or adding children.
        // SAFETY: getegid has no preconditions.
        let group = unsafe { libc::getegid() };
        if output.metadata()?.gid() != group {
            fs::fchmod(&output, Mode::from_raw_mode(0o2700))?;
            if output.metadata()?.mode() & 0o2000 == 0 {
                fchown(&output, None, Some(group))?;
            } else {
                fs::fchmod(&output, Mode::from_raw_mode(0o700))?;
            }
        }
    }
    Ok((output, actual))
}

pub(super) fn stage_directory(
    parent: &File,
    name: &OsStr,
    expected: &Stamp,
    dir: &File,
    slot: &OsStr,
) -> io::Result<Option<Stamp>> {
    scan::check_name(slot)?;
    let input = match scan::open_directory(parent, name, (expected.dev, expected.ino)) {
        Ok(input) => input,
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && !scan::source_present(parent, name, expected)? =>
        {
            return Ok(None)
        }
        Err(e) => return Err(e),
    };
    #[cfg(target_os = "macos")]
    stage::metadata::safe_flags(&input)?;
    let (output, actual) = new_directory(dir, slot, expected)?;
    stage::metadata::apply(&input, &output)?;
    // ACLs, attributes, and flags change ctime. Journal the finished slot.
    let staged = scan::lookup(dir, slot)?;
    if staged.mode != 0o700 || (staged.dev, staged.ino) != (actual.dev, actual.ino) {
        return Err(io::Error::other("unexpected directory stage metadata"));
    }
    Ok(Some(staged))
}

pub(super) fn finalize(
    parent: &File,
    name: &OsStr,
    staged: &Stamp,
    reviewed: &Stamp,
) -> io::Result<()> {
    let dir = scan::open_directory(parent, name, (staged.dev, staged.ino))?;
    #[cfg(target_os = "macos")]
    stage::metadata::safe_flags(&dir)?;
    if dir.metadata()?.permissions().mode() & 0o7777 != staged.mode {
        return Err(io::Error::other("published directory metadata changed"));
    }
    stage::set_mode_time(&dir, reviewed)?;
    // Flush this directory's metadata. On Darwin File::sync_all also asks
    // the device to drain its cache; leave that barrier to the same-volume
    // installed journal after all directory updates have succeeded.
    fs::fsync(&dir)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn consecutive_siblings_require_every_live_ancestor() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let base = tmp.path().canonicalize()?;
        std::fs::create_dir_all(base.join("top/middle/bottom"))?;
        let root = Root::open(&base)?;
        let mut tree = Tree::default();
        for dir in ["top", "top/middle", "top/middle/bottom"] {
            let path = Path::new(dir);
            let stamp = Root::open(&base.join(path))?.initial;
            tree.remember(path, &stamp)?;
        }
        let leaf = Path::new("top/middle/bottom/b");
        let _first = tree.parent(&root, Path::new("top/middle/bottom/a"))?;
        tree.parent(&root, leaf)?;
        std::fs::rename(base.join("top"), base.join("moved"))?;
        assert!(matches!(tree.parent(&root, leaf), Err(e) if e.kind() == io::ErrorKind::NotFound));
        symlink("moved", base.join("top"))?;
        assert!(tree.parent(&root, leaf).is_err());
        std::fs::remove_file(base.join("top"))?;
        std::fs::create_dir(base.join("top"))?;
        // Even a real directory containing the original intermediate and
        // final parents cannot take the place of the reviewed top level.
        std::fs::rename(base.join("moved/middle"), base.join("top/middle"))?;
        assert!(tree.parent(&root, leaf).is_err());
        Ok(())
    }
}
