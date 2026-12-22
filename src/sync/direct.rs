//! One pass over an approved review, between two local folders.
//!
//! Files may change while this runs. Copy each one as it is now, move past
//! anything that vanished or cannot be read, and report it at the end. Two
//! rules hold throughout: a name always has its complete old or new contents,
//! and only reviewed items are deleted. After an interruption, sync again.
use super::apply::reverse;
use super::journal::CopyOutcome;
use super::scan::{self, Kind, Stamp};
use super::{records, stage, Action, Reason, Record, Review};
use crate::job::{Cancellation, Phase, Progress};
use crate::Skipped;
use rustix::fs::{self, AtFlags, Mode, OFlags};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{mpsc, Mutex};

const BATCH: usize = 64;
const BUFFER: usize = 1024 * 1024;

const GONE: &str = "no longer there";
const DENIED: &str = "permission denied";
const TAKEN: &str = "changed at the destination";
const FAILED: &str = "could not copy";

struct Job<'a> {
    source: &'a File,
    destination: &'a File,
    cancel: &'a Cancellation,
    prefix: String,
    next: AtomicUsize,
    done: AtomicUsize,
    bytes: AtomicU64,
    planned: (usize, u64),
    skipped: Mutex<Vec<Skipped>>,
    stop: AtomicBool,
}

/// The whole job must stop, not just this item.
fn fatal(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Interrupted
        || matches!(
            error.raw_os_error(),
            Some(libc::ENOSPC | libc::EDQUOT | libc::EROFS | libc::ENXIO | libc::ENODEV)
        )
}

/// Open a folder below a root without following a link anywhere in its path.
fn folder(root: &File, path: &Path) -> io::Result<File> {
    if path.as_os_str().is_empty() {
        return root.try_clone();
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    #[cfg(target_os = "linux")]
    {
        let resolve = fs::ResolveFlags::NO_SYMLINKS | fs::ResolveFlags::BENEATH;
        Ok(fs::openat2(root, path, flags, Mode::empty(), resolve)?.into())
    }
    #[cfg(target_os = "macos")]
    {
        const NOFOLLOW_ANY: u32 = 0x2000_0000;
        if path.as_os_str().len() < 1000 {
            let flags = flags | OFlags::from_bits_retain(NOFOLLOW_ANY as _);
            return Ok(fs::openat(root, path, flags, Mode::empty())?.into());
        }
        let mut dir = root.try_clone()?;
        for part in path {
            dir = fs::openat(&dir, part, flags | OFlags::NOFOLLOW, Mode::empty())?.into();
        }
        Ok(dir)
    }
}

fn parent(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new(""))
}

fn open_file(dir: &File, name: &OsStr) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Ok(fs::openat(dir, name, flags, Mode::empty())?.into())
}

