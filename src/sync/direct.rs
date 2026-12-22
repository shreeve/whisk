//! One pass over an approved review, between two local folders.
//!
//! Files may change while this runs. Copy each one as it is now, move past
//! anything that vanished or cannot be read, and report it at the end. Two
//! rules hold throughout: a name always has its complete old or new contents,
//! and only reviewed items are deleted. After an interruption, sync again.
pub(super) use super::apply::reverse;
use super::journal::CopyOutcome;
use super::scan::{self, Kind, Stamp};
use super::{records, stage, Action, Reason, Record, Review};
use crate::job::{Cancellation, Phase, Progress};
use crate::Skipped;
use rustix::fs::{self, AtFlags, Mode, OFlags};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{mpsc, Mutex};

const BATCH: usize = 64;
pub(super) const BUFFER: usize = 1024 * 1024;

pub(super) const TAKEN: &str = "changed at the destination";
pub(super) const FAILED: &str = "could not copy";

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

/// The volume cannot clone at all, so stop asking.
pub(super) fn retry_unfit(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::ENOTSUP | libc::EXDEV | libc::EOPNOTSUPP)
    )
}

/// Less storage than data means empty ranges, unless macOS compressed the file.
pub(super) fn sparse(file: &File, size: u64) -> io::Result<bool> {
    let live = file.metadata()?;
    #[cfg(target_os = "macos")]
    if std::os::macos::fs::MetadataExt::st_flags(&live) & libc::UF_COMPRESSED != 0 {
        return Ok(false);
    }
    Ok(live.blocks().saturating_mul(512) < size)
}

