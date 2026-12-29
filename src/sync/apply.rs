//! One pass over an approved review between two local folders. The pass with
//! a source on another computer shares these pieces.
//!
//! Files may change while this runs. Copy each one as it is now, move past
//! anything that vanished or cannot be read, and report it at the end. Three
//! rules hold throughout: a name always has its complete old or new contents,
//! only an item that is still as reviewed is replaced or deleted, and an item
//! is deleted only while the source still lacks it. After an interruption,
//! sync again.
pub(super) use super::approve::reverse;
use super::approve::Approved;
use super::files::{self, Check, Shorter, Slot, Unverified};
use super::scan::{self, Kind, Root, Stamp};
use super::{records, threads, Action, Outcome, Reason, Record, Review};
use crate::job::{Cancellation, Phase, Progress};
use crate::Skipped;
use rustix::fs::{self, AtFlags, Mode};
use rustix::io::Errno;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{mpsc, Mutex};

const BATCH: usize = 64;
pub(super) const BUFFER: usize = 1024 * 1024;

pub(super) struct Job<'a> {
    /// None when the source is on another computer.
    pub(super) source: Option<&'a File>,
    pub(super) destination: &'a File,
    pub(super) cancel: &'a Cancellation,
    #[cfg(target_os = "macos")]
    device: u64,
    prefix: String,
    next: AtomicUsize,
    pub(super) done: AtomicUsize,
    /// Data in finished files.
    pub(super) bytes: AtomicU64,
    /// Data so far, including part of a long file. For progress only.
    pub(super) moved: AtomicU64,
    planned: (usize, u64),
    pub(super) skipped: Mutex<Vec<Skipped>>,
    pub(super) stop: AtomicBool,
    /// Everything goes to names that were free, including folders.
    new: bool,
    pub(super) verify: bool,
    /// The volume can give one file several names.
    pub(super) links: AtomicBool,
}

/// What a job is about to do.
pub(super) struct Plan {
    pub(super) items: usize,
    pub(super) bytes: u64,
    pub(super) skipped: Vec<Skipped>,
    pub(super) new: bool,
    pub(super) verify: bool,
}

impl Plan {
    pub(super) fn of(review: &Review, count: usize) -> Self {
        Self {
            items: count,
            bytes: review.summary.bytes_to_copy,
            skipped: review.unread.clone(),
            new: review.request.mode == super::Mode::Copy,
            verify: review.request.verify_content,
        }
    }
}

/// The whole job must stop, not just this item.
pub(super) fn fatal(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Interrupted
        || matches!(
            error.raw_os_error(),
            Some(libc::ENOSPC | libc::EDQUOT | libc::EROFS | libc::ENXIO | libc::ENODEV)
        )
}

pub(super) fn folder(root: &File, path: &Path) -> io::Result<File> {
    if path.as_os_str().is_empty() {
        return root.try_clone();
    }
    scan::open_below(root, path)
}

pub(super) fn parent(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new(""))
}

/// Whether the volume cannot clone at all, so there is no use asking again.
pub(super) fn retry_unfit(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::ENOTSUP | libc::EXDEV | libc::EOPNOTSUPP)
    )
}

/// The volume has no such operation.
fn unavailable(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS | libc::EPERM)
    )
}

/// The same item, untouched since the review, as far as its listing can tell.
fn unchanged(live: &Stamp, reviewed: &Stamp) -> bool {
    (live.kind, live.dev, live.ino) == (reviewed.kind, reviewed.dev, reviewed.ino)
        && (live.size, live.mtime) == (reviewed.size, reviewed.mtime)
        && untouched(live, reviewed)
}

/// The change time also catches an edit that puts the old date back, and new
/// tags or permissions. For a file with several names it says nothing, because
/// this job changes it with every one of them.
fn untouched(live: &Stamp, reviewed: &Stamp) -> bool {
    reviewed.links > 1 || live.ctime == reviewed.ctime
}

/// Only plain files have contents to copy.
pub(super) fn check_copyable(stamp: &Stamp) -> io::Result<()> {
    match stamp.kind {
        _ if stamp.links == 0 => Err(io::ErrorKind::NotFound.into()),
        Kind::File if !stamp.privileged_mode() => Ok(()),
        Kind::Evicted => Err(io::Error::from_raw_os_error(libc::EDEADLK)),
        _ => Err(io::Error::other("unsupported item")),
    }
}

/// The destination no longer has what the review showed.
pub(super) fn taken() -> io::Error {
    io::ErrorKind::AlreadyExists.into()
}

