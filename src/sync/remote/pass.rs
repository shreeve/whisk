//! One pass over an approved review, from a source on another computer.
//!
//! The receiver asks for items in the order of its review and does not wait
//! for one before it asks for the next. The source reads several at a time,
//! as they are now, and answers in order. The receiver writes them on several
//! threads. The rules are those of a local pass: every name has its complete
//! old or new contents, anything that vanished or cannot be read is listed,
//! and only reviewed items are deleted. After an interruption, sync again.
use super::source::ScopeIndex;
use super::*;
use crate::job::{Phase, Progress};
use crate::ring::Pool;
use crate::ssh::engine::{Input, Output};
use crate::sync::direct::{self, folder, parent, Parents};
use crate::Skipped;
use payload::{short_span, transfer, ShortSpan, BLOCK};
use rustix::fs::{self, AtFlags, Mode as Bits, OFlags};
use std::collections::{HashMap, HashSet};
use std::io::{BufReader, BufWriter, Read};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{mpsc, Condvar};
use std::time::{Duration, Instant};

/// Items and expected data in one group. A group is read and written by one
/// thread at each end.
const ITEMS: usize = 64;
const BYTES: u64 = 4 << 20;
/// Groups under way at each end.
const GROUPS: usize = 32;
/// Send a larger or sparse file as it is read, never whole from memory.
const WHOLE: u64 = 1 << 20;
/// Check that a folder accepts files before asking for one this large.
const LARGE: u64 = 16 << 20;
const REPORT: Duration = Duration::from_millis(50);

// Requests.
const GET: u8 = b'g';
const DETAILS: u8 = b'd';
const FOLDER: u8 = b'f';
const EXISTS: u8 = b'e';
const END: u8 = b'.';
const ROOT: u8 = b'r';
const COUNT: u8 = b'p';
const STOP: u8 = b's';
const LAST: u8 = b'z';
// Replies. ROOT and LAST are echoed, and `FAIL` ends the pass.
const ITEM: u8 = b'i';
const LEFT: u8 = b'-';
const YES: u8 = b'y';
const NO: u8 = b'n';
// What follows an item's attributes.
const NOTHING: u8 = 0;
const DATA: u8 = 1;
const SPANS: u8 = 2;
// Within the spans of one file.
const SPAN: u8 = 1;
const DONE: u8 = 0;
const BROKEN: u8 = 2;

fn threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8))
}

fn byte(r: &mut impl Read) -> io::Result<u8> {
    Ok(wire::read::<1>(r)?[0])
}

fn closed(error: &io::Error) -> bool {
    use io::ErrorKind::*;
    matches!(
        error.kind(),
        BrokenPipe | ConnectionReset | ConnectionAborted | UnexpectedEof
    )
}

fn join<T>(worker: std::thread::ScopedJoinHandle<'_, io::Result<T>>) -> io::Result<T> {
    worker
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("sync worker panicked")))
}

const LEAVE: [io::ErrorKind; 3] = [
    io::ErrorKind::NotFound,
    io::ErrorKind::PermissionDenied,
    io::ErrorKind::AlreadyExists,
];

// The source.

enum Ask {
    Get,
    /// The contents matched at this size and date.
    Details(u64, (i64, i64)),
    Folder,
    Exists,
}

enum Order {
    Items(Vec<(Ask, PathBuf)>),
    Root,
    Last,
}

/// Bytes that are ready to send, then possibly the spans of one file.
#[derive(Default)]
struct Part {
    data: Vec<u8>,
    items: usize,
    bytes: u64,
    file: Option<(File, u64)>,
}

type Answer = io::Result<Vec<Part>>;

struct Sender<'a> {
    root: &'a Root,
    scope: ScopeIndex<'a>,
    cancel: &'a Cancellation,
    planned: (usize, u64),
    sent: AtomicU64,
    served: AtomicUsize,
    /// What the receiver says that it has finished.
    finished: AtomicUsize,
    stop: AtomicBool,
}

/// Answer requests until the receiver needs nothing more.
pub(super) fn send(
    root: &Root,
    io: &mut Connection,
    req: &Request,
    cancel: &Cancellation,
    planned: (usize, u64),
) -> io::Result<()> {
    let sender = Sender {
        root,
        scope: ScopeIndex::new(req),
        cancel,
        planned,
        sent: AtomicU64::new(0),
        served: AtomicUsize::new(0),
        finished: AtomicUsize::new(0),
        stop: AtomicBool::new(false),
    };
    sender.report();
    let socket = io.data_socket();
    let (requests, mut replies) = io.serving()?;
    let result = std::thread::scope(|scope| {
        let sender = &sender;
        let (orders, waiting) = mpsc::sync_channel::<mpsc::Receiver<Answer>>(GROUPS);
        let (work, jobs) = mpsc::sync_channel::<(Order, mpsc::SyncSender<Answer>)>(GROUPS);
        let jobs = Mutex::new(jobs);
        let reader = scope.spawn(move || sender.requests(requests, &orders, &work));
        let jobs = std::sync::Arc::new(jobs);
        for _ in 0..threads() {
            let jobs = jobs.clone();
            scope.spawn(move || loop {
                let next = jobs.lock().unwrap_or_else(|e| e.into_inner()).recv();
                let Ok((order, reply)) = next else { break };
                let _ = reply.send(sender.answer(order));
            });
        }
        drop(jobs);
        let written = sender.replies(&waiting, &mut replies);
        if let Err(e) = &written {
            sender.stop.store(true, Relaxed);
            // A receiver that still waits must learn that nothing follows.
            let _ = wire::fail(&mut replies, e);
            if let Some(socket) = socket {
                let _ = socket.shutdown(std::net::Shutdown::Both);
            }
        }
        drop(waiting);
        let read = join(reader);
        match (written, read) {
            (Err(e), Err(why)) if closed(&e) && !closed(&why) => Err(why),
            (Err(e), _) | (Ok(()), Err(e)) => Err(e),
            (Ok(()), Ok(())) => Ok(()),
        }
    });
    cancel.check()?;
    result
}

