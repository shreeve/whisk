//! Parallel, ordered tar producer for macOS and Linux.
//! Use a stable source tree. See docs/verification.md for metadata limits.
use crate::plan::{FileProgress, Filters};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::thread;

const MIB: usize = 1024 * 1024;
const DEPTH: usize = 8;

/// One archive root. Filesystem names never determine where a receiver publishes it.
pub struct Source<'a> {
    pub disk: &'a Path,
    pub member: &'a Path,
    pub filters: Option<&'a Filters>,
    pub staging_name: Option<&'a OsStr>,
}

impl<'a> Source<'a> {
    pub(crate) fn for_copy(disk: &'a Path, stage: &'a Path, filters: &'a Filters) -> Self {
        Self {
            disk,
            member: Path::new(crate::ROOT),
            staging_name: stage.file_name(),
            filters: Some(filters),
        }
    }

    fn resolve(&self, name: &Path) -> PathBuf {
        let tail = name
            .strip_prefix(self.member)
            .expect("walker stays under the root");
        if tail.as_os_str().is_empty() {
            self.disk.to_owned()
        } else if let Some(filters) = self.filters.filter(|f| !f.roots.is_empty()) {
            let mut parts = tail.iter();
            let root = &filters.roots[parts.next().unwrap()];
            if parts.as_path().as_os_str().is_empty() {
                root.components().as_path().to_owned()
            } else {
                root.join(parts.as_path())
            }
        } else {
            self.disk.join(tail)
        }
    }

    // Only a live, addition-only selection can omit a descendant that
    // vanished before its header. Top-level operands are always mandatory.
    fn lookup<T>(&self, p: &Path, result: io::Result<T>) -> io::Result<Option<T>> {
        match result {
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && self
                        .filters
                        .is_some_and(|f| f.stage_receipt && !f.selected.is_empty())
                    && p != self.member
                    && p.parent() != Some(self.member) =>
            {
                Ok(None)
            }
            other => other.map(Some),
        }
    }

    fn select(&self, name: &Path) -> io::Result<bool> {
        if self.staging_name.is_some() && name.file_name() == self.staging_name {
            return Err(error("destination staging area encountered in source"));
        }
        // The synthetic archive root is never subject to basename filters.
        Ok(name == self.member
            || (name.parent() == Some(self.member)
                && self.filters.is_some_and(|f| !f.roots.is_empty()))
            || !self.filters.is_some_and(|filters| {
                filters
                    .excluded
                    .iter()
                    .any(|n| name.file_name() == Some(n.as_os_str()))
            }))
    }
}

pub struct Encoder {
    pub jobs: usize,
    pub batch: usize,
    pub nanos: bool,
}

#[derive(Debug)]
pub struct Sent {
    pub skipped: Vec<crate::Skipped>,
    pub entries: u64,
    pub bytes: u64,
}
fn error(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}
fn cancelled() -> io::Error {
    error("transfer cancelled")
}
fn at(p: &Path, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{p:?}: {e}"))
}