fn file_name(path: &Path) -> io::Result<&OsStr> {
    path.file_name()
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

/// Whether an item's flags allow a clone. Other items are copied.
#[cfg(target_os = "macos")]
fn clones_exactly(stat: &fs::Stat) -> bool {
    let kept = libc::UF_NODUMP | libc::UF_HIDDEN | libc::UF_TRACKED | libc::UF_COMPRESSED;
    stat.st_flags & !kept == 0
}

impl<'a> Job<'a> {
    pub(super) fn new(
        source: Option<&'a File>,
        destination: &'a File,
        cancel: &'a Cancellation,
        plan: Plan,
    ) -> Self {
        static JOBS: AtomicUsize = AtomicUsize::new(0);
        let time = std::time::UNIX_EPOCH
            .elapsed()
            .map_or(0, |t| t.as_nanos() as u64);
        Self {
            source,
            destination,
            cancel,
            // An unknown device only means that files are not cloned.
            #[cfg(target_os = "macos")]
            device: fs::fstat(destination).map_or(u64::MAX, |s| s.st_dev as u64),
            prefix: format!(
                ".whisk-{:x}-{time:x}-{:x}-",
                std::process::id(),
                JOBS.fetch_add(1, Relaxed)
            ),
            next: AtomicUsize::new(0),
            done: AtomicUsize::new(0),
            bytes: AtomicU64::new(0),
            moved: AtomicU64::new(0),
            planned: (plan.items, plan.bytes),
            skipped: Mutex::new(plan.skipped),
            stop: AtomicBool::new(false),
            new: plan.new,
            verify: plan.verify,
            links: AtomicBool::new(true),
        }
    }

    fn source_folder(&self, path: &Path) -> io::Result<File> {
        folder(self.source.ok_or(io::ErrorKind::InvalidInput)?, path)
    }

    pub(super) fn outcome(self) -> Outcome {
        let mut skipped = self.skipped.into_inner().unwrap();
        // A folder can fail more than once. The first reason explains it.
        skipped.sort_by(|a, b| a.path.cmp(&b.path));
        skipped.dedup_by(|a, b| a.path == b.path);
        Outcome {
            items: self.done.into_inner(),
            bytes: self.bytes.into_inner(),
            skipped,
        }
    }

    /// After a failed copy, an extra can be the only copy of something that
    /// moved at the source. List every extra instead of deleting any.
    pub(super) fn keeps_extras(&self, review: &Review) -> io::Result<bool> {
        let failed = self.skipped.lock().unwrap().iter().any(Skipped::is_failure);
        if failed {
            for item in records(&review.records) {
                let row = item?.row;
                if row.action == Action::Delete {
                    self.leave(&row.path, Skipped::KEPT);
                }
            }
        }
        Ok(failed)
    }

    pub(super) fn leave(&self, path: &Path, kind: &'static str) {
        let path = path.to_owned();
        self.skipped.lock().unwrap().push(Skipped { path, kind });
    }

    pub(super) fn skip(&self, path: &Path, error: &io::Error) {
        let kind = match error.kind() {
            _ if error.get_ref().is_some_and(|e| e.is::<Unverified>()) => Skipped::UNVERIFIED,
            _ if error.get_ref().is_some_and(|e| e.is::<Shorter>()) => Skipped::SHORTER,
            _ if error.raw_os_error() == Some(libc::EDEADLK) => Skipped::EVICTED,
            io::ErrorKind::NotFound => Skipped::GONE,
            io::ErrorKind::PermissionDenied => Skipped::DENIED,
            // Whisk's own word for details that it cannot carry over. The
            // same kind with a number is any refusal by the system.
            io::ErrorKind::Unsupported if error.raw_os_error().is_none() => Skipped::DETAILS,
            io::ErrorKind::AlreadyExists if self.new => Skipped::EXISTS,
            io::ErrorKind::AlreadyExists | io::ErrorKind::DirectoryNotEmpty => Skipped::CHANGED,
            _ => Skipped::FAILED,
        };
        self.leave(path, kind);
    }

    /// Count a finished item, or record why it was left alone.
    pub(super) fn settle(&self, path: &Path, result: io::Result<u64>) -> io::Result<()> {
        match result {
            Ok(bytes) => {
                self.done.fetch_add(1, Relaxed);
                self.bytes.fetch_add(bytes, Relaxed);
            }
            Err(e) if fatal(&e) => return Err(e),
            Err(e) => self.skip(path, &e),
        }
        Ok(())
    }

    pub(super) fn report(&self) {
        self.cancel.report(Progress {
            phase: Phase::Syncing,
            items: self.planned.0,
            bytes: self.planned.1,
            items_done: self.done.load(Relaxed).min(self.planned.0),
            bytes_done: self.moved.load(Relaxed).min(self.planned.1),
        });
    }

    pub(super) fn temporary(&self) -> OsString {
        format!("{}{}", self.prefix, self.next.fetch_add(1, Relaxed)).into()
    }

    /// Give a finished private item its name. `old` is what the review found
    /// there, and nothing else is ever replaced.
    pub(super) fn land(
        &self,
        dir: &File,
        temp: &OsStr,
        name: &OsStr,
        old: Option<&Stamp>,
    ) -> io::Result<()> {
        let result = (|| {
            let replace = match old {
                None => false,
                Some(old) => match scan::lookup(dir, name) {
                    Ok(live) if unchanged(&live, old) => true,
                    Ok(_) => return Err(taken()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => false,
                    Err(e) => return Err(e),
                },
            };
            let rename = || self.rename(dir, temp, name, replace);
            #[cfg(target_os = "macos")]
            if let Err(e) = rename() {
                if e.kind() != io::ErrorKind::PermissionDenied {
                    return Err(e);
                }
                // The new file's access rules, or the standard rule against
                // deleting the old file, can forbid the rename itself.
                let own = files::Lifted::new(dir, temp, false);
                let other = replace
                    .then(|| files::Lifted::new(dir, name, true))
                    .flatten();
                if own.is_none() && other.is_none() {
                    return Err(e);
                }
                if let Err(e) = rename() {
                    if let Some(other) = other {
                        let _ = other.restore();
                    }
                    return Err(e);
                }
                return own.map_or(Ok(()), files::Lifted::restore);
            }
            #[cfg(target_os = "linux")]
            rename()?;
            Ok(())
        })();
        if result.is_err() {
            files::discard(dir, temp);
        }
        result
    }

    fn rename(&self, dir: &File, temp: &OsStr, name: &OsStr, replace: bool) -> io::Result<()> {
        if !replace {
            match fs::renameat_with(dir, temp, dir, name, fs::RenameFlags::NOREPLACE) {
                // exFAT cannot refuse a taken name by itself.
                Err(Errno::NOTSUP | Errno::INVAL | Errno::NOSYS) => {
                    if scan::exists(dir, name)? {
                        return Err(taken());
                    }
                }
                result => return Ok(result?),
            }
        }
        Ok(fs::renameat(dir, temp, dir, name)?)
    }

    pub(super) fn copy(
        &self,
        (src, dst): (&File, &File),
        name: &OsStr,
        old: Option<&Stamp>,
        buffer: &mut [u8],
    ) -> io::Result<u64> {
        let input = match scan::open_file(src, name) {
            // Only links refuse to open this way.
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                let live = scan::lookup(src, name)?;
                let temp = self.temporary();
                files::link(src, name, &live, dst, &temp)?;
                self.land(dst, &temp, name, old)?;
                return Ok(0);
            }
            input => input?,
        };
        let stat = fs::fstat(&input)?;
        let stamp = scan::metadata(stat)?;
        check_copyable(&stamp)?;
        #[cfg(target_os = "macos")]
        if stamp.dev == self.device && clones_exactly(&stat) {
            // A clone appears complete, so a new one can take its name at once.
            let temp = old.map(|_| self.temporary());
            let slot = temp.as_deref().unwrap_or(name);
            match fs::fclonefileat(&input, dst, slot, fs::CloneFlags::NOOWNERCOPY) {
                Ok(()) => {
                    let result = scan::open_file(dst, slot).and_then(|output| {
                        files::metadata::apply(&input, &output)?;
                        let made = scan::metadata(fs::fstat(&output)?)?;
                        if (made.mode, made.mtime) != (stamp.mode, stamp.mtime) {
                            files::set_mode_time(&output, &stamp)?;
                        }
                        Ok(())
                    });
                    if let Err(e) = result {
                        files::discard(dst, slot);
                        return Err(e);
                    }
                    if let Some(temp) = &temp {
                        self.land(dst, temp, name, old)?;
                    }
                    self.moved.fetch_add(stamp.size, Relaxed);
                    return Ok(stamp.size);
                }
                Err(e) if !retry_unfit(&e.into()) => return Err(e.into()),
                Err(_) => {}
            }
        }
        let mut slot = Slot::new(dst.try_clone()?, self.temporary())?;
        // A file may still be growing. Take what it holds now with the date
        // read above, so the next sync sees whatever came later.
        self.write(&input, &slot.file, stamp.size, buffer)?;
        files::metadata::apply(&input, &slot.file)?;
        files::set_mode_time(&slot.file, &stamp)?;
        slot.kept = true;
        self.land(dst, &slot.name, name, old)?;
        Ok(stamp.size)
    }

    /// Copy the data. Long empty ranges stay empty where both sides allow it.
    fn write(&self, input: &File, output: &File, size: u64, buffer: &mut [u8]) -> io::Result<()> {
        let mut check = Check::new(self.verify, output);
        let sparse = files::sparse(input, size)?;
        // The filesystem fills short gaps as it stores the data. Empty them
        // again afterwards. A volume that cannot still has every byte.
        let mut holes = files::Holes::default();
        let mut at = 0;
        while at < size {
            let range = files::data_range(input, at, size, sparse);
            holes.record(at, range.start)?;
            self.moved.fetch_add(range.start - at, Relaxed);
            at = range.end;
            if range.is_empty() {
                output.set_len(size)?;
            }
            self.write_range(input, output, range, buffer, &mut check)?;
        }
        // The end can go while an empty range is passed over.
        files::still_as_long(input, size)?;
        let _ = holes.finish(output, self.cancel);
        self.cancel.check()?;
        check.confirm(output, self.cancel)
    }

    fn write_range(
        &self,
        input: &File,
        output: &File,
        mut range: Range<u64>,
        buffer: &mut [u8],
        check: &mut Check,
    ) -> io::Result<()> {
        while !range.is_empty() {
            self.cancel.check()?;
            let want = (range.end - range.start).min(buffer.len() as u64) as usize;
            let n = match input.read_at(&mut buffer[..want], range.start) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                n => n?,
            };
            if n == 0 {
                return Err(io::Error::other(Shorter));
            }
            output.write_all_at(&buffer[..n], range.start)?;
            check.data(range.start, &buffer[..n]);
            range.start += n as u64;
            self.moved.fetch_add(n as u64, Relaxed);
            if n == buffer.len() {
                self.report();
            }
        }
        Ok(())
    }

    /// The contents already match. Bring over the date, permissions, and tags.
    /// Returns the size of a new file, if one was needed after all.
    fn details(
        &self,
        dirs: (&File, &File),
        item: &Record,
        name: &OsStr,
        buffer: &mut [u8],
    ) -> io::Result<Option<u64>> {
        let (src, dst) = dirs;
        let invalid = || io::Error::from(io::ErrorKind::InvalidData);
        let reviewed = item.source.as_ref().ok_or_else(invalid)?;
        let compared = item.destination.as_ref().ok_or_else(invalid)?;
        if reviewed.kind == Kind::Link {
            return self.copy(dirs, name, Some(compared), buffer).map(Some);
        }
        let input = scan::open_file(src, name)?;
        let output = scan::open_file(dst, name)?;
        let live = scan::metadata(fs::fstat(&input)?)?;
        let old = scan::metadata(fs::fstat(&output)?)?;
        // Never give older contents a newer file's date.
        if (live.size, live.mtime) != (reviewed.size, reviewed.mtime) {
            return self.copy(dirs, name, Some(compared), buffer).map(Some);
        }
        if !matches(&old, compared, &live) {
            return Err(taken());
        }
        files::update(&output, || {
            files::metadata::apply_reviewed(&input, &output, old.links)?;
            files::set_mode_time(&output, &live)
        })?;
        Ok(None)
    }

    fn batch(&self, items: &[Record], buffer: &mut [u8]) -> io::Result<()> {
        let path = parent(&items[0].row.path);
        let dirs = self
            .source_folder(path)
            .and_then(|s| Ok((s, folder(self.destination, path)?)));
        let (src, dst) = match dirs {
            Ok(dirs) => dirs,
            Err(e) if fatal(&e) => return Err(e),
            Err(e) => {
                for item in items {
                    self.skip(&item.row.path, &e);
                }
                return Ok(());
            }
        };
        for item in items {
            self.cancel.check()?;
            if self.stop.load(Relaxed) {
                break;
            }
            let name = file_name(&item.row.path)?;
            let result = match item.row.action {
                Action::Metadata => self
                    .details((&src, &dst), item, name, buffer)
                    .map(Option::unwrap_or_default),
                _ => self.copy((&src, &dst), name, item.destination.as_ref(), buffer),
            };
            self.settle(&item.row.path, result)?;
        }
        Ok(())
    }

    pub(super) fn make_folder(&self, path: &Path, parent: &File, name: &OsStr) -> io::Result<()> {
        if self.source.is_some() {
            self.source_folder(path)?;
        }
        // One that is already there is not the review's, so leave it alone.
        Ok(fs::mkdirat(parent, name, Mode::from_raw_mode(0o700))?)
    }

    pub(super) fn finish_folder(&self, path: &Path) -> io::Result<u64> {
        let input = self.source_folder(path)?;
        let output = folder(self.destination, path)?;
        files::metadata::apply(&input, &output)?;
        files::set_mode_time(&output, &scan::metadata(fs::fstat(&input)?)?)?;
        Ok(0)
    }

    fn delete(&self, item: &Record, dir: &File) -> io::Result<u64> {
        self.delete_unless(item, dir, |name| {
            let source = self.source_folder(parent(&item.row.path));
            missing(source.and_then(|src| scan::exists(&src, name)))
        })
    }

    /// Remove a reviewed extra, unless the source now has that name. If the
    /// source cannot tell, keep the item.
    pub(super) fn delete_unless(
        &self,
        item: &Record,
        dir: &File,
        returned: impl FnOnce(&OsStr) -> io::Result<bool>,
    ) -> io::Result<u64> {
        let name = file_name(&item.row.path)?;
        let reviewed = item
            .destination
            .as_ref()
            .ok_or(io::ErrorKind::InvalidData)?;
        let live = match scan::lookup(dir, name) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            live => live?,
        };
        let directory = reviewed.kind == Kind::Dir;
        // A folder's own date changes as its reviewed contents go away.
        let same = if directory {
            (live.kind, live.dev, live.ino) == (reviewed.kind, reviewed.dev, reviewed.ino)
        } else {
            unchanged(&live, reviewed)
        };
        if !same || returned(name)? {
            return Err(taken());
        }
        let flags = if directory {
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        let removed = fs::unlinkat(dir, name, flags).map_err(io::Error::from);
        #[cfg(target_os = "macos")]
        if directory && matches!(&removed, Err(e) if e.kind() == io::ErrorKind::PermissionDenied) {
            return remove_protected(dir, name, &live).map(|()| 0);
        }
        removed.map(|()| 0)
    }

    /// Give a file that already landed one more name.
    pub(super) fn link(
        &self,
        other: &Path,
        dst: &File,
        name: &OsStr,
        old: Option<&Stamp>,
    ) -> io::Result<u64> {
        let dir = folder(self.destination, parent(other))?;
        let temp = self.temporary();
        fs::linkat(&dir, file_name(other)?, dst, &temp, AtFlags::empty())?;
        self.land(dst, &temp, name, old)?;
        // Renaming between two names of one file leaves both.
        let _ = fs::unlinkat(dst, &temp, AtFlags::empty());
        Ok(0)
    }

    /// Whether to copy the contents after all. Some volumes have only one name
    /// per file, and others limit their number.
    pub(super) fn unlinkable(&self, error: &io::Error) -> bool {
        let unavailable = unavailable(error);
        self.links.fetch_and(!unavailable, Relaxed);
        unavailable || error.raw_os_error() == Some(libc::EMLINK)
    }

    /// Names that share one file at the source also share one in the copy.
    pub(super) fn linked(&self, (items, mut landed): Linked, buffer: &mut [u8]) -> io::Result<()> {
        for item in &items {
            self.cancel.check()?;
            let path = item.row.path.as_path();
            let old = item.destination.as_ref();
            let result = (|| {
                let name = file_name(path)?;
                let dst = folder(self.destination, parent(path))?;
                let src = self.source_folder(parent(path))?;
                // Names can part ways after the review.
                let live = scan::lookup(&src, name)?;
                let id = (live.dev, live.ino);
                let first = landed.get(&id).filter(|l| l.lends_to(item));
                if let Some(first) = first.filter(|_| self.links.load(Relaxed)) {
                    match self.link(&first.path, &dst, name, old) {
                        Err(e) if self.unlinkable(&e) => {}
                        result => return result,
                    }
                }
                let copied = if item.row.action == Action::Metadata {
                    self.details((&src, &dst), item, name, buffer)?
                } else {
                    Some(self.copy((&src, &dst), name, old, buffer)?)
                };
                Landed::note(&mut landed, id, live.ino, path, copied.is_some());
                Ok(copied.unwrap_or_default())
            })();
            self.settle(path, result)?;
        }
        Ok(())
    }
}