impl<'a> Job<'a> {
    pub(super) fn new(
        source: Option<&'a File>,
        destination: &'a File,
        cancel: &'a Cancellation,
        planned: (usize, u64),
        skipped: Vec<Skipped>,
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
            planned,
            skipped: Mutex::new(skipped),
            stop: AtomicBool::new(false),
        }
    }

    fn source_folder(&self, path: &Path) -> io::Result<File> {
        folder(self.source.ok_or(io::ErrorKind::InvalidInput)?, path)
    }

    pub(super) fn outcome(self) -> CopyOutcome {
        let mut skipped = self.skipped.into_inner().unwrap();
        skipped.sort_by(|a, b| a.path.cmp(&b.path));
        CopyOutcome::direct(self.done.into_inner(), self.bytes.into_inner(), skipped)
    }

    pub(super) fn skip(&self, path: &Path, error: &io::Error) {
        let kind = match error.kind() {
            io::ErrorKind::NotFound => Skipped::GONE,
            io::ErrorKind::PermissionDenied => Skipped::DENIED,
            io::ErrorKind::AlreadyExists | io::ErrorKind::DirectoryNotEmpty => TAKEN,
            _ => FAILED,
        };
        self.skipped.lock().unwrap().push(Skipped {
            path: path.to_owned(),
            kind,
        });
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
            entries: self.planned.0,
            bytes: self.planned.1,
            processed: self.moved.load(Relaxed).min(self.planned.1),
            published: self.done.load(Relaxed).min(self.planned.0),
        });
    }

    pub(super) fn temporary(&self) -> OsString {
        format!("{}{}", self.prefix, self.next.fetch_add(1, Relaxed)).into()
    }

    /// Swap a finished temporary item into its real name.
    pub(super) fn land(
        &self,
        dir: &File,
        temp: &OsStr,
        name: &OsStr,
        replace: bool,
    ) -> io::Result<()> {
        let result = if replace {
            fs::renameat(dir, temp, dir, name)
        } else {
            fs::renameat_with(dir, temp, dir, name, fs::RenameFlags::NOREPLACE)
        };
        result.map_err(|e| {
            let _ = fs::unlinkat(dir, temp, AtFlags::empty());
            e.into()
        })
    }

    pub(super) fn copy(
        &self,
        (src, dst): (&File, &File),
        name: &OsStr,
        replace: bool,
        buffer: &mut [u8],
    ) -> io::Result<u64> {
        let input = match scan::open_file(src, name) {
            // Only links refuse to open this way.
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                let live = scan::lookup(src, name)?;
                let temp = self.temporary();
                stage::link(src, name, &live, dst, &temp)?.ok_or(io::ErrorKind::NotFound)?;
                self.land(dst, &temp, name, replace)?;
                return Ok(0);
            }
            input => input?,
        };
        let stamp = scan::metadata(fs::fstat(&input)?)?;
        if stamp.kind != Kind::File || stamp.mode & 0o6000 != 0 {
            return Err(io::Error::other("unsupported item"));
        }
        // A clone appears complete, so a new one can take its name at once.
        #[cfg(target_os = "macos")]
        if stamp.dev == self.device {
            let temp = replace.then(|| self.temporary());
            let slot = temp.as_deref().unwrap_or(name);
            match fs::fclonefileat(&input, dst, slot, fs::CloneFlags::NOOWNERCOPY) {
                Ok(()) => {
                    let result = scan::open_file(dst, slot).and_then(|output| {
                        stage::metadata::apply(&input, &output)?;
                        let made = scan::metadata(fs::fstat(&output)?)?;
                        if (made.mode, made.mtime) != (stamp.mode, stamp.mtime) {
                            stage::set_mode_time(&output, &stamp)?;
                        }
                        Ok(())
                    });
                    if let Err(e) = result {
                        let _ = fs::unlinkat(dst, slot, AtFlags::empty());
                        return Err(e);
                    }
                    if let Some(temp) = &temp {
                        self.land(dst, temp, name, true)?;
                    }
                    self.moved.fetch_add(stamp.size, Relaxed);
                    return Ok(stamp.size);
                }
                Err(e) if !retry_unfit(&e.into()) => return Err(e.into()),
                Err(_) => {}
            }
        }
        let temp = self.temporary();
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let output: File = fs::openat(dst, &temp, flags, Mode::from_raw_mode(0o600))?.into();
        // A file may still be growing. Take what it holds now with the date
        // read above, so the next sync sees whatever came later.
        let result = self
            .write(&input, &output, stamp.size, buffer)
            .and_then(|()| {
                stage::metadata::apply(&input, &output)?;
                stage::set_mode_time(&output, &stamp)
            });
        drop(output);
        if let Err(e) = result {
            let _ = fs::unlinkat(dst, &temp, AtFlags::empty());
            return Err(e);
        }
        self.land(dst, &temp, name, replace)?;
        Ok(stamp.size)
    }

    /// Copy the data. Long empty ranges stay empty where both sides allow it.
    fn write(&self, input: &File, output: &File, size: u64, buffer: &mut [u8]) -> io::Result<()> {
        let mut at = 0;
        if sparse(input, size)? {
            // The filesystem fills short gaps as it stores the data. Empty
            // them again afterwards. A volume that cannot still has every byte.
            let mut holes = stage::Holes::default();
            while at < size {
                let start = match fs::seek(input, fs::SeekFrom::Data(at)) {
                    Err(rustix::io::Errno::NXIO) => size,
                    Err(_) => break,
                    Ok(start) => start.clamp(at, size),
                };
                holes.record(at, start)?;
                self.moved.fetch_add(start - at, Relaxed);
                at = start;
                if start == size {
                    output.set_len(size)?;
                    break;
                }
                let end = match fs::seek(input, fs::SeekFrom::Hole(start)) {
                    Ok(end) if end > start => end.min(size),
                    _ => size,
                };
                self.write_range(input, output, start..end, buffer)?;
                at = end;
            }
            self.write_range(input, output, at..size, buffer)?;
            let _ = holes.finish(output, self.cancel);
            return self.cancel.check();
        }
        self.write_range(input, output, at..size, buffer)
    }

    fn write_range(
        &self,
        input: &File,
        output: &File,
        mut range: Range<u64>,
        buffer: &mut [u8],
    ) -> io::Result<()> {
        while !range.is_empty() {
            self.cancel.check()?;
            let want = (range.end - range.start).min(buffer.len() as u64) as usize;
            let n = match input.read_at(&mut buffer[..want], range.start) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                n => n?,
            };
            if n == 0 {
                break; // It became shorter.
            }
            output.write_all_at(&buffer[..n], range.start)?;
            range.start += n as u64;
            self.moved.fetch_add(n as u64, Relaxed);
            if n == buffer.len() {
                self.report();
            }
        }
        Ok(())
    }

    /// The contents already match. Bring over the date, permissions, and tags.
    fn details(
        &self,
        dirs: (&File, &File),
        item: &Record,
        name: &OsStr,
        buffer: &mut [u8],
    ) -> io::Result<u64> {
        let (src, dst) = dirs;
        let reviewed = item.source.as_ref().ok_or(io::ErrorKind::InvalidData)?;
        if reviewed.kind == Kind::Link {
            return self.copy(dirs, name, true, buffer);
        }
        let input = scan::open_file(src, name)?;
        let output = scan::open_file(dst, name)?;
        let live = scan::metadata(fs::fstat(&input)?)?;
        let old = scan::metadata(fs::fstat(&output)?)?;
        // Never give older contents a newer file's date.
        let same = |a: &Stamp, b: &Stamp| (a.size, a.mtime) == (b.size, b.mtime);
        let compared = item
            .destination
            .as_ref()
            .ok_or(io::ErrorKind::InvalidData)?;
        if !same(&live, reviewed) || !same(&old, compared) {
            return self.copy(dirs, name, true, buffer);
        }
        stage::metadata::apply_reviewed(&input, &output, old.links)?;
        stage::set_mode_time(&output, &live)?;
        Ok(0)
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
            let name = item
                .row
                .path
                .file_name()
                .ok_or(io::ErrorKind::InvalidData)?;
            let result = match item.row.action {
                Action::Metadata => self.details((&src, &dst), item, name, buffer),
                action => self.copy((&src, &dst), name, action == Action::Replace, buffer),
            };
            self.settle(&item.row.path, result)?;
        }
        Ok(())
    }

    pub(super) fn make_folder(&self, path: &Path, parent: &File, name: &OsStr) -> io::Result<()> {
        if self.source.is_some() {
            self.source_folder(path)?;
        }
        match fs::mkdirat(parent, name, Mode::from_raw_mode(0o700)) {
            Err(rustix::io::Errno::EXIST) => folder(self.destination, path).map(drop),
            result => Ok(result?),
        }
    }

    pub(super) fn finish_folder(&self, path: &Path) -> io::Result<u64> {
        let input = self.source_folder(path)?;
        let output = folder(self.destination, path)?;
        stage::metadata::apply(&input, &output)?;
        stage::set_mode_time(&output, &scan::metadata(fs::fstat(&input)?)?)?;
        Ok(0)
    }

    fn delete(&self, item: &Record, dir: &File) -> io::Result<u64> {
        self.delete_unless(item, dir, |name| {
            self.source_folder(parent(&item.row.path))
                .and_then(|src| scan::lookup(&src, name))
                .is_ok()
        })
    }

    /// Remove a reviewed extra, unless the source now has that name.
    pub(super) fn delete_unless(
        &self,
        item: &Record,
        dir: &File,
        returned: impl FnOnce(&OsStr) -> bool,
    ) -> io::Result<u64> {
        let name = item
            .row
            .path
            .file_name()
            .ok_or(io::ErrorKind::InvalidData)?;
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
        let same = (live.kind, live.dev, live.ino) == (reviewed.kind, reviewed.dev, reviewed.ino)
            && (directory || (live.size, live.mtime) == (reviewed.size, reviewed.mtime));
        if !same || returned(name) {
            return Err(io::ErrorKind::AlreadyExists.into());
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
        replace: bool,
    ) -> io::Result<u64> {
        let dir = folder(self.destination, parent(other))?;
        let from = other.file_name().ok_or(io::ErrorKind::InvalidData)?;
        let temp = self.temporary();
        fs::linkat(&dir, from, dst, &temp, AtFlags::empty())?;
        self.land(dst, &temp, name, replace)?;
        // Renaming between two names of one file leaves both.
        let _ = fs::unlinkat(dst, &temp, AtFlags::empty());
        Ok(0)
    }

    /// Names that share one file at the source also share one in the copy.
    pub(super) fn linked(&self, items: &[Record], buffer: &mut [u8]) -> io::Result<()> {
        let mut first: HashMap<(u64, u64), &Path> = HashMap::new();
        for item in items {
            self.cancel.check()?;
            let path = item.row.path.as_path();
            let stamp = item.source.as_ref().ok_or(io::ErrorKind::InvalidData)?;
            let replace = item.row.action == Action::Replace;
            let result = (|| {
                let name = path.file_name().ok_or(io::ErrorKind::InvalidData)?;
                let dst = folder(self.destination, parent(path))?;
                if let Some(other) = first.get(&(stamp.dev, stamp.ino)) {
                    return self.link(other, &dst, name, replace);
                }
                let src = self.source_folder(parent(path))?;
                self.copy((&src, &dst), name, replace, buffer)
            })();
            if result.is_ok() {
                first.entry((stamp.dev, stamp.ino)).or_insert(path);
            }
            self.settle(path, result)?;
        }
        Ok(())
    }
}

