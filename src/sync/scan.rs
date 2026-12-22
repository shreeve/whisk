//! Read one directory at a time. All lookups below a pinned root use a
//! single literal component, and an incomplete listing is never returned.
use super::Scope;
use crate::job::Cancellation;
use rustix::fs::{self, Mode, OFlags};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "macos")]
mod manifest;
#[cfg(target_os = "macos")]
pub(super) use manifest::Manifest;
mod siblings;
pub(super) use siblings::Siblings;

#[cfg(target_os = "macos")]
pub(super) fn inhibit_hydration() -> io::Result<impl Drop> {
    darwin::NoHydration::enter()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Dir,
    File,
    Link,
    Pipe,
    Socket,
    Character,
    Block,
    Special,
}

impl Kind {
    fn from_mode(mode: u32) -> Self {
        match mode & 0o170000 {
            0o040000 => Self::Dir,
            0o100000 => Self::File,
            0o120000 => Self::Link,
            0o010000 => Self::Pipe,
            0o140000 => Self::Socket,
            0o020000 => Self::Character,
            0o060000 => Self::Block,
            _ => Self::Special,
        }
    }

    pub(super) fn skipped(self) -> Option<&'static str> {
        use crate::Skipped;
        match self {
            Self::Dir | Self::File | Self::Link => None,
            Self::Pipe => Some(Skipped::PIPE),
            Self::Socket => Some(Skipped::SOCKET),
            Self::Character => Some(Skipped::CHARACTER),
            Self::Block => Some(Skipped::BLOCK),
            Self::Special => Some(Skipped::OTHER),
        }
    }
}

#[derive(Debug, Clone, Eq)]
pub(super) struct Stamp {
    pub(super) kind: Kind,
    pub(super) dev: u64,
    pub(super) ino: u64,
    pub(super) links: u64,
    pub(super) size: u64,
    pub(super) mode: u32,
    pub(super) mtime: (i64, i64),
    pub(super) ctime: (i64, i64),
    pub(super) target: Option<OsString>,
    // Listing-only negative evidence. statat cannot supply this hint.
    pub(super) plain: bool,
}

impl Stamp {
    // Source aliases outside the selection are never copied. The planner
    // separately checks the mapping and covers every changed destination name.
    pub(super) fn can_pair_file(&self, destination: &Self) -> bool {
        self.kind == Kind::File && destination.kind == Kind::File && self.links >= destination.links
    }

    // Directory setgid controls group inheritance. Never grant setuid or
    // install setgid on a file, even when it currently lacks execute bits.
    pub(super) fn privileged_mode(&self) -> bool {
        self.mode & 0o4000 != 0 || (self.kind != Kind::Dir && self.mode & 0o2000 != 0)
    }
}

impl PartialEq for Stamp {
    fn eq(&self, other: &Self) -> bool {
        let Self {
            kind,
            dev,
            ino,
            links,
            size,
            mode,
            mtime,
            ctime,
            target,
            plain: _,
        } = self;
        (
            *kind, *dev, *ino, *links, *size, *mode, *mtime, *ctime, target,
        ) == (
            other.kind,
            other.dev,
            other.ino,
            other.links,
            other.size,
            other.mode,
            other.mtime,
            other.ctime,
            &other.target,
        )
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Evidence {
    /// Any change while listing is an error.
    Exact,
    /// Take a changing folder as it is.
    Moving,
    /// As above, and find what a folder clone would lose.
    Clone,
}

pub(super) type Entries = Vec<(OsString, Stamp)>;

pub(super) struct Listing<T = Siblings> {
    pub(super) dir: File,
    pub(super) entries: T,
}

#[derive(Debug)]
pub(super) struct Root {
    path: PathBuf,
    pub(super) fd: File,
    pub(super) initial: Stamp,
}

fn changed(name: &OsStr) -> io::Error {
    io::Error::other(format!("item changed during sync scan: {name:?}"))
}

// Only data or timestamp drift on the same single-link regular file can
// qualify for a staging retry. Keep identity and permission changes fatal.
#[derive(Debug)]
struct Edited(Stamp);

impl std::fmt::Display for Edited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("regular file edited during copy")
    }
}

impl std::error::Error for Edited {}

fn drift(name: &OsStr, expected: &Stamp, live: Stamp) -> io::Error {
    if expected.kind == Kind::File
        && expected.links == 1
        && live.kind == Kind::File
        && (expected.dev, expected.ino, expected.mode, expected.links)
            == (live.dev, live.ino, live.mode, live.links)
    {
        io::Error::other(Edited(live))
    } else {
        changed(name)
    }
}

pub(super) fn edit<'a>(error: &'a io::Error, expected: &Stamp) -> Option<&'a Stamp> {
    let live = &error.get_ref()?.downcast_ref::<Edited>()?.0;
    ((expected.dev, expected.ino) == (live.dev, live.ino)).then_some(live)
}