/// A file in the copy that more names of the same source file can share.
#[derive(Clone)]
pub(super) struct Landed {
    /// Its number at the source.
    pub(super) number: u64,
    pub(super) path: PathBuf,
    /// This job made it. Otherwise it was there before.
    new: bool,
}

pub(super) type Group = (u64, u64);
/// What still has to be linked, and the files that are already in place.
pub(super) type Linked = (Vec<Record>, HashMap<Group, Landed>);

impl Landed {
    pub(super) fn note(
        all: &mut HashMap<Group, Self>,
        group: Group,
        number: u64,
        path: &Path,
        new: bool,
    ) {
        if new || !all.contains_key(&group) {
            let path = path.to_owned();
            all.insert(group, Self { number, path, new });
        }
    }

    /// Whether `item` can become a link to this file. A file that was already
    /// there is not linked over a shared one that only needs new details.
    pub(super) fn lends_to(&self, item: &Record) -> bool {
        let shared = item.destination.as_ref().is_some_and(|d| d.links > 1);
        self.new || item.row.action != Action::Metadata || !shared
    }
}

/// Whether an existing copy still has what was compared. Another name of the
/// same file can already have brought over the new date.
pub(super) fn matches(old: &Stamp, compared: &Stamp, source: &Stamp) -> bool {
    (old.dev, old.ino) == (compared.dev, compared.ino)
        && old.size == compared.size
        && untouched(old, compared)
        && (old.mtime == compared.mtime || is_date(old.mtime, source.mtime))
}

