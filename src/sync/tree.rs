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

// Pin the most recent chain, so a sibling folder reopens only the parts it
// does not share. Each use still checks each live name relative to its pinned
// parent. Bound the descriptors; parts below the limit reopen every time.
// Linux keeps openat2's mount checks.
#[cfg(target_os = "macos")]
const PINS: usize = 16;

#[cfg(target_os = "macos")]
struct Chain {
    pins: Vec<Pin>,
}

#[cfg(target_os = "macos")]
#[derive(Clone)]
struct Pin {
    name: std::ffi::OsString,
    id: (u64, u64),
    dir: Arc<File>,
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
        let cached = self
            .recent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        #[cfg(target_os = "macos")]
        let mut shared = 0;
        let mut dir = Parent::Root(root);
        #[cfg(target_os = "macos")]
        if let Some(chain) = &cached {
            for (part, pin) in parent.iter().zip(&chain.pins) {
                if part != pin.name {
                    break;
                }
                let live = scan::metadata(fs::statat(&*dir, part, fs::AtFlags::SYMLINK_NOFOLLOW)?)?;
                if live.kind != scan::Kind::Dir || live.links == 0 || (live.dev, live.ino) != pin.id
                {
                    return Err(io::Error::other("reviewed ancestor changed"));
                }
                dir = Parent::Pinned(pin.dir.clone());
                shared += 1;
            }
        }
        #[cfg(target_os = "macos")]
        let mut opened = Vec::new();
        let mut prefix = PathBuf::new();
        for (depth, part) in parent.iter().enumerate() {
            prefix.push(part);
            #[cfg(target_os = "macos")]
            if depth < shared {
                continue;
            }
            #[cfg(not(target_os = "macos"))]
            let _ = depth;
            let id = *self
                .identities
                .get(&prefix)
                .ok_or_else(|| io::Error::other("unreviewed parent"))?;
            let child = scan::open_directory(&dir, part, id)?;
            #[cfg(target_os = "macos")]
            if depth < PINS {
                let pin = Arc::new(child);
                opened.push(Pin {
                    name: part.to_owned(),
                    id,
                    dir: pin.clone(),
                });
                dir = Parent::Pinned(pin);
                continue;
            }
            dir = Parent::Child(child);
        }
        #[cfg(target_os = "macos")]
        if !opened.is_empty() {
            let mut pins = cached.map_or_else(Vec::new, |c| c.pins[..shared].to_vec());
            pins.append(&mut opened);
            *self.recent.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(Chain { pins }));
        }
        Ok(dir)
    }
}

// Each selected tree has a single landing name. Keep the private
// namespace separate from the two journal files, even for a selection named
// "intent" or "installed". Other jobs use numbered transaction slots.
pub(super) struct Branch {
    pub(super) base: File,
    pub(super) parents: Tree,
    #[cfg(target_os = "macos")]
    pub(super) packed: bool,
    roots: BTreeMap<std::ffi::OsString, Landing>,
    children: BTreeMap<PathBuf, (usize, Option<Stamp>)>,
}

#[derive(Default)]
struct Landing {
    count: usize,
    // Rows are grouped by kind, parent, and name. Keep runs into the
    // checksummed store instead of a second in-memory copy of every path.
    runs: Vec<std::ops::Range<usize>>,
}

pub(super) fn count_children(dir: &File) -> io::Result<usize> {
    count_checked(dir, None)
}

// Recovery and cleanup still need a complete inventory after cancellation.
fn count_checked(dir: &File, cancel: Option<&super::Cancellation>) -> io::Result<usize> {
    let mut count = 0;
    for entry in fs::Dir::read_from(dir)? {
        if let Some(cancel) = cancel {
            cancel.check()?;
        }
        if !matches!(entry?.file_name().to_bytes(), b"." | b"..") {
            count += 1;
        }
    }
    Ok(count)
}

impl Branch {
    pub(super) fn new(dir: &File, names: &[std::ffi::OsString]) -> io::Result<Self> {
        fs::mkdirat(dir, "tree", Mode::from_raw_mode(0o700))?;
        let stamp = scan::lookup(dir, OsStr::new("tree"))?;
        let base = scan::open_directory(dir, OsStr::new("tree"), (stamp.dev, stamp.ino))?;
        Ok(Self {
            base,
            #[cfg(target_os = "macos")]
            packed: false,
            roots: names
                .iter()
                .cloned()
                .map(|n| (n, Landing::default()))
                .collect(),
            parents: Tree::default(),
            children: BTreeMap::new(),
        })
    }