impl Sender<'_> {
    fn report(&self) {
        let done = self.served.load(Relaxed).max(self.finished.load(Relaxed));
        self.cancel.report(Progress {
            phase: Phase::Syncing,
            entries: self.planned.0,
            bytes: self.planned.1,
            processed: self.sent.load(Relaxed).min(self.planned.1),
            published: done.min(self.planned.0),
        });
    }

    fn requests(
        &self,
        input: Input<'_>,
        orders: &mpsc::SyncSender<mpsc::Receiver<Answer>>,
        work: &mpsc::SyncSender<(Order, mpsc::SyncSender<Answer>)>,
    ) -> io::Result<()> {
        let mut input = BufReader::with_capacity(64 * 1024, input);
        let mut items = Vec::new();
        loop {
            let tag = byte(&mut input)?;
            let ask = match tag {
                GET => Ask::Get,
                DETAILS => {
                    let size = number(&mut input)?;
                    let seconds = i64::from_be_bytes(wire::read(&mut input)?);
                    Ask::Details(size, (seconds, i64::from_be_bytes(wire::read(&mut input)?)))
                }
                FOLDER => Ask::Folder,
                EXISTS => Ask::Exists,
                COUNT => {
                    self.finished.store(number(&mut input)? as usize, Relaxed);
                    self.report();
                    continue;
                }
                STOP => {
                    self.stop.store(true, Relaxed);
                    continue;
                }
                END | ROOT | LAST => {
                    let order = match tag {
                        END => Order::Items(std::mem::take(&mut items)),
                        ROOT => Order::Root,
                        _ => Order::Last,
                    };
                    let (reply, answer) = mpsc::sync_channel(1);
                    // The other end hangs up only after an error of its own.
                    if orders.send(answer).is_err() || work.send((order, reply)).is_err() {
                        return Ok(());
                    }
                    if tag == LAST {
                        return Ok(());
                    }
                    continue;
                }
                b'F' if &wire::read::<3>(&mut input)? == b"AIL" => {
                    return Err(wire::failure(&mut input)?)
                }
                _ => return Err(invalid()),
            };
            if items.len() == ITEMS {
                return Err(invalid());
            }
            items.push((ask, path(&mut input)?));
        }
    }

    fn answer(&self, order: Order) -> Answer {
        #[cfg(target_os = "macos")]
        let _policy = scan::inhibit_hydration()?;
        let single = |tag| {
            let data = vec![tag];
            Ok(vec![Part {
                data,
                ..Part::default()
            }])
        };
        let asks = match order {
            Order::Items(asks) => asks,
            Order::Root => {
                self.root.still_there()?;
                return single(ROOT);
            }
            Order::Last => return single(LAST),
        };
        let mut parents = Parents::new(&self.root.fd);
        let mut parts = Vec::new();
        let mut part = Part::default();
        for (ask, path) in asks {
            self.cancel.check()?;
            self.scope.check(&path)?;
            let (start, bytes) = (part.data.len(), part.bytes);
            let result = if self.stop.load(Relaxed) {
                Err(io::Error::other("stopped"))
            } else {
                self.item(&ask, &path, &mut parents, &mut part)
            };
            if let Err(e) = result {
                if direct::fatal(&e) {
                    return Err(e);
                }
                part.data.truncate(start);
                part.bytes = bytes;
                let kind = LEAVE.iter().position(|&k| k == e.kind());
                part.data
                    .extend_from_slice(&[LEFT, kind.unwrap_or(LEAVE.len()) as u8]);
            }
            part.items += 1;
            if part.file.is_some() {
                parts.push(std::mem::take(&mut part));
            }
        }
        parts.push(part);
        Ok(parts)
    }

    fn item(
        &self,
        ask: &Ask,
        path: &Path,
        parents: &mut Parents<'_>,
        part: &mut Part,
    ) -> io::Result<()> {
        let name = path.file_name().ok_or_else(invalid)?;
        let out = &mut part.data;
        let dir = match ask {
            Ask::Exists => {
                let found = parents
                    .open(path)
                    .and_then(|dir| scan::lookup(dir, name))
                    .is_ok();
                out.push(if found { YES } else { NO });
                return Ok(());
            }
            Ask::Folder => {
                let file = folder(&self.root.fd, path)?;
                let stamp = scan::metadata(fs::fstat(&file)?)?;
                head(out, ITEM, &stamp, Some(&file))?;
                out.push(NOTHING);
                return Ok(());
            }
            Ask::Get | Ask::Details(..) => parents.open(path)?,
        };
        let file = match scan::open_file(dir, name) {
            // Only links refuse to open this way.
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                let stamp = scan::lookup(dir, name)?;
                if stamp.kind != Kind::Link {
                    return Err(io::Error::other("changed while reading"));
                }
                let file = payload::metadata_file(dir, name, &stamp)?;
                head(out, ITEM, &stamp, file.as_ref())?;
                out.push(NOTHING);
                return Ok(());
            }
            file => file?,
        };
        let stamp = scan::metadata(fs::fstat(&file)?)?;
        if stamp.links == 0 {
            return Err(io::ErrorKind::NotFound.into());
        }
        if stamp.kind != Kind::File || stamp.privileged_mode() {
            return Err(io::Error::other("unsupported item"));
        }
        if matches!(ask, Ask::Details(size, mtime) if (*size, *mtime) == (stamp.size, stamp.mtime))
        {
            head(out, DETAILS, &stamp, Some(&file))?;
            out.push(NOTHING);
            return Ok(());
        }
        head(out, ITEM, &stamp, Some(&file))?;
        if stamp.size > WHOLE || direct::sparse(&file, stamp.size)? {
            out.push(SPANS);
            part.file = Some((file, stamp.size));
            return Ok(());
        }
        // A file may still be growing. Take what it holds now with the date
        // read above, so the next sync sees whatever came later.
        out.push(DATA);
        let start = out.len() + 4;
        out.resize(start + stamp.size as usize, 0);
        let mut end = start;
        while end < out.len() {
            match file.read_at(&mut out[end..], (end - start) as u64) {
                Ok(0) => break,
                Ok(n) => end += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        out.truncate(end);
        out[start - 4..start].copy_from_slice(&((end - start) as u32).to_be_bytes());
        part.bytes += (end - start) as u64;
        Ok(())
    }

    fn replies(
        &self,
        waiting: &mpsc::Receiver<mpsc::Receiver<Answer>>,
        out: &mut Output<'_>,
    ) -> io::Result<()> {
        let mut pool = Pool::default();
        let mut buffer = Vec::new();
        let mut reported = Instant::now();
        // The reader's own error explains an early end.
        while let Ok(answer) = waiting.recv() {
            let answer = answer
                .recv()
                .unwrap_or_else(|_| Err(io::Error::other("sync worker panicked")));
            for part in answer? {
                self.cancel.check()?;
                out.write_all(&part.data)?;
                self.sent.fetch_add(part.bytes, Relaxed);
                if let Some((file, size)) = part.file {
                    buffer.resize(BLOCK, 0);
                    self.spans(out, &file, size, &mut pool, &mut buffer)?;
                }
                self.served.fetch_add(part.items, Relaxed);
                if reported.elapsed() >= REPORT {
                    self.report();
                    reported = Instant::now();
                }
            }
            out.flush()?;
        }
        self.report();
        Ok(())
    }

    /// Send the data as it is read. Empty ranges are only announced.
    fn spans(
        &self,
        out: &mut Output<'_>,
        file: &File,
        size: u64,
        pool: &mut Pool,
        buffer: &mut [u8],
    ) -> io::Result<()> {
        let holes = direct::sparse(file, size).unwrap_or(false);
        let failed = Mutex::new(None);
        let mut at = 0;
        while at < size {
            let range = if holes {
                match fs::seek(file, fs::SeekFrom::Data(at)) {
                    Err(rustix::io::Errno::NXIO) => size..size,
                    Err(_) => at..size,
                    Ok(start) => {
                        let start = start.clamp(at, size);
                        match fs::seek(file, fs::SeekFrom::Hole(start)) {
                            Ok(end) if end > start => start..end.min(size),
                            _ => start..size,
                        }
                    }
                }
            } else {
                at..size
            };
            self.sent.fetch_add(range.start - at, Relaxed);
            at = range.start;
            if range.is_empty() {
                break;
            }
            let mut header = [SPAN; 17];
            header[1..9].copy_from_slice(&range.start.to_be_bytes());
            header[9..].copy_from_slice(&range.end.to_be_bytes());
            let start = range.start;
            let result = transfer(
                range,
                8,
                pool,
                buffer,
                self.cancel,
                |pos, data| {
                    if self.stop.load(Relaxed) {
                        return Err(io::Error::other(ShortSpan));
                    }
                    file.read_exact_at(data, pos).map_err(|e| {
                        if e.kind() != io::ErrorKind::UnexpectedEof {
                            *failed.lock().unwrap() = Some(e);
                        }
                        io::Error::other(ShortSpan)
                    })
                },
                |pos, data| {
                    out.write_all(if pos == start { &header } else { &[SPAN] })?;
                    out.write_all(data)?;
                    at = pos + data.len() as u64;
                    let sent = data.len() as u64;
                    self.sent.fetch_add(sent, Relaxed);
                    self.report();
                    Ok(())
                },
            );
            match result {
                Err(e) if short_span(&e) => {
                    if at != start {
                        out.write_all(&[DONE])?;
                    }
                    break;
                }
                result => result?,
            }
        }
        if failed.into_inner().unwrap().is_some() {
            return out.write_all(&[BROKEN]);
        }
        let mut end = [DONE; 9];
        end[1..].copy_from_slice(&at.to_be_bytes());
        out.write_all(&end)
    }
}

