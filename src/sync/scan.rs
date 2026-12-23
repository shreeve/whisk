//! Read one directory at a time, below a root that stays the same folder.
//! No path is ever followed through a link.
use crate::job::Cancellation;
use rustix::fs::{self, Mode, OFlags};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

#[cfg(target_os = "macos")]
mod darwin;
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
    /// Only the name is on this Mac. The contents are in iCloud.
    Evicted,
}

impl Kind {
    /// Every kind, to read one back from its number.
    pub(super) const ALL: [Self; 9] = [
        Self::Dir,
        Self::File,
        Self::Link,
        Self::Pipe,
        Self::Socket,
        Self::Character,
        Self::Block,
        Self::Special,
        Self::Evicted,
    ];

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
            Self::Evicted => Some(Skipped::EVICTED),
        }
    }
}

/// One item as it was found on disk.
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
    // Set only by a folder listing: the file has no details to compare, or,
    // from `Root::each`, a clone would keep them all. A single lookup cannot
    // tell, so equality ignores it.
    pub(super) plain: bool,
}

impl Stamp {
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

/// What a listing's `plain` should answer.
#[derive(Clone, Copy, PartialEq)]
enum Evidence {
    /// Find whether a file has any details to compare.
    Details,
    /// Find what a folder clone would lose.
    Clone,
}

pub(super) type Entries = Vec<(OsString, Stamp)>;

pub(super) struct Listing<T = Siblings> {
    pub(super) dir: File,
    pub(super) entries: T,
}

/// A folder that a job works in, held open.
#[derive(Debug)]
pub(super) struct Root {
    path: PathBuf,
    pub(super) fd: File,
    pub(super) initial: Stamp,
}

fn changed(name: &OsStr) -> io::Error {
    io::Error::other(format!("item changed during sync scan: {name:?}"))
}

/// Every part of a relative path is one plain name.
pub(super) fn check_path(path: &Path) -> io::Result<()> {
    path.as_os_str()
        .as_bytes()
        .split(|&b| b == b'/')
        .try_for_each(|part| check_name(OsStr::from_bytes(part)))
}

pub(super) fn check_name(name: &OsStr) -> io::Result<()> {
    if name.as_bytes().contains(&0) || Path::new(name).file_name() != Some(name) {
        return Err(io::Error::other("expected one plain name, not a path"));
    }
    Ok(())
}

/// Open only the reviewed directory itself. Its children can change its
/// timestamps, size, and link count while the job is in flight.
pub(super) fn open_directory(parent: &File, name: &OsStr, id: (u64, u64)) -> io::Result<File> {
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
    let evicted = darwin::is_evicted(s.st_flags)?;
    #[cfg(target_os = "linux")]
    let evicted = false;
    // Field widths differ between Darwin and Linux architectures.
    fn links(count: impl Into<u64>) -> u64 {
        count.into()
    }
    #[cfg(target_os = "macos")]
    let mode = u32::from(s.st_mode);
    #[cfg(target_os = "linux")]
    let mode = s.st_mode;
    Ok(Stamp {
        kind: if evicted {
            Kind::Evicted
        } else {
            Kind::from_mode(mode)
        },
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

/// Whether a name exists, whatever it is. Any doubt is an error.
pub(super) fn exists(dir: &File, name: &OsStr) -> io::Result<bool> {
    match fs::statat(dir, name, fs::AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(true),
        Err(rustix::io::Errno::NOENT) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// What a volume keeps of a file's date and permissions.
#[derive(Clone, Copy, Debug)]
pub(super) struct Keeps {
    /// Nanoseconds between two dates that it can tell apart.
    pub(super) tick: i64,
    pub(super) modes: bool,
}

impl Keeps {
    /// The part that both volumes keep.
    pub(super) fn and(self, other: Self) -> Self {
        Self {
            tick: self.tick.max(other.tick),
            modes: self.modes && other.modes,
        }
    }

    pub(super) fn same_mode(self, a: &Stamp, b: &Stamp) -> bool {
        !self.modes || a.mode == b.mode
    }

    /// The same date, once cut to what both sides can hold.
    pub(super) fn same_date(self, a: &Stamp, b: &Stamp) -> bool {
        const SECOND: i64 = 1_000_000_000;
        let cut = |(s, n): (i64, i64)| match self.tick {
            tick if tick < SECOND => (s, n - n % tick.max(1)),
            tick => (s.div_euclid(tick / SECOND), 0),
        };
        cut(a.mtime) == cut(b.mtime)
    }
}

impl Root {
    pub(super) fn keeps(&self) -> Keeps {
        // Whole seconds are safe to compare on every other kind of volume,
        // such as Mac OS Extended or a network drive.
        let mut keeps = Keeps {
            tick: 1_000_000_000,
            modes: true,
        };
        let Ok(volume) = fs::fstatfs(&self.fd) else {
            return keeps;
        };
        #[cfg(target_os = "macos")]
        {
            let name = volume.f_fstypename.map(|c| c as u8);
            match name.split(|&c| c == 0).next() {
                Some(b"apfs") => keeps.tick = 1,
                Some(b"exfat") => (keeps.tick, keeps.modes) = (10_000_000, false),
                Some(b"msdos") => (keeps.tick, keeps.modes) = (2_000_000_000, false),
                _ => {}
            }
        }
        #[cfg(target_os = "linux")]
        match volume.f_type as u32 {
            // ext4, Btrfs, XFS, F2FS, ZFS, tmpfs
            0xef53 | 0x9123_683e | 0x5846_5342 | 0xf2f5_2010 | 0x2fc1_2fc1 | 0x0102_1994 => {
                keeps.tick = 1;
            }
            0x2011_bab0 => (keeps.tick, keeps.modes) = (10_000_000, false), // exFAT
            0x4d44 => (keeps.tick, keeps.modes) = (2_000_000_000, false),   // FAT
            _ => {}
        }
        keeps
    }
}

/// How a volume tells names apart.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Names {
    /// A listing for another computer, which compares the names itself.
    Unchecked,
    /// Accents have several spellings, but case counts.
    Cased,
    Caseless,
}

impl Root {
    pub(super) fn names(&self) -> Names {
        #[cfg(target_os = "macos")]
        {
            const CASE_SENSITIVE: libc::c_int = 11; // _PC_CASE_SENSITIVE
            use std::os::fd::AsRawFd;
            // SAFETY: a query on a live descriptor.
            if unsafe { libc::fpathconf(self.fd.as_raw_fd(), CASE_SENSITIVE) } == 1 {
                return Names::Cased;
            }
        }
        Names::Caseless
    }

    /// Wait until everything written to this volume is on the disk.
    pub(super) fn flush(&self) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        {
            const FULLSYNC_AND_WAIT: libc::c_int = 1 | 2; // sys/fsctl.h
            extern "C" {
                fn fsync_volume_np(fd: libc::c_int, flags: libc::c_int) -> libc::c_int;
            }
            use std::os::fd::AsRawFd;
            // SAFETY: a scalar call on a live descriptor.
            if unsafe { fsync_volume_np(self.fd.as_raw_fd(), FULLSYNC_AND_WAIT) } != 0 {
                let error = io::Error::last_os_error();
                if lost_data(&error) {
                    return Err(error);
                }
            }
        }
        #[cfg(target_os = "linux")]
        fs::syncfs(&self.fd)?;
        Ok(())
    }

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
        if self.is_within(&[other.id()])? || other.is_within(&[self.id()])? {
            return Err(io::Error::other(
                "One folder is inside the other. Choose two separate folders.",
            ));
        }
        Ok(())
    }

    /// A copy only adds names, so just the selected folders must not contain
    /// the destination.
    pub(super) fn check_copy(&self, destination: &Self, names: &[OsString]) -> io::Result<()> {
        self.check_mount(destination)?;
        let found = names.iter().filter_map(|n| lookup(&self.fd, n).ok());
        let ids: Vec<_> = found.map(|s| (s.dev, s.ino)).collect();
        if destination.is_within(&ids)? {
            return Err(io::Error::other("A folder cannot be copied into itself."));
        }
        Ok(())
    }

    fn id(&self) -> (u64, u64) {
        (self.initial.dev, self.initial.ino)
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

    /// Whether this is one of those folders, or somewhere inside one.
    fn is_within(&self, folders: &[(u64, u64)]) -> io::Result<bool> {
        let mut dir = self.fd.try_clone()?;
        let mut id = self.id();
        loop {
            if folders.contains(&id) {
                return Ok(true);
            }
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
            dir = fs::openat(&dir, "..", flags, Mode::empty())?.into();
            let parent = fs::fstat(&dir)?;
            let next = (device(&parent), parent.st_ino);
            if next == id {
                return Ok(false);
            }
            id = next;
        }
    }

    /// Fail if the root is gone. When a drive goes away, its items only look
    /// as if they had vanished one by one.
    pub(super) fn still_there(&self) -> io::Result<()> {
        self.check_identity().map_err(|_| {
            io::Error::other(format!(
                "{} is no longer there. Its drive may have been disconnected.",
                self.path.display()
            ))
        })
    }

    // Writing into a folder changes its dates and size, so check only that its
    // path still leads to the same folder.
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
        let listing = self.list_now(rel, expected, cancel, &tempfile::tempfile)?;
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
        let dir = if rel.as_os_str().is_empty() {
            open_child(
                &self.fd,
                OsStr::new("."),
                OFlags::RDONLY | OFlags::DIRECTORY,
            )?
        } else {
            check_path(rel)?;
            open_below(&self.fd, rel)?
        };
        let live = metadata(fs::fstat(&dir)?)?;
        self.check_device(&live, rel.as_os_str())?;
        if (live.dev, live.ino) != (expected.dev, expected.ino) || live.links == 0 {
            return Err(io::ErrorKind::NotFound.into());
        }
        let mut entries = Siblings::default();
        self.entries(&dir, cancel, Evidence::Details, &mut |name, item| {
            entries.push(name.to_owned(), item, scratch, cancel)
        })?;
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
        let mut add = |name: &OsStr, packed: Option<Stamp>| -> io::Result<()> {
            cancel.check()?;
            check_name(name)?;
            let item = match packed {
                Some(item) => item,
                None => match lookup(dir, name) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                    item => item?,
                },
            };
            self.check_device(&item, name)?;
            if item.links == 0 {
                return Ok(());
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

/// Open a file as it is now, without following a link or waiting on a pipe.
pub(super) fn open_file(dir: &File, name: &OsStr) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Ok(fs::openat(dir, name, flags, Mode::empty())?.into())
}

/// Open a file only if it is exactly as listed.
pub(super) fn open_regular(dir: &File, name: &OsStr, expected: &Stamp) -> io::Result<File> {
    check_name(name)?;
    let live = lookup(dir, name)?;
    if expected.kind != Kind::File || live != *expected {
        return Err(changed(name));
    }
    let file = open_child(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOCTTY | OFlags::NONBLOCK,
    )?;
    if metadata(fs::fstat(&file)?)? != *expected {
        return Err(changed(name));
    }
    Ok(file)
}

/// Fail if an open file or its name differs from the listing.
pub(super) fn check_unchanged(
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

// For a name that no destination entry spells exactly. If a lookup still finds
// it, the disk reads another spelling as this name (or the folder changed).
// The lookup follows the folder's own rules, including case folding in Linux
// folders, without following links or opening files.
pub(super) fn check_unmatched_name(dir: &File, name: &OsStr) -> io::Result<()> {
    check_name(name)?;
    match lookup_metadata(dir, name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(collision(name, name)),
    }
}

/// Whether a flush failed. Other errors come from volumes that have no such
/// call, and keep their own schedule.
#[cfg(target_os = "macos")]
fn lost_data(error: &io::Error) -> bool {
    use libc::{EDQUOT, EIO, ENODEV, ENOSPC, ENXIO, EROFS};
    matches!(
        error.raw_os_error(),
        Some(EIO | ENOSPC | EDQUOT | ENXIO | ENODEV | EROFS)
    )
}

fn collision(a: &OsStr, b: &OsStr) -> io::Error {
    let message = format!("{a:?} and {b:?} are the same name on the destination disk");
    io::Error::new(io::ErrorKind::AlreadyExists, message)
}

/// Pair names that are spelled differently but mean the same item at the
/// destination, by giving the destination's entry the source's spelling. Two
/// such names on one side have no safe answer. Returns whether any changed.
pub(super) fn pair_names(
    left: &[(OsString, Stamp)],
    right: &mut [(OsString, Stamp)],
    names: Names,
    cancel: &Cancellation,
) -> io::Result<bool> {
    cancel.check()?;
    #[cfg(target_os = "macos")]
    {
        let fold = match names {
            Names::Unchecked => return Ok(false),
            Names::Cased => false,
            Names::Caseless => true,
        };
        // Lowercase ASCII is already its own comparison key. Check the
        // complete union: a Unicode name can fold to an ASCII spelling.
        let simple = |name: &OsString| {
            let mut bytes = name.as_bytes().iter();
            bytes.all(|b| b.is_ascii() && !(fold && b.is_ascii_uppercase()))
        };
        if left
            .iter()
            .chain(right.iter())
            .all(|(name, _)| simple(name))
        {
            return Ok(false);
        }
        let mut keys = std::collections::HashMap::with_capacity(left.len());
        for (name, _) in left {
            cancel.check()?;
            if let Some(other) = keys.insert(darwin::key(name, fold)?, (name, false)) {
                return Err(collision(other.0, name));
            }
        }
        let mut changed = false;
        let mut alone = std::collections::HashMap::new();
        for (name, _) in right {
            cancel.check()?;
            let key = darwin::key(name, fold)?;
            if let Some((other, paired)) = keys.get_mut(&key) {
                if std::mem::replace(paired, true) {
                    return Err(collision(other, name));
                }
                if *other != name {
                    name.clone_from(other);
                    changed = true;
                }
            } else if let Some(other) = alone.insert(key, name.clone()) {
                return Err(collision(&other, name));
            }
        }
        Ok(changed)
    }
    // Linux uses check_unmatched_name at the join, where the receiver's
    // directory descriptor is available even across spilled windows.
    #[cfg(target_os = "linux")]
    {
        let _ = (left, right, names);
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;

    #[test]
    #[cfg(target_os = "macos")]
    fn only_a_failed_flush_is_an_error() {
        let lost = |code| lost_data(&io::Error::from_raw_os_error(code));
        assert!(lost(libc::EIO) && lost(libc::ENOSPC));
        assert!(!lost(libc::ENOTSUP) && !lost(libc::EINVAL) && !lost(libc::ENOTTY));
    }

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
        check_unchanged(&root.fd, name, &file, &stamp)?;
        assert!(check_unchanged(&root.fd, other, &file, &stamp).is_err());
        assert!(check_unchanged(&root.fd, name, &File::open(base.join(other))?, &stamp).is_err());
        assert!(open_regular(&root.fd, OsStr::new("./data"), &stamp).is_err());
        fs::write(base.join(name), b"longer")?;
        assert!(check_unchanged(&root.fd, name, &file, &stamp).is_err());
        assert!(open_regular(&root.fd, name, &stamp).is_err());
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
        assert!(sub.still_there().is_err());
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn other_spellings_pair_only_where_the_destination_agrees() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let stamp = Root::open(&temp.path().canonicalize()?)?.initial;
        let cancel = Cancellation::default();
        let list = |names: &[&str]| -> Entries {
            let entry = |n: &&str| (OsString::from(n), stamp.clone());
            names.iter().map(entry).collect()
        };
        let accents = ("caf\u{e9}", "cafe\u{301}");
        for names in [Names::Cased, Names::Caseless] {
            let mut right = list(&[accents.1, "same"]);
            assert!(pair_names(
                &list(&[accents.0, "same"]),
                &mut right,
                names,
                &cancel
            )?);
            assert_eq!(right, list(&[accents.0, "same"]));
            let both = list(&[accents.0, accents.1]);
            assert!(pair_names(&both, &mut [], names, &cancel).is_err());
            assert!(pair_names(&[], &mut both.clone(), names, &cancel).is_err());
            assert!(pair_names(&both[..1], &mut both.clone(), names, &cancel).is_err());
        }
        let (a, b, both) = (list(&["Foo"]), list(&["foo"]), list(&["Foo", "foo"]));
        assert!(!pair_names(&a, &mut b.clone(), Names::Cased, &cancel)?);
        assert!(!pair_names(&both, &mut b.clone(), Names::Cased, &cancel)?);
        let mut right = b;
        assert!(pair_names(&a, &mut right, Names::Caseless, &cancel)?);
        assert_eq!(right, a);
        assert!(pair_names(&both, &mut right, Names::Caseless, &cancel).is_err());
        Ok(())
    }

    #[test]
    fn a_path_has_only_plain_names() {
        for path in ["a", "a/b c/d"] {
            assert!(check_path(Path::new(path)).is_ok());
        }
        for path in ["", "/a", "a/", "a//b", "a/../b", "./a", "a\0b"] {
            assert!(check_path(Path::new(path)).is_err(), "{path:?}");
        }
    }
}