/// Whether a volume could hold `wanted` as `found`. Some cut off the fraction,
/// or all but its first two digits.
fn is_date(found: (i64, i64), wanted: (i64, i64)) -> bool {
    let fraction = [1, 10_000_000, 1_000_000_000].map(|tick| wanted.1 - wanted.1 % tick);
    found.0 == wanted.0 && fraction.contains(&found.1)
}

/// Only a name that is certainly absent counts as missing.
pub(super) fn missing(found: io::Result<bool>) -> io::Result<bool> {
    match found {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) => Ok(false),
        found => found,
    }
}

/// Why the review itself leaves this item alone, if the outcome lists it.
pub(super) fn left_out(item: &Record) -> Option<&'static str> {
    match item.row.reason {
        // Only a new copy is approved with conflicts, such as a name in use.
        _ if item.row.action == Action::Conflict => Some(if item.destination.is_some() {
            Skipped::EXISTS
        } else {
            Skipped::CONFLICT
        }),
        Reason::Special => item.special(),
        Reason::SkippedConflict => Some(Skipped::CONFLICT),
        _ => None,
    }
}

/// Opens the folder around an item, and keeps the last one open.
pub(super) struct Parents<'a> {
    root: &'a File,
    recent: Option<(PathBuf, File)>,
}

