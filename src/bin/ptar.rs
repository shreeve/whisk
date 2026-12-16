//! Parallel, ordered tar producer for macOS and Linux.
//! Use a stable source tree. See docs/verification.md for metadata limits.
use std::collections::HashMap;
use std::env;

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, BufWriter, IsTerminal, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::thread;
use std::time::Instant;

const MIB: usize = 1024 * 1024;
const DEPTH: usize = 8;
const HELP: &str =
    "Usage: ptar [-j 1..32] [--batch 1..4096] [--nanos] [-C DIR] RELATIVE_PATH > new.tar
Defaults: 4 workers, 32 entries per batch, whole-second mtimes. Use . for contents.
Writes a single tar to stdout. No macOS xattrs, resource forks, ACLs or sparse encoding.";

fn error(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}
fn cancelled() -> io::Error {
    error("transfer cancelled")
}
fn at(p: &Path, e: io::Error) -> io::Error {
    error(format!("{}: {e}", p.display()))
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
fn regular(w: &mut impl Sink, p: &Path, m: &Metadata, nanos: bool) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(NOFOLLOW)
        .open(p)?;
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

// Each producer owns a private FIFO. Only the coordinator can touch stdout.
// The shared-link exception is serialized so different batches can refer to
// the first path of an inode without racing or writing forward references.
trait Sink: Write {
    fn body(&mut self, input: &mut File, len: u64) -> io::Result<()>;
}
struct Slot {
    bytes: Box<[u8]>,
    used: usize,
}
enum Piece {
    Data(Slot),
    Link(PathBuf, Metadata),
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
fn entry(w: &mut Producer, p: &Path, nanos: bool) -> io::Result<()> {
    let m = fs::symlink_metadata(p)?;
    if m.is_dir() {
        header(w, p, &m, b'5', None, nanos)
    } else if m.is_symlink() {
        let target = fs::read_link(p)?;
        header(w, p, &m, b'2', Some(&target), nanos)
    } else if !m.is_file() {
        Err(error("unsupported special file (socket, FIFO or device)"))
    } else if m.nlink() > 1 {
        w.flush()?;
        w.send(Piece::Link(p.to_owned(), m))
    } else {
        regular(w, p, &m, nanos)
    }
}
fn work(mut w: Producer, jobs: Receiver<Vec<PathBuf>>, nanos: bool) -> io::Result<()> {
    for batch in jobs {
        for p in batch {
            if let Err(e) = entry(&mut w, &p, nanos) {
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
fn merge(mut lanes: Vec<Lane>, nanos: bool) -> io::Result<u64> {
    let out = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let mut w = BufWriter::with_capacity(MIB, out);
    let mut links = HashMap::<(u64, u64), PathBuf>::new();

    let mut bytes = 0u64;
    let mut i = 0;
    while !lanes.is_empty() {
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
                    regular(&mut counted, &p, &m, nanos).map_err(|e| at(&p, e))?;
                    links.insert((m.dev(), m.ino()), p);
                }
                bytes += counted.1;
            }
            Piece::EndBatch => i += 1,
            Piece::Done => {
                lanes.remove(i);
            }
            Piece::Failed(e) => return Err(e),
        }
    }
    w.flush()?;
    Ok(bytes)
}
struct Counter<'a, W>(&'a mut W, u64);
impl<W: Write> Write for Counter<'_, W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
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
    fn visit(&mut self, p: PathBuf, is_dir: bool) -> io::Result<()> {
        let dir = is_dir.then(|| p.clone());
        self.batch.push(p);
        self.count += 1;
        if self.batch.len() == self.limit {
            self.submit()?;
        }
        if let Some(path) = dir {
            let mut children = Vec::new();
            for child in fs::read_dir(&path).map_err(|e| at(&path, e))? {
                let c = child.map_err(|e| at(&path, e))?;
                children.push((c.file_name(), c.file_type()?.is_dir()));
            }
            children.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            for (name, subdir) in children {
                self.visit(path.join(name), subdir)?;
            }
        }
        Ok(())
    }
}
fn parse_number(v: Option<std::ffi::OsString>, max: usize) -> io::Result<usize> {
    v.and_then(|s| s.to_str()?.parse().ok())
        .filter(|&n| n > 0 && n <= max)
        .ok_or_else(|| error(HELP))
}
fn run() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let (mut jobs, mut batch, mut nanos, mut base) = (4, 32, false, PathBuf::from("."));
    let mut root = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                eprintln!("{HELP}");
                return Ok(());
            }
            Some("-j") => jobs = parse_number(args.next(), 32)?,
            Some("--batch") => batch = parse_number(args.next(), 4096)?,
            Some("--nanos") => nanos = true,
            Some("-C") => base = PathBuf::from(args.next().ok_or_else(|| error(HELP))?),
            _ if root.is_none() && !arg.as_bytes().starts_with(b"-") => {
                root = Some(PathBuf::from(arg))
            }
            _ => return Err(error(HELP)),
        }
    }
    let raw = root.ok_or_else(|| error(HELP))?;
    if raw.as_os_str().is_empty() || io::stdout().is_terminal() {
        return Err(error(HELP));
    }
    env::set_current_dir(&base).map_err(|e| at(&base, e))?;
    let mut root = PathBuf::new();
    for c in raw.components() {
        match c {
            Component::CurDir => {}
            Component::Normal(s) => {
                if !root.as_os_str().is_empty() && !fs::symlink_metadata(&root)?.is_dir() {
                    return Err(error("intermediate path must be a real directory"));
                }
                root.push(s);
            }
            _ => return Err(error("use a relative path without .. after -C")),
        }
    }
    if root.as_os_str().is_empty() {
        root = PathBuf::from(".");
    }
    let is_dir = fs::symlink_metadata(&root)
        .map_err(|e| at(&root, e))?
        .is_dir();
    let start = Instant::now();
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
                    bytes: vec![0; MIB].into_boxed_slice(),
                    used: 0,
                })
                .unwrap();
        }
        lanes.push(Lane { rx, recycle });
        walk.lanes.push(push);
        handles.push(thread::spawn(move || {
            work(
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
    let walker = thread::spawn(move || -> io::Result<u64> {
        walk.visit(root, is_dir)?;
        walk.submit()?;
        Ok(walk.count)
    });
    // Never emit a valid end marker after a failed traversal or failed reader.
    let bytes = merge(lanes, nanos)?;
    for h in handles {
        h.join().map_err(|_| error("reader panicked"))??;
    }
    let entries = walker
        .join()
        .map_err(|_| error("directory traversal panicked"))??;
    let mut out = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    out.write_all(&[0u8; 1024])?;
    let elapsed = start.elapsed().as_secs_f64();
    eprintln!("ptar: {jobs} workers, {entries} entries, {} bytes, {elapsed:.3} s, {:.1} MB/s, {:.0} entries/s",
              bytes+1024,(bytes+1024) as f64/1e6/elapsed,entries as f64/elapsed);
    Ok(())
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ptar: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let mut p = env::temp_dir();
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