impl Job<'_> {
    fn skip(&self, path: &Path, error: &io::Error) {
        let kind = match error.kind() {
            io::ErrorKind::NotFound => GONE,
            io::ErrorKind::PermissionDenied => DENIED,
            io::ErrorKind::AlreadyExists | io::ErrorKind::DirectoryNotEmpty => TAKEN,
            _ => FAILED,
        };
        self.skipped.lock().unwrap().push(Skipped {
            path: path.to_owned(),
            kind,
        });
    }

    /// Count a finished item, or record why it was left alone.
    fn settle(&self, path: &Path, result: io::Result<u64>) -> io::Result<()> {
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

    fn report(&self) {
        // Long files advance the byte count between reports.
        let processed = self
            .cancel
            .progress()
            .processed
            .max(self.bytes.load(Relaxed));
        self.cancel.report(Progress {
            phase: Phase::Syncing,
            entries: self.planned.0,
            bytes: self.planned.1,
            processed: processed.min(self.planned.1),
            published: self.done.load(Relaxed),
        });
    }

    fn temporary(&self) -> OsString {
        format!("{}{}", self.prefix, self.next.fetch_add(1, Relaxed)).into()
    }

    /// Swap a finished temporary item into its real name.
    fn land(&self, dir: &File, temp: &OsStr, name: &OsStr, replace: bool) -> io::Result<()> {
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

    fn copy(
        &self,
        (src, dst): (&File, &File),
        name: &OsStr,
        replace: bool,
        buffer: &mut [u8],
    ) -> io::Result<u64> {
        let live = scan::lookup(src, name)?;
        let temp = self.temporary();
        match live.kind {
            Kind::Link => {
                stage::link(src, name, &live, dst, &temp)?.ok_or(io::ErrorKind::NotFound)?;
                self.land(dst, &temp, name, replace)?;
                return Ok(0);
            }
            Kind::File if live.mode & 0o6000 == 0 => {}
            _ => return Err(io::Error::other("unsupported item")),
        }
        let result = stage::regular(src, name, &live, dst, &temp, buffer, self.cancel)
            .and_then(|staged| staged.ok_or_else(|| io::ErrorKind::NotFound.into()));
        if let Err(e) = result {
            let _ = fs::unlinkat(dst, &temp, AtFlags::empty());
            if e.kind() == io::ErrorKind::NotFound || fatal(&e) || self.steady(src, name, &live) {
                return Err(e);
            }
            // The file is in use. Take what it holds now. Its new date will
            // not match, so the next sync picks up whatever came later.
            if let Err(e) = self.snapshot((src, dst), name, &temp, buffer) {
                let _ = fs::unlinkat(dst, &temp, AtFlags::empty());
                return Err(e);
            }
        }
        self.land(dst, &temp, name, replace)?;
        Ok(live.size)
    }

    fn steady(&self, src: &File, name: &OsStr, before: &Stamp) -> bool {
        scan::lookup(src, name).is_ok_and(|now| now == *before)
    }

    fn snapshot(
        &self,
        (src, dst): (&File, &File),
        name: &OsStr,
        temp: &OsStr,
        buffer: &mut [u8],
    ) -> io::Result<()> {
        let mut input = open_file(src, name)?;
        let stamp = scan::metadata(fs::fstat(&input)?)?;
        if stamp.kind != Kind::File || stamp.mode & 0o6000 != 0 {
            return Err(io::Error::other("unsupported item"));
        }
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut output: File = fs::openat(dst, temp, flags, Mode::from_raw_mode(0o600))?.into();
        let mut left = stamp.size;
        while left > 0 {
            self.cancel.check()?;
            let limit = left.min(buffer.len() as u64) as usize;
            let n = input.read(&mut buffer[..limit])?;
            if n == 0 {
                break;
            }
            output.write_all(&buffer[..n])?;
            left -= n as u64;
        }
        stage::metadata::apply(&input, &output)?;
        stage::set_mode_time(&output, &stamp)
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
        let input = open_file(src, name)?;
        let output = open_file(dst, name)?;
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
        let dirs = folder(self.source, path).and_then(|s| Ok((s, folder(self.destination, path)?)));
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

    fn make_folder(&self, path: &Path, parent: &File, name: &OsStr) -> io::Result<()> {
        folder(self.source, path)?;
        match fs::mkdirat(parent, name, Mode::from_raw_mode(0o700)) {
            Err(rustix::io::Errno::EXIST) => folder(self.destination, path).map(drop),
            result => Ok(result?),
        }
    }

    fn finish_folder(&self, path: &Path) -> io::Result<u64> {
        let input = folder(self.source, path)?;
        let output = folder(self.destination, path)?;
        stage::metadata::apply(&input, &output)?;
        stage::set_mode_time(&output, &scan::metadata(fs::fstat(&input)?)?)?;
        Ok(0)
    }

    fn delete(&self, item: &Record, dir: &File) -> io::Result<u64> {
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
        let returned = folder(self.source, parent(&item.row.path))
            .and_then(|src| scan::lookup(&src, name))
            .is_ok();
        if !same || returned {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let flags = if directory {
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        fs::unlinkat(dir, name, flags)?;
        Ok(0)
    }

    /// Names that share one file at the source also share one in the copy.
    fn linked(&self, items: &[Record], buffer: &mut [u8]) -> io::Result<()> {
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
                    let dir = folder(self.destination, parent(other))?;
                    let temp = self.temporary();
                    fs::linkat(
                        &dir,
                        other.file_name().unwrap(),
                        &dst,
                        &temp,
                        AtFlags::empty(),
                    )?;
                    self.land(&dst, &temp, name, replace)?;
                    // Renaming between two names of one file leaves both.
                    let _ = fs::unlinkat(&dst, &temp, AtFlags::empty());
                    return Ok(0);
                }
                let src = folder(self.source, parent(path))?;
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

struct Parents<'a> {
    root: &'a File,
    recent: Option<(PathBuf, File)>,
}

impl Parents<'_> {
    fn open(&mut self, path: &Path) -> io::Result<&File> {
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

pub(super) fn run(review: &Review, id: &str, count: usize) -> io::Result<CopyOutcome> {
    #[cfg(target_os = "macos")]
    let _policy = scan::inhibit_hydration()?;
    let source = review.source.local()?;
    let destination = &review.destination;
    source.check_identity()?;
    destination.check_identity()?;
    source.check_pair(destination)?;
    let job = Job {
        source: &source.fd,
        destination: &destination.fd,
        cancel: &review.cancel,
        prefix: format!(".whisk-{}-", &id[..12]),
        next: AtomicUsize::new(0),
        done: AtomicUsize::new(0),
        bytes: AtomicU64::new(0),
        planned: (count, review.summary.bytes_to_copy),
        skipped: Mutex::new(Vec::new()),
        stop: AtomicBool::new(false),
    };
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
            let mut parents = Parents {
                root: job.destination,
                recent: None,
            };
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
                let special = match item.row.reason {
                    Reason::Special => item.source.as_ref().and_then(|s| s.kind.skipped()),
                    Reason::SkippedConflict => Some(Skipped::CONFLICT),
                    Reason::ConflictAlias => Some(Skipped::CONFLICT_ALIAS),
                    _ => None,
                };
                if let Some(kind) = special {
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
        let mut parents = Parents {
            root: job.destination,
            recent: None,
        };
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
    job.report();
    let mut skipped = job.skipped.into_inner().unwrap();
    skipped.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(CopyOutcome::direct(
        job.done.into_inner(),
        job.bytes.into_inner(),
        skipped,
    ))
}