impl<'a> Parents<'a> {
    pub(super) fn new(root: &'a File) -> Self {
        Self { root, recent: None }
    }

    pub(super) fn open(&mut self, path: &Path) -> io::Result<&File> {
        let path = parent(path);
        if self
            .recent
            .as_ref()
            .map_or(true, |(p, _)| p.as_os_str() != path.as_os_str())
        {
            self.recent = Some((path.to_owned(), folder(self.root, path)?));
        }
        Ok(&self.recent.as_ref().unwrap().1)
    }
}

/// Reads the review from the top. Lists what it leaves out, and creates new
/// folders, so that only items with something to copy remain.
pub(super) struct Rows<'a, 'j> {
    job: &'a Job<'j>,
    pub(super) parents: Parents<'a>,
    failed: HashSet<PathBuf>,
    /// Files with several names. They follow everything else, one by one.
    linked: Vec<Record>,
    /// Names of such files that already match.
    matched: HashMap<Group, (PathBuf, Stamp)>,
}

impl<'a, 'j> Rows<'a, 'j> {
    pub(super) fn new(job: &'a Job<'j>) -> Self {
        Self {
            job,
            parents: Parents::new(job.destination),
            failed: HashSet::new(),
            linked: Vec::new(),
            matched: HashMap::new(),
        }
    }

