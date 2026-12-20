//! Streaming decoder for the single-root tar/PAX stream emitted by the sender.
use crate::{plan::Filters, stage::Ledger, ROOT};
use filetime::FileTime;
use std::fs::{self, File, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread;

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn member(path: &Path) -> io::Result<&Path> {
    if !path.starts_with(ROOT) || !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(invalid("invalid archive member path"));
    }
    Ok(path)
}

fn pax_time(raw: &str) -> io::Result<FileTime> {
    let bad = || invalid("invalid PAX modification time");
    let unsigned = raw.strip_prefix('-').unwrap_or(raw);
    let (seconds, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if fraction.len() > 9 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let secs = seconds.parse::<u64>().map_err(|_| bad())?;
    let nanos = fraction
        .bytes()
        .fold(0i128, |n, b| n * 10 + i128::from(b - b'0'))
        * 10i128.pow(9 - fraction.len() as u32);
    let mut ns = i128::from(secs) * 1_000_000_000 + nanos;
    if raw.starts_with('-') {
        ns = -ns;
    }
    Ok(FileTime::from_unix_time(
        ns.div_euclid(1_000_000_000).try_into().map_err(|_| bad())?,
        ns.rem_euclid(1_000_000_000) as u32,
    ))
}

struct Attributes {
    mode: u32,
    modified: FileTime,
}
impl Attributes {
    fn read(entry: &mut tar::Entry<'_, impl Read>) -> io::Result<Self> {
        let mode = entry.header().mode()? & 0o777;
        if let Some(fields) = entry.pax_extensions()? {
            for field in fields {
                let field = field?;
                if field.key_bytes() == b"mtime" {
                    return Ok(Self {
                        mode,
                        modified: pax_time(field.value().map_err(|_| invalid("invalid mtime"))?)?,
                    });
                }
            }
        }
        Ok(Self {
            mode,
            modified: FileTime::from_unix_time(entry.header().mtime()? as i64, 0),
        })
    }

    fn apply(&self, path: &Path) -> io::Result<()> {
        filetime::set_file_mtime(path, self.modified)?;
        fs::set_permissions(path, Permissions::from_mode(self.mode))
    }
}

#[derive(Default)]
pub(crate) struct Prepared {
    pub skipped: Vec<crate::Skipped>,
    pub entries: u64,
    pub bytes: u64,
    ledger: Option<Arc<Ledger>>,
    directories: Vec<(PathBuf, Attributes, usize)>,
    hard_links: Vec<(PathBuf, PathBuf, usize)>,
    symlinks: Vec<(PathBuf, PathBuf, FileTime, usize)>,
}

impl Prepared {
    // No symlinks may exist while resolving hard link sources. All writers
    // must finish first, including those holding the initial copy of an inode.
    fn link_files(&mut self) -> io::Result<()> {
        let mut originals = std::collections::HashMap::<&Path, crate::stage::Linked>::new();
        for (path, first, _) in &self.hard_links {
            let meta = fs::symlink_metadata(first)?;
            if !meta.is_file() {
                return Err(invalid("invalid hard link"));
            }
            if let Some(ledger) = &self.ledger {
                use std::collections::hash_map::Entry;
                match originals.entry(first.as_path()) {
                    Entry::Vacant(v) => {
                        v.insert(ledger.before_link(first, meta)?);
                    }
                    Entry::Occupied(mut v) => v.get_mut().links += 1,
                }
            }
            fs::hard_link(first, path)?;
        }
        if let Some(ledger) = &self.ledger {
            ledger.relink(originals)?;
            for (path, _, index) in &self.hard_links {
                ledger.put(*index, path, &fs::symlink_metadata(path)?)?;
            }
        }
        self.hard_links.clear();
        for (path, target, time, index) in self.symlinks.drain(..) {
            symlink(target, &path)?;
            filetime::set_symlink_file_times(&path, time, time)?;
            if let Some(ledger) = &self.ledger {
                ledger.put(index, &path, &fs::symlink_metadata(&path)?)?;
            }
        }
        Ok(())
    }

    // Children and links change their parent timestamps. Finalize deepest first.
    pub fn finish_directories(&self) -> io::Result<()> {
        let Some(ledger) = &self.ledger else {
            for (path, attrs, _) in self.directories.iter().rev() {
                attrs.apply(path)?;
            }
            return Ok(());
        };
        let root = ledger.open_root()?;
        let apply = |i: usize| -> io::Result<()> {
            let (path, attrs, index) = &self.directories[i];
            let dir = ledger.open_folder(&root, path).map_err(|e| at(path, e))?;
            filetime::set_file_handle_times(&dir, None, Some(attrs.modified))
                .map_err(|e| at(path, e))?;
            dir.set_permissions(Permissions::from_mode(attrs.mode))
                .map_err(|e| at(path, e))?;
            ledger.put(*index, path, &dir.metadata()?)
        };
        // A restrictive chmod must wait for every child. Files at the same
        // depth have no ordering dependency. Keep receipt slots in wire order.
        let mut levels = Vec::<Vec<usize>>::new();
        for (i, (path, _, _)) in self.directories.iter().enumerate() {
            let depth = path.components().count();
            if depth >= levels.len() {
                levels.resize_with(depth + 1, Vec::new);
            }
            levels[depth].push(i);
        }
        let workers = crate::stage::threads();
        for level in levels.iter().rev() {
            crate::check_cancelled()?;
            if level.len() < 256 || workers == 1 {
                for &i in level {
                    apply(i)?;
                }
                continue;
            }
            thread::scope(|scope| -> io::Result<()> {
                let mut jobs = Vec::new();
                for chunk in level.chunks(level.len().div_ceil(workers)) {
                    jobs.push(thread::Builder::new().spawn_scoped(
                        scope,
                        move || -> io::Result<()> {
                            for &i in chunk {
                                apply(i)?;
                            }
                            Ok(())
                        },
                    )?);
                }
                for job in jobs {
                    job.join()
                        .map_err(|_| io::Error::other("folder writer panicked"))??;
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    pub fn stage_seal(&self, batch: &Path) -> io::Result<Option<String>> {
        self.ledger
            .as_ref()
            .map(|ledger| {
                ledger.finish(
                    batch,
                    self.entries - self.skipped.len() as u64,
                    self.directories.iter().map(|d| d.0.as_path()),
                )
            })
            .transpose()
    }

    pub fn allow_cleanup(&self) {
        for (path, _, _) in &self.directories {
            let _ = fs::set_permissions(path, Permissions::from_mode(0o700));
        }
    }
}

const SMALL_FILE: u64 = 128 * 1024;

struct Job {
    index: usize,
    ledger: Option<Arc<Ledger>>,
    path: PathBuf,
    attrs: Attributes,
    data: Vec<u8>,
}

fn at(path: &Path, err: io::Error) -> io::Error {
    io::Error::new(err.kind(), format!("{path:?}: {err}"))
}

fn create(path: &Path) -> io::Result<File> {
    File::options().write(true).create_new(true).open(path)
}

fn finish(file: &mut File, attrs: &Attributes) -> io::Result<()> {
    file.flush()?;
    filetime::set_file_handle_times(file, None, Some(attrs.modified))?;
    file.set_permissions(Permissions::from_mode(attrs.mode))
}

impl Job {
    fn write(self, written: &AtomicU64) -> io::Result<()> {
        let mut file = create(&self.path).map_err(|e| at(&self.path, e))?;
        file.write_all(&self.data).map_err(|e| at(&self.path, e))?;
        finish(&mut file, &self.attrs).map_err(|e| at(&self.path, e))?;
        if let Some(ledger) = self.ledger {
            ledger.put(self.index, &self.path, &file.metadata()?)?;
        }
        written.fetch_add(self.data.len() as u64, Relaxed);
        Ok(())
    }
}

// The decoder counts as one writer. Small jobs go to bounded queues. When a
// queue fills, the decoder does that write itself instead of waiting for space.
struct Writers<'scope, 'env> {
    scope: &'scope thread::Scope<'scope, 'env>,
    limit: usize,
    queues: Vec<SyncSender<Job>>,
    handles: Vec<thread::ScopedJoinHandle<'scope, io::Result<()>>>,
    next: usize,
    written: &'scope AtomicU64,
}

impl Writers<'_, '_> {
    fn submit(&mut self, job: Job) -> io::Result<()> {
        // Start workers only when the tree has small files to schedule.
        if self.queues.len() < self.limit - 1 {
            let (tx, rx) = sync_channel::<Job>(2);
            let written = self.written;
            self.handles.push(self.scope.spawn(move || {
                for job in rx {
                    job.write(written)?;
                }
                Ok(())
            }));
            self.queues.push(tx);
            self.next = self.queues.len() - 1;
        }
        let queue = &self.queues[self.next];
        self.next = (self.next + 1) % self.queues.len();
        match queue.try_send(job) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(job)) => job.write(self.written),
            // Join returns the worker's original error.
            Err(TrySendError::Disconnected(_)) => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }
    fn join(self) -> io::Result<()> {
        drop(self.queues);
        for worker in self.handles {
            worker
                .join()
                .map_err(|_| io::Error::other("receiver writer panicked"))??;
        }
        Ok(())
    }
}

pub(crate) fn receive(
    input: impl Read,
    stage: &Path,
    writers: usize,
    filters: &Filters,
    mut progress: impl FnMut(u64),
) -> io::Result<Prepared> {
    let written = AtomicU64::new(0);
    let mut last = 0;
    let mut report = || {
        let bytes = written.load(Relaxed);
        if bytes > last || filters.receiving.is_some() {
            progress(bytes);
            last = bytes;
        }
    };
    let mut result = thread::scope(|scope| {
        let mut pool = Writers {
            scope,
            limit: writers,
            queues: Vec::new(),
            handles: Vec::new(),
            next: 0,
            written: &written,
        };
        let parsed = decode(input, stage, &mut pool, filters, &mut report);
        pool.join()?;
        parsed
    })?;
    report();
    if result.bytes != written.load(Relaxed) {
        return Err(invalid("incomplete receiver writes"));
    }
    result.link_files()?;
    Ok(result)
}

fn decode(
    input: impl Read,
    stage: &Path,
    pool: &mut Writers<'_, '_>,
    filters: &Filters,
    mut report: impl FnMut(),
) -> io::Result<Prepared> {
    let mut result = Prepared {
        ledger: filters.stage_receipt.then(|| Arc::new(Ledger::new(stage))),
        ..Prepared::default()
    };
    let mut archive = tar::Archive::new(input);
    let mut roots = 0;

    let mut buf = vec![0u8; crate::MIB];
    for item in archive.entries()? {
        crate::check_cancelled()?;
        let mut entry = item?;
        let name = entry.path()?.into_owned();
        let path = stage.join(member(&name)?);
        let kind = entry.header().entry_type();
        let skipped = crate::Skipped::from_header(&name, kind.as_byte());
        if result.entries == 0
            && (name != Path::new(ROOT)
                || !(kind.is_dir() || kind.is_file() || kind.is_symlink() || skipped.is_some()))
        {
            return Err(invalid("invalid archive root"));
        }
        if !filters.roots.is_empty() {
            if name == Path::new(ROOT) {
                if !kind.is_dir() {
                    return Err(invalid("expected a batch directory"));
                }
                fs::create_dir(&path)?;
                fs::set_permissions(&path, Permissions::from_mode(0o700))?;
                result.entries += 1;
                continue;
            }
            if name.parent() == Some(Path::new(ROOT)) {
                if !filters.roots.contains_key(name.file_name().unwrap())
                    || !(kind.is_dir()
                        || kind.is_file()
                        || kind.is_hard_link()
                        || kind.is_symlink()
                        || skipped.is_some())
                {
                    return Err(invalid("unexpected batch member"));
                }
                roots += 1;
            }
        }
        if let Some(item) = skipped {
            if entry.size() != 0 {
                return Err(invalid("unexpected special file payload"));
            }
            result.skipped.push(item);
            result.entries += 1;
            continue;
        }
        if kind.is_file() || kind.is_hard_link() {
            if let Some(tracker) = &filters.receiving {
                tracker.lock().unwrap().advance(1, &name);
                report();
            }
        }
        let index = result.entries as usize - result.skipped.len();
        let attrs = Attributes::read(&mut entry)?;
        if kind.is_dir() {
            fs::create_dir(&path).map_err(|e| at(&name, e))?;
            result.directories.push((path, attrs, index));
        } else if kind.is_file() {
            let size = entry.size();
            if pool.limit > 1 && size <= SMALL_FILE && name != Path::new(ROOT) {
                let mut data = vec![0; size as usize];
                entry.read_exact(&mut data)?;
                pool.submit(Job {
                    path,
                    attrs,
                    data,
                    index,
                    ledger: result.ledger.clone(),
                })?;
                report();
            } else {
                let mut file = create(&path).map_err(|e| at(&name, e))?;
                let mut left = size;
                while left > 0 {
                    crate::check_cancelled()?;
                    let n = left.min(buf.len() as u64) as usize;
                    entry.read_exact(&mut buf[..n])?;
                    file.write_all(&buf[..n]).map_err(|e| at(&name, e))?;
                    pool.written.fetch_add(n as u64, Relaxed);
                    report();
                    left -= n as u64;
                }
                finish(&mut file, &attrs).map_err(|e| at(&name, e))?;
                if let Some(ledger) = &result.ledger {
                    ledger.put(index, &path, &file.metadata()?)?;
                }
            }
            result.bytes += size;
        } else if kind.is_hard_link() || kind.is_symlink() {
            let target = entry
                .link_name()?
                .ok_or_else(|| invalid("missing link target"))?
                .into_owned();
            if kind.is_hard_link() {
                let first = stage.join(member(&target)?);
                result.hard_links.push((path, first, index));
            } else {
                // No symlinks exist while writing files or resolving hard links.
                if !path.parent().is_some_and(Path::is_dir) {
                    return Err(invalid("missing symlink parent"));
                }
                result.symlinks.push((path, target, attrs.modified, index));
            }
        } else {
            return Err(invalid("unsupported archive entry"));
        }
        result.entries += 1;
    }

    if roots != filters.roots.len() {
        return Err(invalid("incomplete batch"));
    }

    // The tar iterator consumes one zero block (and also accepts plain EOF).
    // Whisk requires the second block, followed by the end of this payload.
    let mut tail = archive.into_inner();
    let mut end = [0; 512];
    tail.read_exact(&mut end)?;
    if result.entries == 0 || end != [0; 512] || tail.read(&mut end[..1])? != 0 {
        return Err(invalid("invalid archive terminator"));
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sender::{Encoder, Source};

    #[test]
    fn failed_worker_returns_the_filesystem_error_and_joins_all_writers() {
        // Two jobs attempt to create the same member. No overwrite is allowed,
        // even when one of the jobs finishes after the decoder reaches EOF.
        let mut archive = tar::Builder::new(Vec::new());
        for (name, kind, data) in [
            ("root", tar::EntryType::Directory, ""),
            ("root/same", tar::EntryType::Regular, "first"),
            ("root/same", tar::EntryType::Regular, "second"),
        ] {
            let mut header = tar::Header::new_ustar();
            header.set_entry_type(kind);
            header.set_size(data.len() as u64);
            header.set_mode(0o700);
            header.set_mtime(0);
            archive
                .append_data(&mut header, name, data.as_bytes())
                .unwrap();
        }
        let bytes = archive.into_inner().unwrap();
        for writers in [1, 2, 4, 8] {
            let dir = tempfile::tempdir().unwrap();
            let err = receive(
                bytes.as_slice(),
                dir.path(),
                writers,
                &Filters::default(),
                |_| {},
            )
            .err()
            .expect("duplicate member");
            assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
            let contents = fs::read_to_string(dir.path().join("root/same")).unwrap();
            assert!(contents == "first" || contents == "second");
        }
    }

    #[test]
    fn boundary_sizes_and_link_dependencies_match_for_every_writer_count() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("source");
        fs::create_dir(&src).unwrap();
        let limit = SMALL_FILE as usize;
        let sizes = [0, 1, limit - 1, limit, limit + 1, crate::MIB + 1];
        for (i, size) in sizes.iter().enumerate() {
            fs::write(src.join(i.to_string()), vec![i as u8; *size]).unwrap();
        }
        fs::hard_link(src.join("3"), src.join("3a")).unwrap();
        symlink("3a", src.join("3b")).unwrap();
        let mut bytes = Vec::new();
        let input = Source {
            disk: &src,
            member: Path::new(ROOT),
            staging_name: None,
            filters: None,
        };
        Encoder {
            jobs: 4,
            batch: 1,
            nanos: true,
        }
        .send(&input, &mut bytes)
        .unwrap();
        let expected = sizes.iter().sum::<usize>() as u64;
        for writers in [1, 2, 4, 8] {
            let dest = tempfile::tempdir().unwrap();
            let mut last = 0;
            let received = receive(
                bytes.as_slice(),
                dest.path(),
                writers,
                &Filters::default(),
                |n| {
                    assert!(n > last && n <= expected);
                    last = n;
                },
            )
            .unwrap();
            assert_eq!(last, expected);
            assert_eq!(received.bytes, expected);
            let root = dest.path().join(ROOT);
            for (i, size) in sizes.iter().enumerate() {
                assert_eq!(
                    fs::read(root.join(i.to_string())).unwrap(),
                    vec![i as u8; *size]
                );
            }
            assert_eq!(
                root.join("3").metadata().unwrap().ino(),
                root.join("3a").metadata().unwrap().ino()
            );
            assert_eq!(fs::read_link(root.join("3b")).unwrap(), Path::new("3a"));
        }
    }

    #[test]
    fn special_records_never_create_files() {
        for (tag, kind) in [
            (b'6', "named pipe"),
            (b'Q', "Unix socket"),
            (b'3', "character device"),
            (b'4', "block device"),
        ] {
            let stage = tempfile::tempdir().unwrap();
            let mut archive = tar::Builder::new(Vec::new());
            let mut header = tar::Header::new_ustar();
            header.set_entry_type(tar::EntryType::new(tag));
            header.set_size(0);
            archive
                .append_data(&mut header, "root", io::empty())
                .unwrap();
            let bytes = archive.into_inner().unwrap();
            let result = receive(
                bytes.as_slice(),
                stage.path(),
                1,
                &Filters::default(),
                |_| {},
            )
            .unwrap();
            assert_eq!(result.skipped.len(), 1);
            assert_eq!(result.skipped[0].kind, kind);
            assert_eq!(result.bytes, 0);
            assert_eq!(fs::read_dir(stage.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn requires_complete_payload_and_both_end_blocks() {
        let src = tempfile::NamedTempFile::new().unwrap();
        fs::write(src.path(), b"payload").unwrap();
        let mut bytes = Vec::new();
        let input = Source {
            disk: src.path(),
            member: Path::new(ROOT),
            staging_name: None,
            filters: None,
        };
        Encoder {
            jobs: 1,
            batch: 1,
            nanos: false,
        }
        .send(&input, &mut bytes)
        .unwrap();
        let check = |data: &[u8]| {
            let dir = tempfile::tempdir().unwrap();
            receive(data, dir.path(), 4, &Filters::default(), |_| {}).is_ok()
        };
        assert!(check(&bytes));
        for size in [
            0,
            7,
            512,
            514,
            bytes.len() - 1024,
            bytes.len() - 512,
            bytes.len() - 1,
        ] {
            assert!(!check(&bytes[..size]), "accepted {size} bytes");
        }
        bytes.push(0);
        assert!(!check(&bytes));
        bytes.pop();
        bytes[1] ^= 1;
        assert!(!check(&bytes));
    }

    #[test]
    fn restrict_members_to_the_staged_root() {
        for path in [
            "/root/file",
            "root/../other",
            "sibling",
            "root/sub/../../escape",
        ] {
            assert!(member(Path::new(path)).is_err());
        }
    }

    #[test]
    fn fractional_times_do_not_round_to_float_precision() {
        let t = pax_time("-0.125").unwrap();
        assert_eq!((t.unix_seconds(), t.nanoseconds()), (-1, 875_000_000));
        assert_eq!(pax_time("1700000000.000000001").unwrap().nanoseconds(), 1);
        assert!(pax_time("0.invalid").is_err());
    }
}

#[cfg(test)]
mod bench;