// POSIX ustar header, with per-entry pax records for fields that do not fit.
fn oct(dst: &mut [u8], mut value: u64) {
    let len = dst.len();
    for v in dst[..len - 1].iter_mut().rev() {
        *v = b'0' + (value & 7) as u8;
        value >>= 3;
    }
    debug_assert_eq!(value, 0);
}
fn pax(out: &mut Vec<u8>, key: &str, value: &[u8]) {
    let base = key.len() + value.len() + 3; // space, '=', newline
    let mut n = base + 1;
    loop {
        let next = base + n.ilog10() as usize + 1;
        if n == next {
            break;
        }
        n = next;
    }
    write!(out, "{n} {key}=").unwrap();
    out.extend_from_slice(value);
    out.push(b'\n');
}
fn finish(h: &mut [u8; 512]) {
    h[257..265].copy_from_slice(b"ustar\0\x30\x30");
    h[148..156].fill(b' ');
    let sum: u64 = h.iter().map(|&x| x as u64).sum();
    h[154] = 0;
    oct(&mut h[148..155], sum);
}
fn pad(w: &mut impl Write, n: u64) -> io::Result<()> {
    let k = (512 - (n as usize & 511)) & 511;
    if k > 0 {
        w.write_all(&[0u8; 512][..k])?;
    }
    Ok(())
}
fn field(dst: &mut [u8], data: &[u8]) {
    dst[..data.len()].copy_from_slice(data);
}
fn header(
    w: &mut impl Write,
    path: &Path,
    m: &Metadata,
    kind: u8,
    target: Option<&Path>,
    nanos: bool,
) -> io::Result<()> {
    let mut h = [0u8; 512];
    let mut ext = Vec::new();
    let name = path.as_os_str().as_bytes();
    let link = target.map_or(&[][..], |p| p.as_os_str().as_bytes());
    if std::str::from_utf8(name).is_err() || std::str::from_utf8(link).is_err() {
        return Err(error("non-UTF-8 name or link target"));
    }
    if name.len() <= 100 {
        field(&mut h[..100], name);
    } else if let Some(i) = (1..=155.min(name.len() - 1))
        .rev()
        .find(|&i| name[i] == b'/' && name.len() - i - 1 <= 100)
    {
        field(&mut h[345..500], &name[..i]);
        field(&mut h[..100], &name[i + 1..]);
    } else {
        pax(&mut ext, "path", name);
        field(&mut h[..100], b"PaxEntry");
    }
    if link.len() <= 100 {
        field(&mut h[157..257], link);
    } else {
        pax(&mut ext, "linkpath", link);
        field(&mut h[157..257], b"PaxLink");
    }
    h[156] = kind;
    oct(&mut h[100..108], (m.mode() & 0o7777) as u64);
    for (start, key, value) in [(108, "uid", m.uid()), (116, "gid", m.gid())] {
        if value >= 1 << 21 {
            pax(&mut ext, key, value.to_string().as_bytes());
        } else {
            oct(&mut h[start..start + 8], value.into());
        }
    }
    let size = if kind == b'0' { m.len() } else { 0 };
    if size >= 1 << 33 {
        // Readers parse the ustar field before applying the PAX size override.
        oct(&mut h[124..136], 0);
        pax(&mut ext, "size", size.to_string().as_bytes());
    } else {
        oct(&mut h[124..136], size);
    }
    let sec = m.mtime();
    if (0..(1i64 << 33)).contains(&sec) {
        oct(&mut h[136..148], sec as u64);
    }
    if nanos && m.mtime_nsec() != 0 {
        let nt = i128::from(sec) * 1_000_000_000 + i128::from(m.mtime_nsec());
        let val = format!(
            "{}{}.{:09}",
            if nt < 0 { "-" } else { "" },
            nt.abs() / 1_000_000_000,
            nt.abs() % 1_000_000_000
        );
        pax(&mut ext, "mtime", val.as_bytes());
    } else if !(0..(1i64 << 33)).contains(&sec) {
        pax(&mut ext, "mtime", sec.to_string().as_bytes());
    }
    if !ext.is_empty() {
        let mut x = [0u8; 512];
        field(&mut x[..100], b"PaxHeaders/entry");
        oct(&mut x[100..108], 0o600);
        oct(&mut x[108..116], 0);
        oct(&mut x[116..124], 0);
        oct(&mut x[124..136], ext.len() as u64);
        oct(&mut x[136..148], 0);
        x[156] = b'x';
        finish(&mut x);
        w.write_all(&x)?;
        w.write_all(&ext)?;
        pad(w, ext.len() as u64)?;
    }
    finish(&mut h);
    w.write_all(&h)
}