    pub(super) fn check_location(&self, dir: &File) -> io::Result<()> {
        let stamp = scan::lookup(dir, OsStr::new("tree"))?;
        scan::check_dir(&self.base, &stamp)?;
        if stamp.mode != 0o700 {
            return Err(io::Error::other("private tree changed"));
        }
        Ok(())
    }

    pub(super) fn check(&self, dir: &File, roots: usize) -> io::Result<()> {
        self.check_location(dir)?;
        if count_children(&self.base)? != roots {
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
        if !path
            .iter()
            .next()
            .is_some_and(|n| self.roots.contains_key(n))
        {
            return Err(io::Error::other("outside selected tree"));
        }
        self.parents.relative(&self.base, path)
    }

    // A bulk read must start and end on the same attached chain. Opening a
    // fresh descriptor also keeps enumeration off the cached parent's offset.
    #[cfg(target_os = "macos")]
    pub(super) fn open_chain(&self, path: &Path) -> io::Result<(File, Vec<Stamp>)> {
        let changed = || io::Error::other("private ancestor changed");
        let mut parent = &self.base;
        let mut child = None;
        let mut prefix = PathBuf::new();
        let mut versions = Vec::new();
        for part in path.parent().ok_or_else(changed)? {
            prefix.push(part);
            let id = *self.parents.identities.get(&prefix).ok_or_else(changed)?;
            let dir = scan::open_directory(parent, part, id)?;
            let live = scan::metadata(fs::fstat(&dir)?)?;
            if let Some((_, Some(sealed))) = self.children.get(&prefix) {
                if *sealed != live {
                    return Err(changed());
                }
            }
            versions.push(live);
            parent = child.insert(dir);
        }
        Ok((child.ok_or_else(changed)?, versions))
    }

    pub(super) fn validate_child(
        &mut self,
        index: usize,
        path: &Path,
        expected: &Stamp,
        #[cfg(target_os = "macos")] files: (&mut scan::Manifest, &super::Cancellation),
    ) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        let deferred = self.packed && files.0.defer(self, path, expected, files.1)?;
        #[cfg(target_os = "linux")]
        let deferred = false;
        if !deferred {
            let parent = self.parent(path)?;
            let live = scan::lookup(&parent, path.file_name().unwrap())?;
            if live != *expected
                && !(expected.kind == scan::Kind::Dir
                    && (live.kind, live.dev, live.ino, live.mode)
                        == (expected.kind, expected.dev, expected.ino, expected.mode))
            {
                return Err(io::Error::other("private tree entry changed"));
            }
        }
        let root = path.iter().next().unwrap();
        let landing = self.roots.get_mut(root).ok_or(io::ErrorKind::InvalidData)?;
        landing.count += 1;
        // Editing a descendant need not change the root's stamp. Retain
        // the checked rows for the last pass even with one landing name.
        match landing.runs.last_mut() {
            Some(run) if run.end == index => run.end += 1,
            _ => landing.runs.push(index..index + 1),
        }
        if let Some(parent) = self.children.get_mut(path.parent().unwrap()) {
            parent.0 += 1;
        } else if path != Path::new(root) {
            return Err(io::Error::other("missing private parent"));
        }
        if expected.kind == scan::Kind::Dir {
            self.children.insert(path.to_owned(), (0, None));
        }
        Ok(())
    }

    pub(super) fn seal(
        &mut self,
        path: &Path,
        staged: &Stamp,
        src: &Stamp,
        cancel: &super::Cancellation,
    ) -> io::Result<Stamp> {
        let parent = self.parent(path)?;
        let name = path.file_name().unwrap();
        let dir = scan::open_directory(&parent, name, (staged.dev, staged.ino))?;
        if count_checked(&dir, Some(cancel))? != self.children[path].0 {
            return Err(io::Error::other("unexpected private tree entries"));
        }
        finalize(&parent, name, staged, src)?;
        let live = scan::lookup(&parent, name)?;
        scan::check_dir(&dir, &live)?;
        if (live.mode, live.mtime) != (src.mode, src.mtime) {
            return Err(io::Error::other("private directory metadata mismatch"));
        }
        drop(parent);
        self.children.get_mut(path).unwrap().1 = Some(live.clone());
        Ok(live)
    }