fn head(out: &mut Vec<u8>, tag: u8, stamp: &Stamp, file: Option<&File>) -> io::Result<()> {
    out.push(tag);
    put_stamp(out, stamp)?;
    out.push(file.is_some().into());
    file.map_or(Ok(()), |file| attrs::send(out, file))
}

// The receiver.

#[derive(Clone, Copy, PartialEq)]
enum What {
    Get,
    Details,
    Folder,
    Extra,
}

struct Item {
    what: What,
    record: Record,
}

impl Item {
    fn path(&self) -> &Path {
        &self.record.row.path
    }
}

enum Want {
    Items(Vec<Item>),
    Root,
    Last,
}

struct Reply {
    stamp: Stamp,
    attrs: Option<attrs::Incoming>,
    details: bool,
    data: Vec<u8>,
}

struct Receiver<'a> {
    job: direct::Job<'a>,
    device: u64,
    pending: Mutex<usize>,
    idle: Condvar,
    /// The first error that ends the whole pass.
    error: Mutex<Option<io::Error>>,
    /// No more replies can arrive.
    lost: AtomicBool,
    /// Matched files that changed since, and now need their contents.
    again: Mutex<Vec<Record>>,
    /// Files with several names at the source, under the first that landed.
    landed: Mutex<HashMap<(u64, u64), PathBuf>>,
    /// Folders that could close their contents to the rest of the pass.
    late: Mutex<Vec<(Item, Reply)>>,
}