// A transaction left by an interrupted folder job may contain the only
// remaining copy of a displaced object. Never classify it as user data.
fn check_reserved(name: &OsStr) -> io::Result<()> {
    if name.as_bytes().eq_ignore_ascii_case(b".whisk-transaction") {
        return Err(io::Error::other(
            "inspect unfinished .whisk-transaction before comparing",
        ));
    }
    Ok(())
}

/// Whisk's own folder at the top of a home folder or drive. It is never part
/// of a sync, so a sync of the folder around it can leave it in place.
fn is_storage(name: &OsStr) -> bool {
    let name = name.as_bytes().to_ascii_lowercase();
    name.strip_prefix(b".pairsync-recovery")
        .is_some_and(|rest| match rest {
            [] => true,
            [b'-', uid @ ..] => !uid.is_empty() && uid.iter().all(u8::is_ascii_digit),
            _ => false,
        })
}

pub(super) fn check_name(name: &OsStr) -> io::Result<()> {
    if name.as_bytes().contains(&0) || Path::new(name).file_name() != Some(name) {
        return Err(io::Error::other("expected a single sync path component"));
    }
    check_reserved(name)
}

/// Open only the reviewed directory itself. Its children can change its
/// timestamps, size, and link count while the job is in flight.
pub(super) fn open_directory(parent: &File, name: &OsStr, id: (u64, u64)) -> io::Result<File> {
    #[cfg(feature = "profile-sync")]
    crate::profile::count(&crate::profile::OPENS, 1);
    check_name(name)?;
    let dir = open_child(parent, name, OFlags::RDONLY | OFlags::DIRECTORY)?;
    let stamp = metadata(fs::fstat(&dir)?)?;
    if (stamp.dev, stamp.ino) != id || stamp.links == 0 {
        return Err(changed(name));
    }
    Ok(dir)
}

fn device(s: &fs::Stat) -> u64 {
    #[cfg(target_os = "macos")]
    let dev = s.st_dev as u64;
    #[cfg(target_os = "linux")]
    let dev = s.st_dev;
    dev
}

fn timestamp(seconds: i64, nanos: impl TryInto<i64>) -> io::Result<(i64, i64)> {
    let n = nanos
        .try_into()
        .ok()
        .filter(|n| (0..1_000_000_000).contains(n))
        .ok_or_else(|| io::Error::other("invalid file timestamp"))?;
    Ok((seconds, n))
}

pub(super) fn metadata(s: fs::Stat) -> io::Result<Stamp> {
    #[cfg(target_os = "macos")]
    darwin::check_flags(s.st_flags)?;
    // Field widths differ between Darwin and Linux architectures.
    fn links(count: impl Into<u64>) -> u64 {
        count.into()
    }
    #[cfg(target_os = "macos")]
    let mode = u32::from(s.st_mode);
    #[cfg(target_os = "linux")]
    let mode = s.st_mode;
    Ok(Stamp {
        kind: Kind::from_mode(mode),
        dev: device(&s),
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
        plain: false,
    })
}

fn open_child(dir: &File, name: &OsStr, flags: OFlags) -> io::Result<File> {
    let flags = flags | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    #[cfg(target_os = "linux")]
    let fd = fs::openat2(dir, name, flags, Mode::empty(), fs::ResolveFlags::NO_XDEV)?;
    #[cfg(target_os = "macos")]
    let fd = fs::openat(dir, name, flags, Mode::empty())?;
    Ok(fd.into())
}

/// Open a folder below another without following a link in its path.
pub(super) fn open_below(root: &File, path: &Path) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    #[cfg(target_os = "linux")]
    {
        let resolve = fs::ResolveFlags::NO_SYMLINKS | fs::ResolveFlags::BENEATH;
        Ok(fs::openat2(root, path, flags, Mode::empty(), resolve)?.into())
    }
    #[cfg(target_os = "macos")]
    {
        // One lookup covers every component, up to the system path limit.
        match fs::openat(root, path, flags | OFlags::NOFOLLOW_ANY, Mode::empty()) {
            Err(rustix::io::Errno::NAMETOOLONG) => {}
            result => return Ok(result?.into()),
        }
        let mut dir = root.try_clone()?;
        for part in path {
            dir = open_child(&dir, part, flags)?;
        }
        Ok(dir)
    }
}

fn lookup_metadata(dir: &File, name: &OsStr) -> io::Result<Stamp> {
    // O_PATH checks NO_XDEV even for same-device bind mounts and never
    // opens a device or FIFO for data.
    #[cfg(target_os = "linux")]
    let stat = fs::fstat(open_child(dir, name, OFlags::PATH)?)?;
    #[cfg(target_os = "macos")]
    let stat = fs::statat(dir, name, fs::AtFlags::SYMLINK_NOFOLLOW)?;
    metadata(stat)
}