/// Why the review itself leaves this item alone, if the outcome lists it.
pub(super) fn left_out(item: &Record) -> Option<&'static str> {
    match item.row.reason {
        // Only a new copy starts with conflicts, which are names in use.
        _ if item.row.action == Action::Conflict => Some(if item.destination.is_some() {
            Skipped::EXISTS
        } else {
            Skipped::CONFLICT
        }),
        Reason::Special => item.source.as_ref().and_then(|s| s.kind.skipped()),
        Reason::SkippedConflict => Some(Skipped::CONFLICT),
        Reason::ConflictAlias => Some(Skipped::CONFLICT_ALIAS),
        _ => None,
    }
}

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

pub(super) fn run(review: &Review, count: usize) -> io::Result<CopyOutcome> {
    #[cfg(target_os = "macos")]
    let _policy = scan::inhibit_hydration()?;
    let source = review.source.local()?;
    let destination = &review.destination;
    source.check_identity()?;
    destination.check_identity()?;
    source.check_pair(destination)?;
    let planned = (count, review.summary.bytes_to_copy);
    let job = Job::new(
        Some(&source.fd),
        &destination.fd,
        &review.cancel,
        planned,
        review.unread.clone(),
    );
    review.cancel.report(Progress::default());
    job.report();
    let mut linked = Vec::new();
    let mut failed = HashSet::new();
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8));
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
            let mut parents = Parents::new(job.destination);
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
                let item = item?;
                let path = &item.row.path;
                if let Some(kind) = left_out(&item) {
                    let path = path.clone();
                    job.skipped.lock().unwrap().push(Skipped { path, kind });
                    continue;
                }
                if !matches!(
                    item.row.action,
                    Action::Add | Action::Replace | Action::Metadata
                ) || (!failed.is_empty() && path.ancestors().any(|p| failed.contains(p)))
                {
                    continue;
                }
                let stamp = item.source.as_ref().ok_or(io::ErrorKind::InvalidData)?;
                if stamp.kind == Kind::Dir {
                    if item.row.action == Action::Add {
                        let name = path.file_name().ok_or(io::ErrorKind::InvalidData)?;
                        let made = parents
                            .open(path)
                            .and_then(|dir| job.make_folder(path, dir, name));
                        if let Err(e) = made {
                            if fatal(&e) {
                                return Err(e);
                            }
                            job.skip(path, &e);
                            failed.insert(path.clone());
                        }
                    }
                    continue;
                }
                if stamp.kind == Kind::File
                    && stamp.links > 1
                    && item.row.action != Action::Metadata
                {
                    linked.push(item);
                    continue;
                }
                let full = batch.len() == BATCH
                    || batch.iter().map(|i| i.row.bytes_to_copy).sum::<u64>() > 8 << 20
                    || batch.first().is_some_and(|b| {
                        parent(&b.row.path).as_os_str() != parent(path).as_os_str()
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
    job.linked(&linked, &mut vec![0; BUFFER])?;
    // Deletions follow every copy, children before their folders. Require the
    // source to still be there, or a disconnected drive would look empty.
    if review.summary.deletions > 0 {
        source.check_identity()?;
        destination.check_identity()?;
        let mut parents = Parents::new(job.destination);
        for item in reverse(&review.records) {
            review.cancel.check()?;
            let item = item?;
            if item.row.action == Action::Delete {
                let result = parents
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
        let path = &item.row.path;
        if matches!(item.row.action, Action::Add | Action::Metadata)
            && item.source.as_ref().is_some_and(|s| s.kind == Kind::Dir)
            && !path.ancestors().any(|p| failed.contains(p))
        {
            job.settle(path, job.finish_folder(path))?;
        }
    }
    source.still_there()?;
    destination.still_there()?;
    job.report();
    Ok(job.outcome())
}

/// A copy of a folder such as Documents keeps the macOS rule "everyone deny
/// delete". Lift only that rule, and only once the reviewed contents are gone.
#[cfg(target_os = "macos")]
fn remove_protected(dir: &File, name: &OsStr, live: &Stamp) -> io::Result<()> {
    use stage::metadata::darwin::Acl;
    let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
    let folder = scan::open_directory(dir, name, (live.dev, live.ino))?;
    let acl = Acl::read(&folder)?.ok_or_else(denied)?;
    if !Acl::is_delete_guard(&acl.bytes()?) || super::tree::count_children(&folder)? != 0 {
        return Err(denied());
    }
    Acl::install(None, &folder)?;
    fs::unlinkat(dir, name, AtFlags::REMOVEDIR).map_err(|e| {
        let _ = Acl::install(Some(&acl), &folder);
        e.into()
    })
}