    /// Everything with several names, once the review has been read.
    pub(super) fn linked(&mut self) -> Linked {
        let items = std::mem::take(&mut self.linked);
        let mut landed = HashMap::new();
        for item in &items {
            let Some(group) = item.source.as_ref().map(|s| (s.dev, s.ino)) else {
                continue;
            };
            // It must still be what the review compared.
            if let Some((path, stamp)) = self.matched.remove(&group) {
                let live = self
                    .parents
                    .open(&path)
                    .and_then(|dir| scan::lookup(dir, file_name(&path)?));
                if live.is_ok_and(|live| unchanged(&live, &stamp)) {
                    Landed::note(&mut landed, group, group.1, &path, false);
                }
            }
        }
        self.matched = HashMap::new();
        (items, landed)
    }

    /// The folder around this item, or the item itself, could not be created.
    fn failed(&self, path: &Path) -> bool {
        !self.failed.is_empty() && path.ancestors().any(|p| self.failed.contains(p))
    }

    pub(super) fn next(&mut self, item: Record) -> io::Result<Option<Record>> {
        let path = &item.row.path;
        if let Some(kind) = left_out(&item) {
            self.job.leave(path, kind);
            return Ok(None);
        }
        if let (Action::Skip, Some(s), Some(d)) = (item.row.action, &item.source, &item.destination)
        {
            if s.kind == Kind::File && s.links > 1 {
                let place = self.matched.entry((s.dev, s.ino));
                place.or_insert_with(|| (path.clone(), d.clone()));
            }
        }
        if !matches!(
            item.row.action,
            Action::Add | Action::Replace | Action::Metadata
        ) || self.failed(path)
        {
            return Ok(None);
        }
        let stamp = item.source.as_ref().ok_or(io::ErrorKind::InvalidData)?;
        if stamp.kind == Kind::Dir {
            if item.row.action == Action::Add {
                let made = file_name(path).and_then(|name| {
                    let dir = self.parents.open(path)?;
                    self.job.make_folder(path, dir, name)
                });
                if let Err(e) = made {
                    if fatal(&e) {
                        return Err(e);
                    }
                    self.job.skip(path, &e);
                    self.failed.insert(path.clone());
                }
            }
            return Ok(None);
        }
        if stamp.kind == Kind::File && stamp.links > 1 {
            self.linked.push(item);
            return Ok(None);
        }
        Ok(Some(item))
    }