#[cfg(target_os = "macos")]
const NOFOLLOW: i32 = 0x100;
#[cfg(target_os = "linux")]
const NOFOLLOW: i32 = 0x20000;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
compile_error!("ptar supports macOS and Linux");
fn identity(m: &Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    )
}
fn open_regular(disk: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(NOFOLLOW | rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(disk)
}

fn regular(
    w: &mut impl Sink,
    mut file: File,
    p: &Path,
    m: &Metadata,
    nanos: bool,
) -> io::Result<()> {
    if identity(&file.metadata()?) != identity(m) {
        return Err(error("changed before read"));
    }
    header(w, p, m, b'0', None, nanos)?;
    w.body(&mut file, m.len())?;
    if identity(&file.metadata()?) != identity(m) {
        return Err(error("changed during read"));
    }
    pad(w, m.len())
}

// Each producer owns a private FIFO. Only the coordinator writes the output stream.
// The shared-link exception is serialized so different batches can refer to
// the first path of an inode without racing or writing forward references.
trait Sink: Write {
    fn body(&mut self, input: &mut File, len: u64) -> io::Result<()>;
}
struct Slot {
    files: FileProgress,
    bytes: Box<[u8]>,
    used: usize,
}
enum Piece {
    Data(Slot),
    Link(PathBuf, Metadata),
    Skipped(crate::Skipped),
    Vanished,
    EndBatch,
    Done,
    Failed(io::Error),
}
struct Producer {
    tx: SyncSender<Piece>,
    pool: Receiver<Slot>,
    buf: Option<Slot>,
}
impl Producer {
    fn reserve(&mut self) -> io::Result<&mut Slot> {
        if self.buf.is_none() {
            self.buf = Some(self.pool.recv().map_err(|_| cancelled())?);
        }
        Ok(self.buf.as_mut().unwrap())
    }
    fn send(&self, x: Piece) -> io::Result<()> {
        self.tx.send(x).map_err(|_| cancelled())
    }
}
impl Write for Producer {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        let slot = self.reserve()?;
        let n = b.len().min(MIB - slot.used);
        slot.bytes[slot.used..slot.used + n].copy_from_slice(&b[..n]);
        slot.used += n;
        if slot.used == MIB {
            self.flush()?;
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        if let Some(buf) = self.buf.take() {
            self.send(Piece::Data(buf))?;
        }
        Ok(())
    }
}
impl Sink for Producer {
    // Read file payload directly into a recycled slot, even for multi-GB files.
    fn body(&mut self, input: &mut File, mut left: u64) -> io::Result<()> {
        while left > 0 {
            let slot = self.reserve()?;
            let n = ((MIB - slot.used) as u64).min(left) as usize;
            input.read_exact(&mut slot.bytes[slot.used..slot.used + n])?;
            slot.used += n;
            left -= n as u64;
            if slot.used == MIB {
                self.flush()?;
            }
        }
        Ok(())
    }
}
fn entry(source: &Source, w: &mut Producer, p: &Path, nanos: bool) -> io::Result<()> {
    if p == source.member && source.filters.is_some_and(|f| !f.roots.is_empty()) {
        // No source owns the enclosing directory or supplies its permissions.
        let mut root = tar::Header::new_ustar();
        root.set_path(p)?;
        root.set_entry_type(tar::EntryType::Directory);
        root.set_size(0);
        root.set_mode(0o700);
        root.set_mtime(0);
        root.set_cksum();
        return w.write_all(root.as_bytes());
    }
    let disk = source.resolve(p);
    let Some(m) = source.lookup(p, fs::symlink_metadata(&disk))? else {
        return w.send(Piece::Vanished);
    };
    if let Some(expected) = source.filters.and_then(|f| f.expected_file) {
        if !m.is_file() || [m.dev(), m.ino(), m.len()] != expected || p != source.member {
            return Err(error("reviewed source file changed"));
        }
    }
    if m.is_dir() {
        header(w, p, &m, b'5', None, nanos)
    } else if m.is_symlink() {
        let Some(target) = source.lookup(p, fs::read_link(&disk))? else {
            return w.send(Piece::Vanished);
        };
        header(w, p, &m, b'2', Some(&target), nanos)
    } else if !m.is_file() {
        let t = m.file_type();
        let tag = if t.is_fifo() {
            b'6'
        } else if t.is_socket() {
            b'Q'
        } else if t.is_char_device() {
            b'3'
        } else if t.is_block_device() {
            b'4'
        } else {
            return Err(error("unknown file type"));
        };
        // The standalone tar generator has no peer to interpret these records.
        if source.filters.is_none() {
            return Err(error("unsupported special file"));
        }
        header(w, p, &m, tag, None, nanos)?;
        w.send(Piece::Skipped(crate::Skipped::from_header(p, tag).unwrap()))
    } else if m.nlink() > 1 {
        w.flush()?;
        w.send(Piece::Link(p.to_owned(), m))
    } else {
        let Some(file) = source.lookup(p, open_regular(&disk))? else {
            return w.send(Piece::Vanished);
        };
        // Mark the slot containing this file's header. Only the ordered merge
        // reports progress, so parallel readers cannot run the display ahead.
        if source.filters.is_some_and(|f| f.sending.is_some()) {
            w.reserve()?.files.advance(1, p);
        }
        regular(w, file, p, &m, nanos)
    }
}
fn work(
    source: &Source,
    mut w: Producer,
    jobs: Receiver<Vec<PathBuf>>,
    nanos: bool,
) -> io::Result<()> {
    for batch in jobs {
        for p in batch {
            if let Err(e) = entry(source, &mut w, &p, nanos) {
                return w.send(Piece::Failed(at(&p, e)));
            }
        }
        w.flush()?;
        w.send(Piece::EndBatch)?;
    }
    w.send(Piece::Done)
}
struct Lane {
    rx: Receiver<Piece>,
    recycle: SyncSender<Slot>,
}
fn merge(
    source: &Source,
    out: &mut impl Write,
    mut lanes: Vec<Lane>,
    nanos: bool,
) -> io::Result<(u64, Vec<crate::Skipped>, u64)> {
    let mut vanished = 0;
    let tracking = source.filters.and_then(|f| f.sending.as_ref());
    let mut skipped = Vec::new();
    let mut w = BufWriter::with_capacity(MIB, out);
    let mut links = HashMap::<(u64, u64), PathBuf>::new();

    let mut bytes = 0u64;
    let mut i = 0;
    while !lanes.is_empty() {
        crate::check_cancelled()?;
        if i >= lanes.len() {
            i = 0;
        }
        let lane = &lanes[i];
        match lane
            .rx
            .recv()
            .map_err(|_| error("reader exited before finishing"))?
        {
            Piece::Data(mut buf) => {
                if buf.files.files > 0 {
                    if let Some(tracker) = tracking {
                        tracker
                            .lock()
                            .unwrap()
                            .advance(buf.files.files, &buf.files.path);
                    }
                    buf.files.files = 0;
                }
                w.write_all(&buf.bytes[..buf.used])?;
                bytes += buf.used as u64;
                buf.used = 0;
                let _ = lane.recycle.send(buf);
            }
            Piece::Link(p, m) => {
                // Serialize the first occurrence and reference it in subsequent headers.
                let mut counted = Counter(&mut w, 0);
                if let Some(first) = links.get(&(m.dev(), m.ino())) {
                    header(&mut counted, &p, &m, b'1', Some(first), nanos)
                        .map_err(|e| at(&p, e))?;
                } else {
                    let Some(file) = source
                        .lookup(&p, open_regular(&source.resolve(&p)))
                        .map_err(|e| at(&p, e))?
                    else {
                        vanished += 1;
                        continue;
                    };
                    regular(&mut counted, file, &p, &m, nanos).map_err(|e| at(&p, e))?;
                    links.insert((m.dev(), m.ino()), p.clone());
                }
                if let Some(tracker) = tracking {
                    tracker.lock().unwrap().advance(1, &p);
                }
                bytes += counted.1;
            }
            Piece::Skipped(item) => skipped.push(item),
            Piece::Vanished => vanished += 1,
            Piece::EndBatch => i += 1,
            Piece::Done => {
                lanes.remove(i);
            }
            Piece::Failed(e) => return Err(e),
        }
    }
    w.flush()?;
    Ok((bytes, skipped, vanished))
}
struct Counter<'a, W>(&'a mut W, u64);
impl<W: Write> Write for Counter<'_, W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        crate::check_cancelled()?;
        let n = self.0.write(b)?;
        self.1 += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl<W: Write> Sink for Counter<'_, W> {
    fn body(&mut self, input: &mut File, len: u64) -> io::Result<()> {
        let mut source = input.take(len);
        let written = io::copy(&mut source, self)?;
        if written != len {
            return Err(error("short read of multiply linked file"));
        }
        Ok(())
    }
}
struct Walk {
    lanes: Vec<SyncSender<Vec<PathBuf>>>,
    batch: Vec<PathBuf>,
    limit: usize,
    sent: usize,
    count: u64,
}
impl Walk {
    fn submit(&mut self) -> io::Result<()> {
        if self.batch.is_empty() {
            return Ok(());
        }
        let b = std::mem::replace(&mut self.batch, Vec::with_capacity(self.limit));
        self.lanes[self.sent % self.lanes.len()]
            .send(b)
            .map_err(|_| cancelled())?;
        self.sent += 1;
        Ok(())
    }
    fn visit(&mut self, source: &Source, p: PathBuf, is_dir: bool) -> io::Result<()> {
        if !source.select(&p)? {
            return Ok(());
        }
        let dir = is_dir.then(|| p.clone());
        self.batch.push(p);
        self.count += 1;
        if self.batch.len() == self.limit {
            self.submit()?;
        }
        if let Some(path) = dir {
            // An explicit selection must never enumerate unselected siblings.
            if path == source.member {
                if let Some(filters) = source
                    .filters
                    .filter(|f| !f.roots.is_empty() || !f.selected.is_empty())
                {
                    for name in filters.roots.keys().chain(&filters.selected) {
                        let child = path.join(name);
                        let meta = fs::symlink_metadata(source.resolve(&child))
                            .map_err(|e| at(&child, e))?;
                        self.visit(source, child, meta.is_dir())?;
                    }
                    return Ok(());
                }
            }
            let mut children = Vec::new();
            let Some(entries) = source
                .lookup(&path, fs::read_dir(source.resolve(&path)))
                .map_err(|e| at(&path, e))?
            else {
                return Ok(());
            };
            for child in entries {
                let c = child.map_err(|e| at(&path, e))?;
                let kind = match c.file_type() {
                    Ok(kind) => kind,
                    Err(e) => {
                        source.lookup::<()>(&path.join(c.file_name()), Err(e))?;
                        continue;
                    }
                };
                children.push((c.file_name(), kind.is_dir()));
            }
            children.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            for (name, subdir) in children {
                self.visit(source, path.join(name), subdir)?;
            }
        }
        Ok(())
    }
}