    pub(super) fn check_landing(
        &self,
        name: &OsStr,
        staged: &super::store::Store,
        cancel: &super::Cancellation,
    ) -> io::Result<usize> {
        let landing = &self.roots[name];
        let changed = || io::Error::other("sealed private tree changed");
        #[cfg(target_os = "macos")]
        let mut files = scan::Manifest::default();
        for run in &landing.runs {
            for start in run.clone().step_by(256) {
                cancel.check()?;
                for item in staged.page(start, (run.end - start).min(256))? {
                    cancel.check()?;
                    let path = &item.row.path;
                    #[cfg(target_os = "macos")]
                    if self.packed
                        && !self.children.contains_key(path)
                        && files.defer(
                            self,
                            path,
                            item.destination.as_ref().ok_or_else(changed)?,
                            cancel,
                        )?
                    {
                        continue;
                    }
                    let parent = self.parent(path)?;
                    let leaf = path.file_name().ok_or_else(changed)?;
                    let live = scan::lookup(&parent, leaf)?;
                    if let Some((count, sealed)) = self.children.get(path) {
                        if sealed.as_ref() != Some(&live) {
                            return Err(io::Error::other("sealed private directory changed"));
                        }
                        let dir = scan::open_directory(&parent, leaf, (live.dev, live.ino))?;
                        if count_checked(&dir, Some(cancel))? != *count {
                            return Err(changed());
                        }
                    } else if item.destination.as_ref() != Some(&live) {
                        return Err(changed());
                    }
                }
            }
        }
        #[cfg(target_os = "macos")]
        files.finish(self, cancel)?;
        Ok(landing.count)
    }

    // Only before publication. Sealing can have taken away owner write
    // permission. Restore private access only on our exact sealed directories.
    pub(super) fn unseal(
        &self,
        readonly: &[(PathBuf, Stamp)],
        cleanup: &super::journal::Cleanup<'_>,
    ) -> io::Result<()> {
        for (path, stamp) in readonly.iter().rev() {
            cleanup.check()?;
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
            // The group probe changes ctime even when permissions return to
            // 0700. Cancellation before applying attributes needs this version.
            let live = scan::metadata(fs::fstat(&output)?)?;
            let mut probed = actual;
            probed.ctime = live.ctime;
            if live != probed || scan::lookup(dir, slot)? != live {
                return Err(io::Error::other(
                    "private directory changed during group probe",
                ));
            }
            return Ok((output, live));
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
    fn cancelled_inventory_still_allows_cleanup_to_count() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        std::fs::write(temp.path().join("item"), b"x")?;
        let dir = File::open(temp.path())?;
        let cancel = crate::job::Cancellation::default();
        cancel.cancel();
        let err = count_checked(&dir, Some(&cancel)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert_eq!(count_children(&dir)?, 1);
        Ok(())
    }

    #[test]
    fn sibling_folders_with_matching_suffixes_require_live_ancestors() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let base = tmp.path().canonicalize()?;
        let root = Root::open(&base)?;
        let mut tree = Tree::default();
        for dir in ["top", "top/a", "top/a/src", "top/b", "top/b/src"] {
            let path = Path::new(dir);
            std::fs::create_dir(base.join(path))?;
            tree.remember(path, &Root::open(&base.join(path))?.initial)?;
        }
        let a = Path::new("top/a/src/file");
        let b = Path::new("top/b/src/file");
        let left_dir = tree.parent(&root, a)?;
        let right_dir = tree.parent(&root, b)?;
        scan::check_dir(&left_dir, &Root::open(&base.join("top/a/src"))?.initial)?;
        scan::check_dir(&right_dir, &Root::open(&base.join("top/b/src"))?.initial)?;
        let top = tree.parent(&root, Path::new("top/file"))?;
        scan::check_dir(&top, &Root::open(&base.join("top"))?.initial)?;
        std::fs::rename(base.join("top"), base.join("moved"))?;
        symlink("moved", base.join("top"))?;
        assert!(tree.parent(&root, a).is_err());
        std::fs::remove_file(base.join("top"))?;
        std::fs::create_dir(base.join("top"))?;
        std::fs::rename(base.join("moved/a"), base.join("top/a"))?;
        assert!(tree.parent(&root, a).is_err());
        Ok(())
    }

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