pub(super) fn receive(
    review: &Review,
    count: usize,
    io: &mut Connection,
) -> io::Result<CopyOutcome> {
    #[cfg(target_os = "macos")]
    let _policy = scan::inhibit_hydration()?;
    let cancel = &review.cancel;
    review.destination.check_identity()?;
    let planned = (count, review.summary.bytes_to_copy);
    let receiver = Receiver {
        job: direct::Job::new(
            None,
            &review.destination.fd,
            cancel,
            planned,
            review.unread.clone(),
        ),
        device: review.source.initial().dev,
        pending: Mutex::new(0),
        idle: Condvar::new(),
        error: Mutex::default(),
        lost: AtomicBool::new(false),
        again: Mutex::default(),
        landed: Mutex::default(),
        late: Mutex::default(),
    };
    cancel.report(Progress::default());
    receiver.job.report();
    let tell = !io.is_client();
    let (requests, replies) = io.asking()?;
    let result = std::thread::scope(|scope| {
        let receiver = &receiver;
        let (wants, wanted) = mpsc::sync_channel(GROUPS * 2);
        let (work, jobs) = mpsc::sync_channel::<Vec<(Item, Reply)>>(GROUPS);
        let jobs = std::sync::Arc::new(Mutex::new(jobs));
        for _ in 0..threads() {
            let jobs = jobs.clone();
            scope.spawn(move || {
                #[cfg(target_os = "macos")]
                let _policy = scan::inhibit_hydration();
                loop {
                    let next = jobs.lock().unwrap_or_else(|e| e.into_inner()).recv();
                    let Ok(items) = next else { break };
                    receiver.install(items);
                }
            });
        }
        drop(jobs);
        let reader = scope.spawn(move || {
            #[cfg(target_os = "macos")]
            let _policy = scan::inhibit_hydration()?;
            let result = receiver.replies(replies, &wanted, &work);
            if result.is_err() {
                receiver.lost.store(true, Relaxed);
                receiver.idle.notify_all();
            }
            result
        });
        let mut asker = Asker {
            receiver,
            out: BufWriter::with_capacity(16 * 1024, requests),
            wants,
            group: Vec::new(),
            bytes: 0,
            tell,
            told: Instant::now(),
        };
        let asked = asker.run(review);
        let stopped = asker.finish(asked.is_err());
        drop(asker);
        let read = join(reader);
        // The other computer's own explanation comes first, then the first
        // failure here. A closed connection only follows from either.
        let first = receiver.error.lock().unwrap().take();
        match (read, first, asked.and(stopped)) {
            (Err(e), _, _) if !closed(&e) => Err(e),
            (_, Some(e), _) => Err(e),
            (_, _, Err(e)) if !closed(&e) => Err(e),
            (Err(_), _, _) | (_, _, Err(_)) => Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "the connection to the other computer closed",
            )),
            _ => Ok(()),
        }
    });
    cancel.check()?;
    result?;
    receiver.job.report();
    Ok(receiver.job.outcome())
}