impl Encoder {
    pub fn send(&self, source: &Source, mut out: impl Write) -> io::Result<Sent> {
        let Self { jobs, batch, nanos } = *self;
        if !(1..=32).contains(&jobs) || !(1..=4096).contains(&batch) {
            return Err(error("invalid reader count or batch size"));
        }
        let is_dir = source.filters.is_some_and(|f| !f.roots.is_empty())
            || fs::symlink_metadata(source.disk)
                .map_err(|e| at(source.disk, e))?
                .is_dir();
        if !is_dir && source.filters.is_some_and(|f| !f.selected.is_empty()) {
            return Err(error("a selection requires a source directory"));
        }
        if is_dir && source.filters.is_some_and(|f| f.expected_file.is_some()) {
            return Err(error("reviewed file became a directory"));
        }
        let root = source.member.to_owned();
        thread::scope(|scope| {
            let mut lanes = Vec::new();
            let mut handles = Vec::new();
            let mut walk = Walk {
                lanes: Vec::new(),
                batch: Vec::with_capacity(batch),
                limit: batch,
                sent: 0,
                count: 0,
            };
            for _ in 0..jobs {
                let (push, queue) = sync_channel(4);
                let (tx, rx) = sync_channel(DEPTH);
                let (recycle, pool) = sync_channel(DEPTH);
                for _ in 0..DEPTH {
                    recycle
                        .send(Slot {
                            files: FileProgress::default(),
                            bytes: vec![0; MIB].into_boxed_slice(),
                            used: 0,
                        })
                        .unwrap();
                }
                lanes.push(Lane { rx, recycle });
                walk.lanes.push(push);
                handles.push(scope.spawn(move || {
                    work(
                        source,
                        Producer {
                            tx,
                            pool,
                            buf: None,
                        },
                        queue,
                        nanos,
                    )
                }));
            }
            let walker = scope.spawn(move || -> io::Result<u64> {
                walk.visit(source, root, is_dir)?;
                walk.submit()?;
                Ok(walk.count)
            });

            // On failure dropping the lanes disconnects every blocked producer.
            // Scoped threads must all finish before the caller receives a result.
            let (bytes, skipped, vanished) = merge(source, &mut out, lanes, nanos)?;
            for h in handles {
                h.join().map_err(|_| error("reader panicked"))??;
            }
            let entries = walker
                .join()
                .map_err(|_| error("directory traversal panicked"))??;
            out.write_all(&[0u8; 1024])?;
            out.flush()?;
            Ok(Sent {
                entries: entries - vanished,
                skipped,
                bytes: bytes + 1024,
            })
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_selection_only_omits_missing_descendants_before_headers() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut filters = Filters {
            stage_receipt: true,
            ..Filters::default()
        };
        filters.select(b"project\0")?;
        let source = Source::for_copy(dir.path(), Path::new("stage"), &filters);
        let child = Path::new("root/project/gone");
        let root = Path::new("root/project");
        let (tx, rx) = sync_channel(4);
        let (recycle, pool) = sync_channel(1);
        let mut producer = Producer {
            tx,
            pool,
            buf: None,
        };
        entry(&source, &mut producer, child, true)?;
        assert_eq!(
            entry(&source, &mut producer, root, true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        assert!(source
            .lookup::<()>(child, Err(io::ErrorKind::PermissionDenied.into()))
            .is_err());
        producer.send(Piece::Done)?;
        let mut output = Vec::new();
        let (bytes, skipped, vanished) =
            merge(&source, &mut output, vec![Lane { rx, recycle }], true)?;
        assert_eq!((bytes, skipped.len(), vanished), (0, 0, 1));
        assert!(output.is_empty());
        filters.stage_receipt = false;
        let strict = Source::for_copy(dir.path(), Path::new("stage"), &filters);
        assert!(strict
            .lookup::<()>(child, Err(io::ErrorKind::NotFound.into()))
            .is_err());
        Ok(())
    }

    #[test]
    fn pax_lengths_include_their_own_digits() {
        for len in 0..=1024 {
            let mut rec = Vec::new();
            pax(&mut rec, "path", &vec![b'x'; len]);
            let s = std::str::from_utf8(&rec).unwrap();
            let (n, rest) = s.split_once(' ').unwrap();
            assert_eq!(n.parse::<usize>().unwrap(), rec.len());
            assert!(rest.starts_with("path=") && rest.ends_with('\n'));
        }
    }
    #[test]
    fn huge_file_header_needs_no_payload_to_test() {
        let mut p = std::env::temp_dir();
        p.push(format!("ptar-header-{}", std::process::id()));
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&p)
            .unwrap();
        fs::remove_file(&p).unwrap();
        // Only sparse lengths on an unlinked test file, no bulk I/O.
        for n in [(1u64 << 33) - 1, 1 << 33, (1 << 36) + 7] {
            file.set_len(n).unwrap();
            let mut data = Vec::new();
            header(
                &mut data,
                Path::new("large"),
                &file.metadata().unwrap(),
                b'0',
                None,
                false,
            )
            .unwrap();
            // Exercise the receiver's parser, including the fixed header under PAX.
            let mut archive = tar::Archive::new(data.as_slice());
            let entry = archive.entries().unwrap().next().unwrap().unwrap();
            assert_eq!(entry.size(), n);
            if n < 1 << 33 {
                assert_eq!(&data[124..135], b"77777777777");
            } else {
                assert_eq!(data[156], b'x');
                assert!(String::from_utf8_lossy(&data[512..1024]).contains(&format!(" size={n}\n")));
                assert_eq!(data[1024 + 156], b'0');
            }
        }
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;

    #[test]
    fn unsupported_member_names_are_rejected_even_on_utf8_only_filesystems() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let source = Source {
            disk: file.path(),
            member: Path::new(OsStr::from_bytes(b"\xff")),
            staging_name: None,
            filters: None,
        };
        let mut bytes = Vec::new();
        let err = Encoder {
            jobs: 1,
            batch: 1,
            nanos: false,
        }
        .send(&source, &mut bytes)
        .unwrap_err();
        assert!(err.to_string().contains("UTF-8"));
        assert!(bytes.is_empty());
    }

    #[test]
    fn staging_guard_aborts_before_descent() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join(".whisk-test")).unwrap();
        let source = Source {
            disk: tmp.path(),
            member: Path::new("root"),
            staging_name: Some(OsStr::new(".whisk-test")),
            filters: None,
        };
        let err = Encoder {
            jobs: 2,
            batch: 1,
            nanos: false,
        }
        .send(&source, io::sink())
        .unwrap_err();
        assert!(err.to_string().contains("staging"));
    }
}