pub(super) fn lookup(dir: &File, name: &OsStr) -> io::Result<Stamp> {
    #[cfg(feature = "profile-sync")]
    crate::profile::count(&crate::profile::LOOKUPS, 1);
    let mut item = lookup_metadata(dir, name)?;
    if item.kind == Kind::Link {
        let bytes = fs::readlinkat(dir, name, Vec::new())?.into_bytes();
        if lookup_metadata(dir, name)? != item {
            return Err(changed(name));
        }
        item.target = Some(OsString::from_vec(bytes));
    }
    Ok(item)
}

/// Only absence of the reviewed entry is a skip. Errors reading a link,
/// an inaccessible volume, and a replacement at the same name are distinct.
pub(super) fn source_present(dir: &File, name: &OsStr, expected: &Stamp) -> io::Result<bool> {
    match lookup(dir, name) {
        Ok(live) if live == *expected => Ok(true),
        Ok(live)
            if expected.kind == Kind::Dir
                && live.kind == Kind::Dir
                && (live.dev, live.ino, live.mode)
                    == (expected.dev, expected.ino, expected.mode) =>
        {
            Ok(true)
        }
        Ok(live) => Err(drift(name, expected, live)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => match lookup_metadata(dir, name) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
            Ok(_) => Err(changed(name)),
        },
        Err(e) => Err(e),
    }
}

impl Root {
    pub(super) fn pin(&self) -> io::Result<Self> {
        Ok(Self {
            path: self.path.clone(),
            fd: self.fd.try_clone()?,
            initial: self.initial.clone(),
        })
    }