    /// Whether this folder still needs its date and details.
    pub(super) fn unfinished(&self, item: &Record) -> bool {
        matches!(item.row.action, Action::Add | Action::Metadata)
            && item.source.as_ref().is_some_and(|s| s.kind == Kind::Dir)
            && !self.failed(&item.row.path)
    }
}

pub(super) fn run(Approved { review, count }: &Approved) -> io::Result<Outcome> {
    #[cfg(target_os = "macos")]
    let _policy = scan::inhibit_hydration()?;
    let source = review.source.local()?;
    let destination = &review.destination;
    source.still_there()?;
    destination.still_there()?;
    review.source.check_pair(destination, &review.request)?;
    let plan = Plan::of(review, *count);
    let job = Job::new(Some(&source.fd), &destination.fd, &review.cancel, plan);
    review.cancel.report(Progress::default());
    job.report();
    let mut rows = Rows::new(&job);
    let threads = threads();
    let (send, receive) = mpsc::sync_channel::<Vec<Record>>(threads * 4);
    let receive = Mutex::new(receive);
    std::thread::scope(|scope| -> io::Result<()> {
        let (job, receive) = (&job, &receive);
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(move || -> io::Result<()> {
                    #[cfg(target_os = "macos")]
                    let _policy = scan::inhibit_hydration()?;
                    let mut buffer = vec![0; BUFFER];
                    let mut result = Ok(());
                    loop {
                        let next = receive.lock().unwrap().recv();
                        let Ok(items) = next else { break };
                        // Keep draining after a failure so the sender can finish.
                        if job.stop.load(Relaxed) {
                            continue;
                        }
                        if let Err(e) = job.batch(&items, &mut buffer) {
                            job.stop.store(true, Relaxed);
                            result = Err(e);
                        }
                    }
                    result
                })
            })
            .collect();
        let read = (|| -> io::Result<()> {
            let mut batch: Vec<Record> = Vec::with_capacity(BATCH);
            let mut reported = std::time::Instant::now();
            for item in records(&review.records) {
                if job.stop.load(Relaxed) {
                    return Ok(());
                }
                if reported.elapsed().as_millis() >= 50 {
                    job.cancel.check()?;
                    job.report();
                    reported = std::time::Instant::now();
                }
                let Some(item) = rows.next(item?)? else {
                    continue;
                };
                let full = batch.len() == BATCH
                    || batch.iter().map(|i| i.row.bytes_to_copy).sum::<u64>() > 8 << 20
                    || batch.first().is_some_and(|b| {
                        parent(&b.row.path).as_os_str() != parent(&item.row.path).as_os_str()
                    });
                if full {
                    let next = std::mem::replace(&mut batch, Vec::with_capacity(BATCH));
                    if send.send(next).is_err() {
                        return Ok(());
                    }
                }
                batch.push(item);
            }
            if !batch.is_empty() {
                let _ = send.send(batch);
            }
            Ok(())
        })();
        if read.is_err() {
            job.stop.store(true, Relaxed);
        }
        drop(send);
        while workers.iter().any(|w| !w.is_finished()) {
            job.report();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut result = read;
        for worker in workers {
            let ended = worker
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("sync worker panicked")));
            if result.is_ok() {
                result = ended;
            }
        }
        result
    })?;
    job.linked(rows.linked(), &mut vec![0; BUFFER])?;
    // Deletions follow every copy, children before their folders. Require the
    // source to still be there, or a disconnected drive would look empty.
    if review.summary.deletions > 0 && !job.keeps_extras(review)? {
        source.still_there()?;
        destination.still_there()?;
        for item in reverse(&review.records) {
            review.cancel.check()?;
            let item = item?;
            if item.row.action == Action::Delete {
                let result = rows
                    .parents
                    .open(&item.row.path)
                    .and_then(|dir| job.delete(&item, dir));
                job.settle(&item.row.path, result)?;
            }
        }
    }
    // Folder dates come last, because every change inside one updates its date.
    for item in reverse(&review.records) {
        review.cancel.check()?;
        let item = item?;
        if rows.unfinished(&item) {
            job.settle(&item.row.path, job.finish_folder(&item.row.path))?;
        }
    }
    source.still_there()?;
    drop(rows);
    finish(job, destination)
}