/// Sends requests from the review and tells the reader what to expect.
struct Asker<'a, 'b> {
    receiver: &'a Receiver<'b>,
    out: BufWriter<Output<'a>>,
    wants: mpsc::SyncSender<Want>,
    group: Vec<Item>,
    bytes: u64,
    /// The source is where progress is shown.
    tell: bool,
    told: Instant,
}

impl Asker<'_, '_> {
    fn check(&self) -> io::Result<()> {
        self.receiver.job.cancel.check()?;
        if self.receiver.lost.load(Relaxed) || self.receiver.job.stop.load(Relaxed) {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        Ok(())
    }

    fn want(&mut self, want: Want) -> io::Result<()> {
        let lost = || io::Error::from(io::ErrorKind::ConnectionAborted);
        match self.wants.try_send(want) {
            Err(mpsc::TrySendError::Full(want)) => {
                // What the reader waits for must be on its way.
                self.out.flush()?;
                self.wants.send(want).map_err(|_| lost())
            }
            Err(mpsc::TrySendError::Disconnected(_)) => Err(lost()),
            Ok(()) => Ok(()),
        }
    }

    fn progress(&mut self) -> io::Result<()> {
        if self.told.elapsed() >= REPORT {
            self.told = Instant::now();
            self.receiver.job.report();
            if self.tell {
                self.out.write_all(&[COUNT])?;
                let done = self.receiver.job.done.load(Relaxed) as u64;
                self.out.write_all(&done.to_be_bytes())?;
            }
        }
        Ok(())
    }

    fn ask(&mut self, what: What, record: Record) -> io::Result<()> {
        let size = record.row.bytes_to_copy;
        if self.group.len() == ITEMS || (!self.group.is_empty() && self.bytes + size > BYTES) {
            self.close()?;
        }
        let tag = match what {
            What::Get => GET,
            What::Details => DETAILS,
            What::Folder => FOLDER,
            What::Extra => EXISTS,
        };
        self.out.write_all(&[tag])?;
        if what == What::Details {
            let s = record.source.as_ref().ok_or_else(invalid)?;
            self.out.write_all(&s.size.to_be_bytes())?;
            self.out.write_all(&s.mtime.0.to_be_bytes())?;
            self.out.write_all(&s.mtime.1.to_be_bytes())?;
        }
        put_path(&mut self.out, &record.row.path)?;
        self.group.push(Item { what, record });
        self.bytes += size;
        Ok(())
    }

    fn close(&mut self) -> io::Result<()> {
        if self.group.is_empty() {
            return Ok(());
        }
        self.out.write_all(&[END])?;
        self.bytes = 0;
        *self.receiver.pending.lock().unwrap() += self.group.len();
        let group = std::mem::take(&mut self.group);
        self.want(Want::Items(group))?;
        self.progress()?;
        self.check()
    }

    /// Wait until everything asked for has settled.
    fn settle(&mut self) -> io::Result<()> {
        self.close()?;
        loop {
            self.progress()?;
            self.out.flush()?;
            self.check()?;
            let pending = self.receiver.pending.lock().unwrap();
            if *pending == 0 {
                return Ok(());
            }
            let _ = self.receiver.idle.wait_timeout(pending, REPORT).unwrap();
        }
    }

    /// End the exchange, unless the connection already failed.
    fn finish(&mut self, failed: bool) -> io::Result<()> {
        if self.receiver.lost.load(Relaxed) || self.receiver.job.cancel.check().is_err() {
            return Ok(());
        }
        if failed {
            self.receiver.job.stop.store(true, Relaxed);
            self.out.write_all(&[STOP])?;
            if !self.group.is_empty() {
                self.out.write_all(&[END])?;
                let group = std::mem::take(&mut self.group);
                self.want(Want::Items(group))?;
            }
        }
        self.out.write_all(&[LAST])?;
        self.want(Want::Last)?;
        self.out.flush()
    }

    /// Both folders must still be where they were.
    fn roots(&mut self, review: &Review) -> io::Result<()> {
        review.destination.still_there()?;
        self.out.write_all(&[ROOT])?;
        self.want(Want::Root)
    }

    fn run(&mut self, review: &Review) -> io::Result<()> {
        let receiver = self.receiver;
        let job = &receiver.job;
        self.roots(review)?;
        let mut linked = Vec::new();
        let mut failed = HashSet::new();
        let mut parents = Parents::new(job.destination);
        for item in records(&review.records) {
            let item = item?;
            let path = &item.row.path;
            if let Some(kind) = direct::left_out(&item) {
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
            let stamp = item.source.as_ref().ok_or_else(invalid)?;
            if stamp.kind == Kind::Dir {
                if item.row.action == Action::Add {
                    let name = path.file_name().ok_or_else(invalid)?;
                    let made = parents
                        .open(path)
                        .and_then(|dir| job.make_folder(path, dir, name));
                    if let Err(e) = made {
                        if direct::fatal(&e) {
                            return Err(e);
                        }
                        job.skip(path, &e);
                        failed.insert(path.clone());
                    }
                }
                continue;
            }
            if stamp.size >= LARGE && item.row.action != Action::Metadata {
                let access = fs::Access::WRITE_OK | fs::Access::EXEC_OK;
                let open = parents
                    .open(path)
                    .and_then(|dir| Ok(fs::accessat(dir, ".", access, AtFlags::empty())?));
                if let Err(e) = open {
                    job.settle(path, Err(e))?;
                    continue;
                }
            }
            if item.row.action == Action::Metadata && stamp.kind == Kind::File {
                self.ask(What::Details, item)?;
            } else if stamp.kind == Kind::File && stamp.links > 1 {
                linked.push(item);
            } else {
                self.ask(What::Get, item)?;
            }
        }
        self.settle()?;
        let again = std::mem::take(&mut *receiver.again.lock().unwrap());
        for item in again {
            self.ask(What::Get, item)?;
        }
        self.linked(linked)?;
        // Deletions follow every copy, children before their folders. Require
        // the source to still be there, or a lost drive would look empty.
        if review.summary.deletions > 0 {
            self.roots(review)?;
            for item in direct::reverse(&review.records) {
                let item = item?;
                if item.row.action == Action::Delete {
                    self.ask(What::Extra, item)?;
                }
            }
            self.settle()?;
        }
        // Folder dates come last, because every change inside one updates it.
        for item in direct::reverse(&review.records) {
            let item = item?;
            if matches!(item.row.action, Action::Add | Action::Metadata)
                && item.source.as_ref().is_some_and(|s| s.kind == Kind::Dir)
                && !item.row.path.ancestors().any(|p| failed.contains(p))
            {
                self.ask(What::Folder, item)?;
            }
        }
        self.settle()?;
        let mut late = std::mem::take(&mut *receiver.late.lock().unwrap());
        late.sort_by(|a, b| b.0.path().cmp(a.0.path()));
        for (item, reply) in late {
            let result = receiver.finish_folder(&item, reply);
            receiver.settle(&item, result);
        }
        self.roots(review)?;
        self.check()
    }

    /// Names that share one file at the source also share one in the copy.
    /// Fetch each file under its first name, or the next if that one fails.
    fn linked(&mut self, mut items: Vec<Record>) -> io::Result<()> {
        let receiver = self.receiver;
        while !items.is_empty() {
            let mut asked = HashSet::new();
            let mut rest = Vec::new();
            for item in items {
                let stamp = item.source.as_ref().ok_or_else(invalid)?;
                let id = (stamp.dev, stamp.ino);
                let first = receiver.landed.lock().unwrap().get(&id).cloned();
                if let Some(first) = first {
                    self.check()?;
                    let path = &item.row.path;
                    let replace = item.row.action == Action::Replace;
                    let result = folder(receiver.job.destination, parent(path)).and_then(|dir| {
                        let name = path.file_name().ok_or_else(invalid)?;
                        receiver.job.link(&first, &dir, name, replace)
                    });
                    receiver.job.settle(path, result)?;
                } else if asked.insert(id) {
                    self.ask(What::Get, item)?;
                } else {
                    rest.push(item);
                }
            }
            self.settle()?;
            items = rest;
        }
        self.settle()
    }
}

impl Receiver<'_> {
    fn fail(&self, error: io::Error) {
        self.job.stop.store(true, Relaxed);
        self.error.lock().unwrap().get_or_insert(error);
        self.idle.notify_all();
    }

    fn finished(&self) {
        let mut pending = self.pending.lock().unwrap();
        *pending = pending.saturating_sub(1);
        if *pending == 0 {
            self.idle.notify_all();
        }
    }

    fn settle(&self, item: &Item, result: io::Result<u64>) {
        if !self.job.stop.load(Relaxed) {
            if let Err(e) = self.job.settle(item.path(), result) {
                self.fail(e);
            }
        }
        self.finished();
    }

    fn replies(
        &self,
        input: Input<'_>,
        wants: &mpsc::Receiver<Want>,
        work: &mpsc::SyncSender<Vec<(Item, Reply)>>,
    ) -> io::Result<()> {
        let mut input = BufReader::with_capacity(256 * 1024, input);
        let mut parents = Parents::new(self.job.destination);
        let mut pool = Pool::default();
        let hand = |ready: &mut Vec<_>| {
            if !ready.is_empty() {
                let _ = work.send(std::mem::take(ready));
            }
        };
        while let Ok(want) = wants.recv() {
            let items = match want {
                Want::Items(items) => items,
                Want::Root => {
                    self.reply(&mut input, &[ROOT])?;
                    continue;
                }
                Want::Last => return self.reply(&mut input, &[LAST]).map(drop),
            };
            let mut ready = Vec::with_capacity(items.len());
            for item in items {
                if item.what == What::Extra {
                    let found = self.reply(&mut input, &[YES, NO])? == YES;
                    let result = parents
                        .open(item.path())
                        .and_then(|dir| self.job.delete_unless(&item.record, dir, |_| found));
                    self.settle(&item, result);
                    continue;
                }
                let tag = self.reply(&mut input, &[ITEM, DETAILS, LEFT])?;
                if tag == LEFT {
                    let kind = LEAVE.get(byte(&mut input)? as usize).copied();
                    if item.what == What::Folder && item.record.row.action == Action::Add {
                        // It vanished before anything inside could arrive.
                        if let Some(name) = item.path().file_name() {
                            let _ = parents
                                .open(item.path())
                                .map(|dir| fs::unlinkat(dir, name, AtFlags::REMOVEDIR));
                        }
                    }
                    self.settle(&item, Err(kind.unwrap_or(io::ErrorKind::Other).into()));
                    continue;
                }
                let stamp = get_stamp(&mut input, self.device)?;
                let folder = item.what == What::Folder;
                if (stamp.kind == Kind::Dir) != folder
                    || !matches!(stamp.kind, Kind::Dir | Kind::File | Kind::Link)
                    || (!folder && stamp.privileged_mode())
                    || (tag == DETAILS && item.what != What::Details)
                {
                    return Err(invalid());
                }
                let attrs = match (flag(&mut input)?, stamp.kind) {
                    (false, _) => None,
                    (true, Kind::File) => Some(attrs::Incoming::regular(&mut input)?),
                    (true, kind) => Some(attrs::Incoming::non_regular(&mut input, kind)?),
                };
                let mut reply = Reply {
                    stamp,
                    attrs,
                    details: tag == DETAILS,
                    data: Vec::new(),
                };
                match byte(&mut input)? {
                    NOTHING if reply.details || reply.stamp.kind != Kind::File => {}
                    DATA if reply.stamp.kind == Kind::File && !reply.details => {
                        let size = u32::from_be_bytes(wire::read(&mut input)?);
                        if u64::from(size) > WHOLE.min(reply.stamp.size) {
                            return Err(invalid());
                        }
                        reply.data = vec![0; size as usize];
                        input.read_exact(&mut reply.data)?;
                    }
                    SPANS if reply.stamp.kind == Kind::File && !reply.details => {
                        hand(&mut ready);
                        let result = self.spans(&item, reply, &mut input, &mut pool)?;
                        self.settle(&item, result);
                        continue;
                    }
                    _ => return Err(invalid()),
                }
                ready.push((item, reply));
            }
            hand(&mut ready);
        }
        Ok(())
    }

    fn reply(&self, input: &mut impl Read, tags: &[u8]) -> io::Result<u8> {
        match byte(input)? {
            tag if tags.contains(&tag) => Ok(tag),
            b'F' if &wire::read::<3>(input)? == b"AIL" => Err(wire::failure(input)?),
            _ => Err(invalid()),
        }
    }

    /// Write a file while it arrives. The outer error means that the stream
    /// itself failed. Otherwise read all of it, even if it cannot be kept.
    fn spans(
        &self,
        item: &Item,
        reply: Reply,
        input: &mut (impl Read + Send),
        pool: &mut Pool,
    ) -> io::Result<io::Result<u64>> {
        let size = reply.stamp.size;
        let mut buffer = vec![0; BLOCK];
        let mut holes = stage::Holes::default();
        let mut slot = self.create(item.path());
        let mut end = 0;
        let mut receive = || -> io::Result<u64> {
            loop {
                match byte(input)? {
                    SPAN => {}
                    DONE => return number(input),
                    BROKEN => {
                        slot = Err(io::Error::other("could not read"));
                        return Ok(end);
                    }
                    _ => return Err(invalid()),
                }
                let range = number(input)?..number(input)?;
                if range.start < end || range.end <= range.start || range.end > size {
                    return Err(invalid());
                }
                holes.record(end, range.start)?;
                self.job.moved.fetch_add(range.start - end, Relaxed);
                let start = range.start;
                let result = transfer(
                    range,
                    64,
                    pool,
                    &mut buffer,
                    self.job.cancel,
                    |pos, data| {
                        if pos != start {
                            match byte(input)? {
                                SPAN => {}
                                DONE => return Err(io::Error::other(ShortSpan)),
                                _ => return Err(invalid()),
                            }
                        }
                        input.read_exact(data)
                    },
                    |pos, data| {
                        let written = match &slot {
                            Ok(slot) if !self.job.stop.load(Relaxed) => {
                                slot.file.write_all_at(data, pos)
                            }
                            _ => Ok(()),
                        };
                        if let Err(e) = written {
                            if direct::fatal(&e) {
                                self.fail(e);
                                slot = Err(io::Error::other("stopped"));
                            } else {
                                slot = Err(e);
                            }
                        }
                        end = pos + data.len() as u64;
                        self.job.moved.fetch_add(data.len() as u64, Relaxed);
                        self.job.report();
                        Ok(())
                    },
                );
                match result {
                    Err(e) if short_span(&e) => {}
                    result => result?,
                }
            }
        };
        let total = receive()?;
        if total < end || total > size {
            return Err(invalid());
        }
        holes.record(end, total)?;
        Ok(slot.and_then(|slot| {
            if self.job.stop.load(Relaxed) {
                return Err(io::Error::other("stopped"));
            }
            if total != end {
                slot.file.set_len(total)?;
            }
            // A volume without empty ranges still has every byte.
            let _ = holes.finish(&slot.file, self.job.cancel);
            self.job.cancel.check()?;
            self.land(item, slot, &reply.stamp, reply.attrs)?;
            Ok(total)
        }))
    }

    fn create(&self, path: &Path) -> io::Result<Slot> {
        let dir = folder(self.job.destination, parent(path))?;
        Slot::new(dir, self.job.temporary())
    }

    fn install(&self, items: Vec<(Item, Reply)>) {
        let mut parents = Parents::new(self.job.destination);
        for (item, reply) in items {
            if self.job.stop.load(Relaxed) || self.job.cancel.check().is_err() {
                self.finished();
                continue;
            }
            let result = match item.what {
                What::Folder => {
                    let own = reply.stamp.mode & 0o700 == 0o700;
                    if !own || reply.attrs.as_ref().is_some_and(attrs::Incoming::guarded) {
                        self.late.lock().unwrap().push((item, reply));
                        self.finished();
                        continue;
                    }
                    self.finish_folder(&item, reply)
                }
                _ if reply.details => match self.details(&item, reply, &mut parents) {
                    Ok(false) => {
                        let mut record = item.record;
                        record.row.action = Action::Replace;
                        self.again.lock().unwrap().push(record);
                        self.finished();
                        continue;
                    }
                    result => result.map(|_| 0),
                },
                _ => self.write(&item, reply, &mut parents),
            };
            self.settle(&item, result);
        }
    }

    fn write(&self, item: &Item, reply: Reply, parents: &mut Parents<'_>) -> io::Result<u64> {
        let dir = parents.open(item.path())?;
        let name = item.path().file_name().ok_or_else(invalid)?;
        if reply.stamp.kind == Kind::Link {
            let temp = self.job.temporary();
            let cancel = self.job.cancel;
            payload::install_non_regular(reply.attrs, &reply.stamp, dir, &temp, cancel).map_err(
                |e| {
                    let _ = fs::unlinkat(dir, &temp, AtFlags::empty());
                    e
                },
            )?;
            self.job
                .land(dir, &temp, name, item.record.row.action != Action::Add)?;
            return Ok(0);
        }
        let slot = Slot::new(dir.try_clone()?, self.job.temporary())?;
        slot.file.write_all_at(&reply.data, 0)?;
        self.land(item, slot, &reply.stamp, reply.attrs)?;
        let size = reply.data.len() as u64;
        self.job.moved.fetch_add(size, Relaxed);
        Ok(size)
    }

    /// Finish a complete private file and give it its name.
    fn land(
        &self,
        item: &Item,
        mut slot: Slot,
        stamp: &Stamp,
        attrs: Option<attrs::Incoming>,
    ) -> io::Result<()> {
        if let Some(attrs) = attrs {
            attrs.apply(attrs::Destination::new(&slot.file)?, self.job.cancel)?;
        }
        stage::set_mode_time(&slot.file, stamp)?;
        let name = item.path().file_name().ok_or_else(invalid)?;
        let replace = item.record.row.action != Action::Add;
        slot.kept = true;
        self.job.land(&slot.dir, &slot.name, name, replace)?;
        if let Some(s) = item.record.source.as_ref().filter(|s| s.links > 1) {
            let mut landed = self.landed.lock().unwrap();
            landed
                .entry((s.dev, s.ino))
                .or_insert_with(|| item.path().to_owned());
        }
        Ok(())
    }

    /// The contents already match. Bring over the date, permissions, and tags.
    /// False means that the copy changed, so it needs the contents after all.
    fn details(&self, item: &Item, reply: Reply, parents: &mut Parents<'_>) -> io::Result<bool> {
        let dir = parents.open(item.path())?;
        let name = item.path().file_name().ok_or_else(invalid)?;
        let output = scan::open_file(dir, name)?;
        let old = scan::metadata(fs::fstat(&output)?)?;
        let compared = item.record.destination.as_ref().ok_or_else(invalid)?;
        if (old.size, old.mtime) != (compared.size, compared.mtime) {
            return Ok(false);
        }
        if let Some(attrs) = reply.attrs {
            let pinned = attrs::Destination::reviewed(&output, old.links)?;
            attrs.apply(pinned, self.job.cancel)?;
        }
        stage::set_mode_time(&output, &reply.stamp)?;
        Ok(true)
    }

    fn finish_folder(&self, item: &Item, reply: Reply) -> io::Result<u64> {
        let output = folder(self.job.destination, item.path())?;
        if let Some(attrs) = reply.attrs {
            attrs.apply(attrs::Destination::new(&output)?, self.job.cancel)?;
        }
        stage::set_mode_time(&output, &reply.stamp)?;
        Ok(0)
    }
}

/// A private file beside its final name, removed unless it lands.
struct Slot {
    dir: File,
    name: OsString,
    file: File,
    kept: bool,
}

impl Slot {
    fn new(dir: File, name: OsString) -> io::Result<Self> {
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let file = fs::openat(&dir, &name, flags, Bits::from_raw_mode(0o600))?.into();
        Ok(Self {
            dir,
            name,
            file,
            kept: false,
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if !self.kept {
            let _ = fs::unlinkat(&self.dir, &self.name, AtFlags::empty());
        }
    }
}