    pub(super) fn open(path: &Path) -> io::Result<Self> {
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
                check_reserved(component.as_os_str())?;
                fd = fs::openat(&fd, component.as_os_str(), flags, Mode::empty())?;
            }
        }
        let initial = metadata(fs::fstat(&fd)?)?;
        if initial.links == 0 {
            return Err(changed(path.as_os_str()));
        }
        Ok(Self {
            path: path.to_owned(),
            fd: fd.into(),
            initial,
        })
    }

    pub(super) fn check_pair(&self, other: &Self) -> io::Result<()> {
        self.check_mount(other)?;
        self.require_outside(other)?;
        other.require_outside(self)
    }

    /// Whisk's storage can be inside this folder, such as in a home folder,
    /// if nothing in the sync can reach it. The reverse is never allowed.
    pub(super) fn check_storage(&self, storage: &Self, scope: &Scope) -> io::Result<()> {
        self.check_mount(storage)?;
        self.require_outside(storage)?;
        let Some((top, direct)) = storage.top_below(self)? else {
            return Ok(());
        };
        let ignored = storage.path.file_name().is_some_and(is_storage);
        let reached = match scope {
            Scope::All => !ignored,
            // Listings omit the folder, but a selection can name it.
            Scope::Selected(_) if ignored && !direct => false,
            Scope::Selected(names) => {
                let mut found = false;
                for name in names {
                    match lookup_metadata(&self.fd, name) {
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        item => found |= item.map(|i| (i.dev, i.ino))? == top,
                    }
                }
                found
            }
        };
        if reached {
            return Err(io::Error::other(
                "This sync would include Whisk’s recovery folder. Choose a narrower selection.",
            ));
        }
        Ok(())
    }

    /// The child of `root` that leads here, and whether that is this folder.
    fn top_below(&self, root: &Self) -> io::Result<Option<((u64, u64), bool)>> {
        let mut dir = self.fd.try_clone()?;
        let start = (self.initial.dev, self.initial.ino);
        let mut id = start;
        loop {
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
            dir = fs::openat(&dir, "..", flags, Mode::empty())?.into();
            let parent = fs::fstat(&dir)?;
            let next = (device(&parent), parent.st_ino);
            if next == id {
                return Ok(None);
            }
            if next == (root.initial.dev, root.initial.ino) {
                return Ok(Some((id, id == start)));
            }
            id = next;
        }
    }

    fn check_mount(&self, other: &Self) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        let _ = other;
        // A bind mount can hide the original parent from "..". Same-device
        // roots on different mounts cannot prove disjoint ancestry this way.
        #[cfg(target_os = "linux")]
        if self.initial.dev == other.initial.dev {
            let mount = |dir: &File| -> io::Result<u64> {
                let mask = fs::StatxFlags::MNT_ID;
                let stat = fs::statx(dir, "", fs::AtFlags::EMPTY_PATH, mask)?;
                if stat.stx_mask & mask.bits() == 0 {
                    return Err(io::Error::other("cannot verify sync root mount"));
                }
                Ok(stat.stx_mnt_id)
            };
            if mount(&self.fd)? != mount(&other.fd)? {
                return Err(io::Error::other(
                    "possible bind mount overlap of sync roots",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn require_outside(&self, peer: &Self) -> io::Result<()> {
        let mut dir = self.fd.try_clone()?;
        let mut id = (self.initial.dev, self.initial.ino);
        loop {
            if id == (peer.initial.dev, peer.initial.ino) {
                return Err(io::Error::other(
                    "One folder is inside the other. Choose two separate folders.",
                ));
            }
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
            dir = fs::openat(&dir, "..", flags, Mode::empty())?.into();
            let parent = fs::fstat(&dir)?;
            let next = (device(&parent), parent.st_ino);
            if next == id {
                break;
            }
            id = next;
        }
        Ok(())
    }

    pub(super) fn revalidate(&self) -> io::Result<()> {
        if Self::open(&self.path)?.initial != self.initial {
            return Err(changed(self.path.as_os_str()));
        }
        Ok(())
    }

    /// For the end of a pass. When a drive goes away, its items only look as
    /// if they had vanished one by one.
    pub(super) fn still_there(&self) -> io::Result<()> {
        self.check_identity().map_err(|_| {
            io::Error::other(format!(
                "{} is no longer there. Its drive may have been disconnected.",
                self.path.display()
            ))
        })
    }

    // Publishing children changes a directory's timestamps and entry count.
    // Its name must still resolve to the pinned directory.
    pub(super) fn check_identity(&self) -> io::Result<()> {
        // The root path was validated at open. Darwin can recheck every
        // component in a single lookup, including intermediate symlinks.
        #[cfg(target_os = "macos")]
        let live = {
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW_ANY;
            match fs::open(&self.path, flags, Mode::empty()) {
                Ok(fd) => metadata(fs::fstat(fd)?)?,
                Err(rustix::io::Errno::NAMETOOLONG) => Self::open(&self.path)?.initial,
                Err(e) => return Err(e.into()),
            }
        };
        #[cfg(target_os = "linux")]
        let live = Self::open(&self.path)?.initial;
        if live.links == 0 || (live.dev, live.ino) != (self.initial.dev, self.initial.ino) {
            return Err(changed(self.path.as_os_str()));
        }
        Ok(())
    }

    fn check_device(&self, item: &Stamp, name: &OsStr) -> io::Result<()> {
        if item.dev != self.initial.dev {
            return Err(io::Error::other(format!(
                "mount boundary in sync tree: {name:?}"
            )));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn list(
        &self,
        rel: &Path,
        expected: &Stamp,
        cancel: &Cancellation,
    ) -> io::Result<Listing<Entries>> {
        let listing = self.list_sorted(rel, expected, cancel, &tempfile::tempfile)?;
        let mut entries = Vec::new();
        listing.entries.chunks(256, |page| {
            entries.extend_from_slice(page);
            Ok(())
        })?;
        Ok(Listing {
            dir: listing.dir,
            entries,
        })
    }

    pub(super) fn scratch(&self) -> io::Result<File> {
        let path = std::env::temp_dir().canonicalize()?;
        Self::open(&path)?.require_outside(self)?;
        tempfile::tempfile_in(path)
    }

    pub(super) fn list_sorted(
        &self,
        rel: &Path,
        expected: &Stamp,
        cancel: &Cancellation,
        scratch: &dyn Fn() -> io::Result<File>,
    ) -> io::Result<Listing> {
        #[cfg(feature = "profile-sync")]
        crate::profile::count(&crate::profile::LISTINGS, 1);
        #[cfg(feature = "profile-sync")]
        let _timer = crate::profile::Timer::start(&crate::profile::LIST_NS);
        cancel.check()?;
        // A dup would share the root's enumeration offset with other listings.
        let flags = OFlags::RDONLY | OFlags::DIRECTORY;
        let (dir, actual) = if rel.as_os_str().is_empty() {
            let dir = open_child(&self.fd, OsStr::new("."), flags)?;
            let actual = metadata(fs::fstat(&dir)?)?;
            (dir, actual)
        } else {
            for part in rel.as_os_str().as_bytes().split(|&b| b == b'/') {
                check_name(OsStr::from_bytes(part))?;
            }
            let dir = open_below(&self.fd, rel)?;
            let actual = metadata(fs::fstat(&dir)?)?;
            self.check_device(&actual, rel.as_os_str())?;
            (dir, actual)
        };
        if actual != *expected {
            return Err(changed(rel.as_os_str()));
        }
        self.read_sorted(dir, expected, cancel, scratch)
    }

    pub(super) fn reopen(&self, rel: &Path) -> io::Result<File> {
        if rel.as_os_str().is_empty() {
            return self.fd.try_clone();
        }
        open_below(&self.fd, rel)
    }

    /// Visit a folder's entries as they are now, in no particular order.
    /// Here `plain` means that a clone of the file would keep everything.
    pub(super) fn each(
        &self,
        rel: &Path,
        expected: &Stamp,
        cancel: &Cancellation,
        visit: &mut dyn FnMut(&OsStr, Stamp) -> io::Result<()>,
    ) -> io::Result<()> {
        let dir = open_below(&self.fd, rel)?;
        let live = metadata(fs::fstat(&dir)?)?;
        if (live.dev, live.ino) != (expected.dev, expected.ino) {
            return Err(io::ErrorKind::NotFound.into());
        }
        self.entries(&dir, cancel, Evidence::Clone, visit)
    }

    /// List a folder as it is now. Its contents may still be changing, so
    /// only its identity has to match the name found in its parent.
    pub(super) fn list_now(
        &self,
        rel: &Path,
        expected: &Stamp,
        cancel: &Cancellation,
        scratch: &dyn Fn() -> io::Result<File>,
    ) -> io::Result<Listing> {
        #[cfg(feature = "profile-sync")]
        crate::profile::count(&crate::profile::LISTINGS, 1);
        #[cfg(feature = "profile-sync")]
        let _timer = crate::profile::Timer::start(&crate::profile::LIST_NS);
        let dir = if rel.as_os_str().is_empty() {
            open_child(
                &self.fd,
                OsStr::new("."),
                OFlags::RDONLY | OFlags::DIRECTORY,
            )?
        } else {
            open_below(&self.fd, rel)?
        };
        let live = metadata(fs::fstat(&dir)?)?;
        self.check_device(&live, rel.as_os_str())?;
        if (live.dev, live.ino) != (expected.dev, expected.ino) || live.links == 0 {
            return Err(io::ErrorKind::NotFound.into());
        }
        let mut entries = Siblings::default();
        self.entries(&dir, cancel, Evidence::Moving, &mut |name, item| {
            entries.push(name.to_owned(), item, scratch, cancel)
        })?;
        entries.finish(scratch, cancel)?;
        Ok(Listing { dir, entries })
    }

    // An approved folder pins identity and mode. Its first inventory pins
    // the listing version when enumeration starts, including after a wait
    // for the receiver. Use the already checked parent for the open.
    pub(super) fn list_live(
        &self,
        parent: &File,
        name: &OsStr,
        expected: &Stamp,
        cancel: &Cancellation,
        scratch: &dyn Fn() -> io::Result<File>,
    ) -> io::Result<Option<Listing>> {
        #[cfg(feature = "profile-sync")]
        crate::profile::count(&crate::profile::LISTINGS, 1);
        #[cfg(feature = "profile-sync")]
        let _timer = crate::profile::Timer::start(&crate::profile::LIST_NS);
        cancel.check()?;
        check_name(name)?;
        let dir = match open_child(parent, name, OFlags::RDONLY | OFlags::DIRECTORY) {
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && !source_present(parent, name, expected)? =>
            {
                return Ok(None)
            }
            result => result?,
        };
        let live = metadata(fs::fstat(&dir)?)?;
        if expected.kind != Kind::Dir
            || live.links == 0
            || (live.dev, live.ino, live.mode) != (expected.dev, expected.ino, expected.mode)
        {
            return Err(changed(name));
        }
        let listing = self.read_sorted(dir, &live, cancel, scratch)?;
        check_dir(&listing.dir, &live)?;
        Ok(Some(listing))
    }

    fn read_sorted(
        &self,
        dir: File,
        expected: &Stamp,
        cancel: &Cancellation,
        scratch: &dyn Fn() -> io::Result<File>,
    ) -> io::Result<Listing> {
        let mut entries = Siblings::default();
        self.entries(&dir, cancel, Evidence::Exact, &mut |name, item| {
            entries.push(name.to_owned(), item, scratch, cancel)
        })?;
        cancel.check()?;
        check_dir(&dir, expected)?;
        entries.finish(scratch, cancel)?;
        Ok(Listing { dir, entries })
    }

    fn entries(
        &self,
        dir: &File,
        cancel: &Cancellation,
        evidence: Evidence,
        visit: &mut dyn FnMut(&OsStr, Stamp) -> io::Result<()>,
    ) -> io::Result<()> {
        let moving = evidence != Evidence::Exact;
        let mut add = |name: &OsStr, packed: Option<Stamp>| -> io::Result<()> {
            cancel.check()?;
            if is_storage(name) {
                return Ok(());
            }
            check_name(name)?;
            let item = match packed {
                Some(item) => item,
                None => match lookup(dir, name) {
                    Err(e) if moving && e.kind() == io::ErrorKind::NotFound => return Ok(()),
                    item => item?,
                },
            };
            self.check_device(&item, name)?;
            if item.links == 0 {
                return if moving { Ok(()) } else { Err(changed(name)) };
            }
            visit(name, item)
        };
        #[cfg(target_os = "macos")]
        let packed = darwin::list(dir, cancel, evidence == Evidence::Clone, &mut add)?;
        #[cfg(target_os = "linux")]
        let packed = false;
        if !packed {
            for entry in fs::Dir::read_from(dir)? {
                let entry = entry?;
                let bytes = entry.file_name().to_bytes();
                if !matches!(bytes, b"." | b"..") {
                    add(OsStr::from_bytes(bytes), None)?;
                }
            }
        }
        cancel.check()
    }
}

#[derive(Debug)]
pub(super) struct ListingChanged;

impl std::fmt::Display for ListingChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("directory changed during sync scan")
    }
}

impl std::error::Error for ListingChanged {}

pub(super) fn check_dir(dir: &File, expected: &Stamp) -> io::Result<()> {
    let live = metadata(fs::fstat(dir)?)?;
    if expected.kind != Kind::Dir || live != *expected {
        if expected.kind == Kind::Dir
            && live.kind == Kind::Dir
            && live.links > 0
            && (live.dev, live.ino, live.mode) == (expected.dev, expected.ino, expected.mode)
        {
            return Err(io::Error::other(ListingChanged));
        }
        return Err(io::Error::other(
            "directory identity or permissions changed during sync scan",
        ));
    }
    Ok(())
}

/// Open a file as it is now, without following a link or waiting on a pipe.
pub(super) fn open_file(dir: &File, name: &OsStr) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Ok(fs::openat(dir, name, flags, Mode::empty())?.into())
}

pub(super) fn open_regular(dir: &File, name: &OsStr, expected: &Stamp) -> io::Result<File> {
    check_name(name)?;
    let live = lookup(dir, name)?;
    if expected.kind != Kind::File || live != *expected {
        return Err(drift(name, expected, live));
    }
    let file = open_child(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOCTTY | OFlags::NONBLOCK,
    )?;
    if metadata(fs::fstat(&file)?)? != *expected {
        // Distinguish an unlink between open and fstat from a stale version.
        let live = lookup_metadata(dir, name)?;
        return Err(drift(name, expected, live));
    }
    Ok(file)
}

pub(super) fn check_regular(
    dir: &File,
    name: &OsStr,
    file: &File,
    expected: &Stamp,
) -> io::Result<()> {
    check_name(name)?;
    if expected.kind != Kind::File
        || metadata(fs::fstat(file)?)? != *expected
        || lookup(dir, name)? != *expected
    {
        return Err(changed(name));
    }
    Ok(())
}

pub(super) fn source_after_read(
    dir: &File,
    name: &OsStr,
    file: &File,
    expected: &Stamp,
) -> io::Result<bool> {
    let actual = metadata(fs::fstat(file)?)?;
    if !source_present(dir, name, expected)? {
        return Ok(false);
    }
    if actual != *expected {
        return Err(changed(name));
    }
    Ok(true)
}

// The raw join found no literal destination entry. A successful lookup
// means the receiver resolves a different spelling (or the listing changed).
// Use the directory's own equivalence rules, including per-directory Linux
// casefolding, without following links or opening payloads.
pub(super) fn check_unmatched_name(dir: &File, name: &OsStr) -> io::Result<()> {
    check_name(name)?;
    match lookup_metadata(dir, name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(io::Error::other(format!("sync name collision: {name:?}"))),
    }
}

pub(super) fn check_aliases(
    left: &[(OsString, Stamp)],
    right: &[(OsString, Stamp)],
    cancel: &Cancellation,
) -> io::Result<()> {
    cancel.check()?;
    #[cfg(target_os = "macos")]
    {
        // Lowercase ASCII is already its own comparison key. Check the
        // complete union: a Unicode name can fold to an ASCII spelling.
        if left.iter().chain(right).all(|(name, _)| {
            name.as_bytes()
                .iter()
                .all(|b| b.is_ascii() && !b.is_ascii_uppercase())
        }) {
            return Ok(());
        }
        let mut names = std::collections::HashMap::with_capacity(left.len().max(right.len()));
        // Exact matches have the same folded key. Walk the sorted listings
        // together so even an expensive Unicode key is computed only once.
        let mut other_side = left.iter().peekable();
        let unique_right = right.iter().filter(|(name, _)| {
            while other_side
                .next_if(|(left_name, _)| left_name < name)
                .is_some()
            {}
            other_side
                .next_if(|(left_name, _)| left_name == name)
                .is_none()
        });
        for (name, _) in left.iter().chain(unique_right) {
            cancel.check()?;
            if let Some(other) = names.insert(darwin::key(name)?, name) {
                if other != name {
                    return Err(io::Error::other(format!(
                        "sync name collision: {other:?} and {name:?}"
                    )));
                }
            }
        }
    }
    // Linux uses check_unmatched_name at the join, where the receiver's
    // directory descriptor is available even across spilled windows.
    #[cfg(target_os = "linux")]
    let _ = (left, right);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;

    /// Isolate worker scaling on known, independent sibling directories.
    /// Excludes parent discovery, queues, planner joins, and review storage.
    #[test]
    #[ignore = "disposable listing worker comparison"]
    fn measure_listing_workers() -> io::Result<()> {
        for (dirs, files) in [(256, 64), (2048, 8)] {
            let temp = tempfile::tempdir()?;
            let base = temp.path().canonicalize()?;
            for i in 0..dirs {
                let dir = base.join(format!("dir-{i:04}"));
                fs::create_dir(&dir)?;
                for j in 0..files {
                    File::create(dir.join(format!("file-{j:03}")))?;
                }
            }
            let cancel = Cancellation::default();
            let root = Root::open(&base)?;
            let parents = root.list(Path::new(""), &root.initial, &cancel)?.entries;
            assert_eq!(parents.len(), dirs);
            let mut samples = [Vec::new(), Vec::new(), Vec::new()];
            for round in 0..7 {
                for offset in 0..3 {
                    let index = (round + offset) % 3;
                    let threads = 1 << index;
                    let start = std::time::Instant::now();
                    std::thread::scope(|scope| {
                        for lane in 0..threads {
                            let jobs = parents.iter().skip(lane).step_by(threads);
                            let (root, cancel) = (&root, &cancel);
                            scope.spawn(move || {
                                #[cfg(target_os = "macos")]
                                let _policy = inhibit_hydration().unwrap();
                                for (name, stamp) in jobs {
                                    let listing =
                                        root.list(Path::new(name), stamp, cancel).unwrap();
                                    assert_eq!(listing.entries.len(), files);
                                    assert!(listing
                                        .entries
                                        .iter()
                                        .all(|(_, s)| s.kind == Kind::File && s.size == 0));
                                }
                            });
                        }
                    });
                    if round > 0 {
                        samples[index].push(start.elapsed());
                    }
                }
            }
            for (i, times) in samples.iter_mut().enumerate() {
                times.sort_unstable();
                let median = (times[2] + times[3]) / 2;
                println!("{dirs} x {files}, {} threads: {median:?} {times:?}", 1 << i);
            }
        }
        Ok(())
    }

    #[test]
    fn identifies_devices_from_mode_without_opening_them() {
        for (mode, label) in [
            (0o020600, "character device"),
            (0o060660, "block device"),
            (0o010644, "named pipe"),
            (0o140777, "Unix socket"),
        ] {
            assert_eq!(Kind::from_mode(mode).skipped(), Some(label));
        }
    }

    #[test]
    fn repeat_listings_match_individual_lookups() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        fs::create_dir_all(base.join("sub/hidden"))?;
        for n in 0..640 {
            fs::write(base.join(format!("payload {n}")), n.to_string())?;
        }
        fs::hard_link(base.join("payload 0"), base.join("alias"))?;
        symlink("//missing/./child", base.join("link"))?;
        let _socket = UnixListener::bind(base.join("socket"))?;
        let root = Root::open(&base)?;
        let cancel = Cancellation::default();
        let list = || root.list(Path::new(""), &root.initial, &cancel);
        let first = list()?;
        assert_eq!(first.entries.len(), 644);
        assert_eq!(first.entries, list()?.entries);
        let entry = |name: &str| &first.entries.iter().find(|e| e.0 == name).unwrap().1;
        assert_eq!(entry("alias").links, 2);
        assert!(first.entries.windows(2).all(|pair| pair[0].0 < pair[1].0));
        for (name, stamp) in &first.entries {
            match stamp.kind {
                Kind::Link => assert_eq!(
                    stamp.target.as_deref(),
                    Some(OsStr::new("//missing/./child"))
                ),
                Kind::File | Kind::Dir => assert_eq!(*stamp, lookup(&first.dir, name)?),
                _ => assert!(open_regular(&first.dir, name, stamp).is_err()),
            }
        }
        assert_eq!(entry("link").kind, Kind::Link);
        assert_eq!(entry("socket").kind, Kind::Socket);
        Ok(())
    }

    #[test]
    fn unlinked_open_input_is_missing_but_a_replacement_is_stale() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = File::open(temp.path())?;
        let name = OsStr::new("input");
        let path = temp.path().join(name);
        fs::write(&path, b"source")?;
        let stamp = lookup(&dir, name)?;
        let file = open_regular(&dir, name, &stamp)?;
        fs::remove_file(&path)?;
        assert!(!source_after_read(&dir, name, &file, &stamp)?);
        fs::write(&path, b"source")?;
        assert!(source_after_read(&dir, name, &file, &stamp).is_err());
        Ok(())
    }

    #[test]
    fn checks_the_descriptor_and_the_name() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        fs::write(base.join("data"), b"old")?;
        fs::write(base.join("other"), b"new")?;
        let root = Root::open(&base)?;
        let name = OsStr::new("data");
        let other = OsStr::new("other");
        let stamp = lookup(&root.fd, name)?;
        let file = open_regular(&root.fd, name, &stamp)?;
        check_regular(&root.fd, name, &file, &stamp)?;
        assert!(check_regular(&root.fd, other, &file, &stamp).is_err());
        assert!(check_regular(&root.fd, name, &File::open(base.join(other))?, &stamp).is_err());
        assert!(open_regular(&root.fd, OsStr::new("./data"), &stamp).is_err());
        fs::write(base.join(name), b"longer")?;
        assert!(check_regular(&root.fd, name, &file, &stamp).is_err());
        assert!(open_regular(&root.fd, name, &stamp).is_err());
        Ok(())
    }

    #[test]
    fn storage_can_be_inside_a_folder_only_if_the_sync_cannot_reach_it() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let home = base.join("home");
        for dir in ["Desktop", "Library/Recovery", ".pairsync-recovery/x"] {
            fs::create_dir_all(home.join(dir))?;
        }
        let root = |path: &str| Root::open(&base.join(path));
        let only = |names: &[&str]| Scope::Selected(names.iter().map(OsString::from).collect());
        let (top, home) = (root("home")?, home.as_path());
        let own = root("home/.pairsync-recovery")?;
        for scope in [Scope::All, only(&["Desktop", "missing"])] {
            top.check_storage(&own, &scope)?;
            root("")?.check_storage(&own, &scope)?;
        }
        root("")?.check_storage(&own, &only(&["home"]))?;
        assert!(top
            .check_storage(&own, &only(&[".pairsync-recovery"]))
            .is_err());
        let other = root("home/Library/Recovery")?;
        top.check_storage(&other, &only(&["Desktop", "missing"]))?;
        assert!(top.check_storage(&other, &only(&["Library"])).is_err());
        assert!(top.check_storage(&other, &Scope::All).is_err());
        for inside in [&own.path, &own.path.join("x")] {
            assert!(Root::open(inside)?
                .check_storage(&own, &Scope::All)
                .is_err());
        }

        // No listing ever includes the folder. Similar names are user data.
        fs::create_dir(home.join(".pairsync-recovery-501"))?;
        fs::create_dir(home.join(".pairsync-recovery-old"))?;
        let top = Root::open(home)?;
        let list = top.list(Path::new(""), &top.initial, &Cancellation::default())?;
        let mut names: Vec<_> = list.entries.iter().map(|e| e.0.to_owned()).collect();
        names.sort();
        assert_eq!(names, [".pairsync-recovery-old", "Desktop", "Library"]);
        Ok(())
    }

    #[test]
    fn rejects_escaped_or_substituted_directories() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let tree = base.join("tree");
        fs::create_dir_all(tree.join("sub"))?;
        let root = Root::open(&tree)?;
        let sub = Root::open(&tree.join("sub"))?;
        let cancel = Cancellation::default();
        assert!(sub.check_pair(&root).is_err());
        for rel in ["sub/", "sub/.", "../tree/sub", "/sub"] {
            assert!(root.list(Path::new(rel), &sub.initial, &cancel).is_err());
        }
        fs::rename(tree.join("sub"), base.join("moved"))?;
        symlink("../moved", tree.join("sub"))?;
        let moved = Root::open(&base.join("moved"))?;
        assert!(root
            .list(Path::new("sub"), &moved.initial, &cancel)
            .is_err());
        assert!(sub.revalidate().is_err());
        assert!(check_dir(&root.fd, &moved.initial).is_err());
        fs::create_dir(tree.join("extra"))?;
        assert!(check_dir(&root.fd, &root.initial).is_err());
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn detects_a_folded_collision_beyond_32768_matching_names() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let stamp = Root::open(&temp.path().canonicalize()?)?.initial;
        let cancel = Cancellation::default();
        let mut left: Entries = (0..32_769)
            .map(|n| (format!("File-{n:05}").into(), stamp.clone()))
            .collect();
        let mut right = left.clone();
        left.push(("z-café".into(), stamp.clone()));
        right.push(("z-cafe\u{301}".into(), stamp));
        assert!(check_aliases(&left, &right, &cancel).is_err());
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn checks_aliases_across_and_within_listings() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let stamp = Root::open(&temp.path().canonicalize()?)?.initial;
        let cancel = Cancellation::default();
        for (a, b) in [("Foo", "foo"), ("é", "e\u{301}"), ("k", "K")] {
            let mut left = vec![(OsString::from(a), stamp.clone())];
            let right = vec![(OsString::from(b), stamp.clone())];
            check_aliases(&left, &left, &cancel)?;
            assert!(check_aliases(&left, &right, &cancel).is_err());
            left.extend(right);
            assert!(check_aliases(&left, &[], &cancel).is_err());
        }
        Ok(())
    }
}