/// Everything has its name. Make it last through a power cut, then report.
pub(super) fn finish(job: Job<'_>, destination: &Root) -> io::Result<Outcome> {
    destination.still_there()?;
    if job.done.load(Relaxed) > 0 {
        destination.flush()?;
    }
    job.report();
    Ok(job.outcome())
}

/// A copy of a folder such as Documents keeps the macOS rule "everyone deny
/// delete". Lift only that rule, and only once the reviewed contents are gone.
#[cfg(target_os = "macos")]
fn remove_protected(dir: &File, name: &OsStr, live: &Stamp) -> io::Result<()> {
    use files::metadata::darwin::Acl;
    let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
    let folder = scan::open_directory(dir, name, (live.dev, live.ino))?;
    let acl = Acl::read(&folder)?.ok_or_else(denied)?;
    if !Acl::is_delete_guard(&acl.bytes()?) || !is_empty(&folder)? {
        return Err(denied());
    }
    Acl::install(None, &folder)?;
    fs::unlinkat(dir, name, AtFlags::REMOVEDIR).map_err(|e| {
        let _ = Acl::install(Some(&acl), &folder);
        e.into()
    })
}

#[cfg(target_os = "macos")]
fn is_empty(dir: &File) -> io::Result<bool> {
    for entry in fs::Dir::read_from(dir)? {
        if !matches!(entry?.file_name().to_bytes(), b"." | b"..") {
            return Ok(false);
        }
    }
    Ok(true)
}

#[test]
fn a_file_without_its_end_is_not_kept() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = File::open(temp.path())?;
    let cancel = Cancellation::default();
    let plan = Plan {
        items: 1,
        bytes: 0,
        skipped: Vec::new(),
        new: false,
        verify: true,
    };
    let job = Job::new(Some(&dir), &dir, &cancel, plan);
    let input = tempfile::tempfile()?;
    input.write_all_at(&[7; 5000], 0)?;
    let mut buffer = vec![0; 1024];
    job.write(&input, &tempfile::tempfile()?, 5000, &mut buffer)?;
    // The listing said more than the file holds now, with and without data.
    for size in [5001, 1 << 20] {
        let output = tempfile::tempfile()?;
        let error = job.write(&input, &output, size, &mut buffer).unwrap_err();
        job.skip(Path::new("file"), &error);
    }
    // A detail that the copy could not take has a reason of its own.
    job.skip(
        Path::new("tags"),
        &io::Error::from(io::ErrorKind::Unsupported),
    );
    let outcome = job.outcome();
    assert_eq!(outcome.skipped[0].kind, Skipped::SHORTER);
    assert_eq!(outcome.skipped.last().unwrap().kind, Skipped::DETAILS);
    Ok(())
}
