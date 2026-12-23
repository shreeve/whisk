//! One pass over an approved review, from a source on another computer.
//!
//! The receiver asks for items in the order of its review and does not wait
//! for one before it asks for the next. The source reads several at a time,
//! as they are now, and answers in order. The receiver writes them on several
//! threads. The rules are those of a local pass in `apply`.
use super::attrs::{Destination, Incoming, Outgoing};
use super::source::Included;
use super::stream::{short_span, transfer, Pool, ShortSpan, BLOCK};
use super::*;
use crate::job::{Phase, Progress};
use crate::ssh::{Input, Output};
use crate::sync::apply::{self, folder, parent, Group, Landed, Linked, Parents, Rows};
use crate::sync::approve::Approved;
use crate::sync::files::{self, Check, Shorter, Slot};
use rustix::fs::{self, AtFlags};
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
/// Send a larger file as it is read, never whole from memory.
const WHOLE: u64 = BLOCK as u64;
/// Check that a folder accepts files before asking for one this large.
const LARGE: u64 = 16 << 20;
const REPORT: Duration = Duration::from_millis(50);

// Requests.
const GET: u8 = b'g';
const DETAILS: u8 = b'd';
const LINK: u8 = b'l';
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
// What an item brings between its stamp and its details.
const NOTHING: u8 = 0;
const DATA: u8 = 1;
const SPANS: u8 = 2;
// Within the spans of one file.
const SPAN: u8 = 1;
const DONE: u8 = 0;
const BROKEN: u8 = 2;

fn byte(r: &mut impl Read) -> io::Result<u8> {
    Ok(wire::read::<1>(r)?[0])
}

fn name(path: &Path) -> io::Result<&OsStr> {
    path.file_name().ok_or_else(invalid)
}

fn stopped() -> io::Error {
    io::Error::other("stopped")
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

/// Why the source left an item out. Error numbers differ between systems.
const LEAVE: [libc::c_int; 4] = [libc::ENOENT, libc::EACCES, libc::EEXIST, libc::EDEADLK];
/// It became shorter. The numbers before this one are places in `LEAVE`.
const SHORTER: u8 = LEAVE.len() as u8;
const FAILED: u8 = SHORTER + 1;

fn reason(error: &io::Error) -> u8 {
    if error.get_ref().is_some_and(|e| e.is::<Shorter>()) {
        return SHORTER;
    }
    let number = match error.kind() {
        io::ErrorKind::NotFound => libc::ENOENT,
        io::ErrorKind::PermissionDenied => libc::EACCES,
        _ => error.raw_os_error().unwrap_or(0),
    };
    let kind = LEAVE.iter().position(|&n| n == number);
    kind.map_or(FAILED, |kind| kind as u8)
}

fn get_reason(r: &mut impl Read) -> io::Result<io::Error> {
    Ok(match byte(r)? {
        SHORTER => io::Error::other(Shorter),
        kind => match LEAVE.get(kind as usize) {
            Some(&number) => io::Error::from_raw_os_error(number),
            None => io::Error::other("could not read"),
        },
    })
}

// The source.

enum Ask {
    Get,
    /// The contents matched at this size and date.
    Details(u64, (i64, i64)),
    /// The receiver already has the file with this number.
    Link(u64),
    Folder,
    Exists,
}

enum Order {
    Items(Vec<(Ask, PathBuf)>),
    Root,
    Last,
}

/// Bytes that are ready to send, then possibly one file to send as it is read.
#[derive(Default)]
struct Part {
    data: Vec<u8>,
    items: usize,
    bytes: u64,
    file: Option<(File, u64)>,
}

type Answer = io::Result<Vec<Part>>;

/// The source's side of one pass.
struct Sender<'a> {
    root: &'a Root,
    included: Included<'a>,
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
        included: Included::new(req),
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
        let jobs = Arc::new(Mutex::new(jobs));
        let reader = scope.spawn(move || sender.requests(requests, &orders, &work));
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
            items: self.planned.0,
            bytes: self.planned.1,
            items_done: done.min(self.planned.0),
            bytes_done: self.sent.load(Relaxed).min(self.planned.1),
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
                LINK => Ask::Link(number(&mut input)?),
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
                other => return Err(unexpected(other, &mut input)),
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
            self.included.check(&path)?;
            let (start, bytes) = (part.data.len(), part.bytes);
            let result = if self.stop.load(Relaxed) {
                Err(stopped())
            } else {
                self.item(&ask, &path, &mut parents, &mut part)
            };
            if let Err(e) = result {
                if apply::fatal(&e) {
                    return Err(e);
                }
                part.data.truncate(start);
                part.bytes = bytes;
                part.data.extend_from_slice(&[LEFT, reason(&e)]);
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
        let name = name(path)?;
        let out = &mut part.data;
        let dir = match ask {
            Ask::Exists => {
                let found = parents.open(path).and_then(|dir| scan::exists(dir, name));
                out.push(if apply::missing(found)? { YES } else { NO });
                return Ok(());
            }
            Ask::Folder => {
                let file = folder(&self.root.fd, path)?;
                put_item(out, ITEM, &scan::metadata(fs::fstat(&file)?)?, NOTHING)?;
                return put_details(out, Some(&file));
            }
            _ => parents.open(path)?,
        };
        let file = match scan::open_file(dir, name) {
            // Only links refuse to open this way.
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                let stamp = scan::lookup(dir, name)?;
                if stamp.kind != Kind::Link {
                    return Err(io::Error::other("changed while reading"));
                }
                put_item(out, ITEM, &stamp, NOTHING)?;
                return put_details(out, files::metadata_file(dir, name, &stamp)?.as_ref());
            }
            file => file?,
        };
        let stamp = scan::metadata(fs::fstat(&file)?)?;
        apply::check_copyable(&stamp)?;
        match ask {
            Ask::Link(number) if *number == stamp.ino => {
                out.push(YES);
                return Ok(());
            }
            Ask::Details(size, mtime) if (*size, *mtime) == (stamp.size, stamp.mtime) => {
                put_item(out, DETAILS, &stamp, NOTHING)?;
                return put_details(out, Some(&file));
            }
            _ => {}
        }
        // A file may still be growing. Take what it holds now with the date
        // read above, so the next sync sees whatever came later. Its details
        // follow the data, for the same reason.
        if stamp.size <= WHOLE {
            let before = out.len();
            put_item(out, ITEM, &stamp, DATA)?;
            let start = out.len() + 4;
            out.resize(start + stamp.size as usize, 0);
            let mut end = start;
            while end < out.len() {
                match file.read_at(&mut out[end..], (end - start) as u64) {
                    Ok(0) => return Err(io::Error::other(Shorter)),
                    Ok(n) => end += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
            out[start - 4..start].copy_from_slice(&((end - start) as u32).to_be_bytes());
            let details = Outgoing::new(&file)?;
            if !details.large() {
                part.bytes += (end - start) as u64;
                out.push(1);
                return details.write(out);
            }
            out.truncate(before);
        }
        put_item(out, ITEM, &stamp, SPANS)?;
        part.file = Some((file, stamp.size));
        Ok(())
    }

    fn replies(
        &self,
        waiting: &mpsc::Receiver<mpsc::Receiver<Answer>>,
        out: &mut Output<'_>,
    ) -> io::Result<()> {
        let mut pool = Pool::default();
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
                    self.spans(out, &file, size, &mut pool)?;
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
    ) -> io::Result<()> {
        let holes = files::sparse(file, size).unwrap_or(false);
        let failed = Mutex::new(None);
        let mut at = 0;
        while at < size {
            let range = files::data_range(file, at, size, holes);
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
                self.cancel,
                |pos, data| {
                    if self.stop.load(Relaxed) {
                        return Err(io::Error::other(ShortSpan));
                    }
                    file.read_exact_at(data, pos).map_err(|e| {
                        *failed.lock().unwrap() = Some(match e.kind() {
                            io::ErrorKind::UnexpectedEof => io::Error::other(Shorter),
                            _ => e,
                        });
                        io::Error::other(ShortSpan)
                    })
                },
                |pos, data| {
                    out.write_all(if pos == start { &header } else { &[SPAN] })?;
                    out.write_all(data)?;
                    at = pos + data.len() as u64;
                    self.sent.fetch_add(data.len() as u64, Relaxed);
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
        // The end can go while an empty range is passed over.
        let read = failed.into_inner().unwrap().map_or(Ok(()), Err);
        let read = read.and_then(|()| files::still_as_long(file, size));
        let details = match read.and_then(|()| Outgoing::new(file)) {
            Ok(details) => details,
            Err(e) => return out.write_all(&[BROKEN, reason(&e)]),
        };
        out.write_all(&[DONE, 1])?;
        details.write(out)
    }
}

fn put_item(out: &mut Vec<u8>, tag: u8, stamp: &Stamp, body: u8) -> io::Result<()> {
    out.push(tag);
    put_stamp(out, stamp)?;
    out.push(body);
    Ok(())
}

fn put_details(out: &mut Vec<u8>, file: Option<&File>) -> io::Result<()> {
    out.push(file.is_some().into());
    file.map_or(Ok(()), |file| Outgoing::new(file)?.write(out))
}

fn get_details(input: &mut impl Read, kind: Kind) -> io::Result<Option<Incoming>> {
    Ok(match (flag(input)?, kind) {
        (false, _) => None,
        (true, Kind::File) => Some(Incoming::regular(input)?),
        (true, kind) => Some(Incoming::non_regular(input, kind)?),
    })
}

// The receiver.

/// What to ask the source about one item.
#[derive(Clone, Copy, PartialEq)]
enum What {
    Get,
    Details,
    Link(u64),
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

    /// The source file that this name shared with others in the review.
    fn group(&self) -> Option<Group> {
        let source = self.record.source.as_ref().filter(|s| s.links > 1);
        source.map(|s| (s.dev, s.ino))
    }
}

enum Want {
    Items(Vec<Item>),
    Root,
    Last,
}

/// One item as the source sent it.
struct Reply {
    stamp: Stamp,
    details: Option<Incoming>,
    /// None if the contents already match.
    data: Option<Vec<u8>>,
}

/// The destination's side of one pass.
struct Receiver<'a> {
    job: apply::Job<'a>,
    device: u64,
    pending: Mutex<usize>,
    idle: Condvar,
    /// The first error that ends the whole pass.
    error: Mutex<Option<io::Error>>,
    /// No more replies can arrive.
    lost: AtomicBool,
    /// Names that this volume could not link, and now need the contents.
    again: Mutex<Vec<Record>>,
    /// Files with several names at the source, by their group in the review.
    landed: Mutex<HashMap<Group, Landed>>,
    /// Folders that could close their contents to the rest of the pass.
    late: Mutex<Vec<(Item, Reply)>>,
}

pub(super) fn receive(approved: &Approved, io: &mut Connection) -> io::Result<Outcome> {
    #[cfg(target_os = "macos")]
    let _policy = scan::inhibit_hydration()?;
    let review = &approved.review;
    let cancel = &review.cancel;
    review.destination.still_there()?;
    let plan = apply::Plan::of(review, approved.count);
    let receiver = Receiver {
        job: apply::Job::new(None, &review.destination.fd, cancel, plan),
        device: review.source.initial().dev,
        pending: Mutex::new(0),
        idle: Condvar::new(),
        error: Mutex::default(),
        lost: AtomicBool::new(false),
        again: Mutex::default(),
        landed: Mutex::default(),
        late: Mutex::default(),
    };
    receiver.job.report();
    let tell = !io.is_client();
    let (requests, replies) = io.asking()?;
    let result = std::thread::scope(|scope| {
        let receiver = &receiver;
        let (wants, wanted) = mpsc::sync_channel(GROUPS * 2);
        let (work, jobs) = mpsc::sync_channel::<Vec<(Item, Reply)>>(GROUPS);
        let jobs = Arc::new(Mutex::new(jobs));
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
        let ended = asker.finish(asked.is_err());
        drop(asker);
        let read = join(reader);
        // The other computer's own explanation comes first, then the first
        // failure here. A closed connection only follows from either.
        let first = receiver.error.lock().unwrap().take();
        match (read, first, asked.and(ended)) {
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
    apply::finish(receiver.job, &review.destination)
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
        let mut data = Vec::with_capacity(64);
        match what {
            What::Get => data.push(GET),
            What::Details => {
                let s = record.source.as_ref().ok_or_else(invalid)?;
                data.push(DETAILS);
                data.extend_from_slice(&s.size.to_be_bytes());
                data.extend_from_slice(&s.mtime.0.to_be_bytes());
                data.extend_from_slice(&s.mtime.1.to_be_bytes());
            }
            What::Link(number) => {
                data.push(LINK);
                data.extend_from_slice(&number.to_be_bytes());
            }
            What::Folder => data.push(FOLDER),
            What::Extra => data.push(EXISTS),
        }
        put_path(&mut data, &record.row.path)?;
        self.out.write_all(&data)?;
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
        let mut rows = Rows::new(job);
        for item in records(&review.records) {
            let Some(item) = rows.next(item?)? else {
                continue;
            };
            let stamp = item.source.as_ref().ok_or_else(invalid)?;
            if item.row.action == Action::Metadata && stamp.kind == Kind::File {
                self.ask(What::Details, item)?;
                continue;
            }
            if stamp.size >= LARGE {
                let access = fs::Access::WRITE_OK | fs::Access::EXEC_OK;
                let open = rows
                    .parents
                    .open(&item.row.path)
                    .and_then(|dir| Ok(fs::accessat(dir, ".", access, AtFlags::empty())?));
                if let Err(e) = open {
                    job.settle(&item.row.path, Err(e))?;
                    continue;
                }
            }
            self.ask(What::Get, item)?;
        }
        self.settle()?;
        self.linked(rows.linked())?;
        // Deletions follow every copy, children before their folders. Require
        // the source to still be there, or a lost drive would look empty.
        if review.summary.deletions > 0 && !job.keeps_extras(review)? {
            self.roots(review)?;
            for item in apply::reverse(&review.records) {
                let item = item?;
                if item.row.action == Action::Delete {
                    self.ask(What::Extra, item)?;
                }
            }
            self.settle()?;
        }
        // Folder dates come last, because every change inside one updates it.
        for item in apply::reverse(&review.records) {
            let item = item?;
            if rows.unfinished(&item) {
                self.ask(What::Folder, item)?;
            }
        }
        self.settle()?;
        let mut late = std::mem::take(&mut *receiver.late.lock().unwrap());
        late.sort_by(|a, b| b.0.path().cmp(a.0.path()));
        for (item, reply) in late {
            let result = receiver.finish_folder(&item, reply);
            job.settle(item.path(), result)?;
        }
        self.roots(review)?;
        self.check()
    }

    /// Names that share one file at the source also share one in the copy.
    /// Fetch each file under its first name, or the next if that one fails.
    fn linked(&mut self, (mut items, landed): Linked) -> io::Result<()> {
        let receiver = self.receiver;
        *receiver.landed.lock().unwrap() = landed;
        while !items.is_empty() {
            let mut asked = HashSet::new();
            let mut rest = Vec::new();
            for item in items {
                let stamp = item.source.as_ref().ok_or_else(invalid)?;
                let group = (stamp.dev, stamp.ino);
                let landed = receiver.landed.lock().unwrap().get(&group).cloned();
                let first = landed.as_ref().filter(|l| l.lends_to(&item));
                let what = match first.filter(|_| receiver.job.links.load(Relaxed)) {
                    Some(first) => What::Link(first.number),
                    // Two names of one file must not change it at once.
                    None if landed.is_none() && !asked.insert(group) => {
                        rest.push(item);
                        continue;
                    }
                    None => self.contents(&item),
                };
                self.ask(what, item)?;
            }
            self.settle()?;
            for item in std::mem::take(&mut *receiver.again.lock().unwrap()) {
                self.ask(self.contents(&item), item)?;
            }
            self.settle()?;
            items = rest;
        }
        Ok(())
    }

    fn contents(&self, item: &Record) -> What {
        match item.row.action {
            Action::Metadata => What::Details,
            _ => What::Get,
        }
    }
}

impl Receiver<'_> {
    fn fail(&self, error: io::Error) {
        self.job.stop.store(true, Relaxed);
        self.error.lock().unwrap().get_or_insert(error);
        self.idle.notify_all();
    }

    fn check(&self) -> io::Result<()> {
        if self.job.stop.load(Relaxed) {
            return Err(stopped());
        }
        self.job.cancel.check()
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
                let tags: &[u8] = match item.what {
                    What::Extra => &[LEFT, YES, NO],
                    What::Link(_) => &[LEFT, ITEM, YES],
                    What::Details => &[LEFT, ITEM, DETAILS],
                    What::Get | What::Folder => &[LEFT, ITEM],
                };
                let tag = self.reply(&mut input, tags)?;
                if item.what == What::Extra {
                    let found = match tag {
                        LEFT => Err(get_reason(&mut input)?),
                        tag => Ok(tag == YES),
                    };
                    let result = self.check().and_then(|()| {
                        let dir = parents.open(item.path())?;
                        self.job.delete_unless(&item.record, dir, |_| found)
                    });
                    self.settle(&item, result);
                    continue;
                }
                if tag == LEFT {
                    let why = get_reason(&mut input)?;
                    if item.what == What::Folder && item.record.row.action == Action::Add {
                        // It vanished before anything inside could arrive.
                        if let Some(name) = item.path().file_name() {
                            let _ = parents
                                .open(item.path())
                                .map(|dir| fs::unlinkat(dir, name, AtFlags::REMOVEDIR));
                        }
                    }
                    self.settle(&item, Err(why));
                    continue;
                }
                if tag == YES {
                    self.link(item, &mut parents);
                    continue;
                }
                let stamp = get_stamp(&mut input, self.device)?;
                let folder = item.what == What::Folder;
                if (stamp.kind == Kind::Dir) != folder
                    || !matches!(stamp.kind, Kind::Dir | Kind::File | Kind::Link)
                    || (!folder && stamp.privileged_mode())
                {
                    return Err(invalid());
                }
                let whole = stamp.kind == Kind::File && tag == ITEM;
                let data = match byte(&mut input)? {
                    NOTHING if !whole => None,
                    DATA if whole => {
                        let size = u32::from_be_bytes(wire::read(&mut input)?);
                        if u64::from(size) > WHOLE || u64::from(size) != stamp.size {
                            return Err(invalid());
                        }
                        let mut data = vec![0; size as usize];
                        input.read_exact(&mut data)?;
                        Some(data)
                    }
                    SPANS if whole => {
                        hand(&mut ready);
                        let result = self.spans(&item, &stamp, &mut input, &mut pool)?;
                        self.settle(&item, result);
                        continue;
                    }
                    _ => return Err(invalid()),
                };
                let details = get_details(&mut input, stamp.kind)?;
                ready.push((
                    item,
                    Reply {
                        stamp,
                        details,
                        data,
                    },
                ));
            }
            hand(&mut ready);
        }
        Ok(())
    }

    fn reply(&self, input: &mut impl Read, tags: &[u8]) -> io::Result<u8> {
        match byte(input)? {
            tag if tags.contains(&tag) => Ok(tag),
            other => Err(unexpected(other, input)),
        }
    }

    /// Give the file that already landed one more name.
    fn link(&self, item: Item, parents: &mut Parents<'_>) {
        let group = item.group();
        let first = group.and_then(|g| self.landed.lock().unwrap().get(&g).cloned());
        let result = self.check().and_then(|()| {
            let first = first.ok_or_else(invalid)?.path;
            let dir = parents.open(item.path())?;
            let old = item.record.destination.as_ref();
            self.job.link(&first, dir, name(item.path())?, old)
        });
        match result {
            Err(e) if self.job.unlinkable(&e) => {
                self.again.lock().unwrap().push(item.record);
                self.finished();
            }
            result => self.settle(&item, result),
        }
    }

    /// Write a file while it arrives. The outer error means that the stream
    /// itself failed. Otherwise read all of it, even if it cannot be kept.
    fn spans(
        &self,
        item: &Item,
        stamp: &Stamp,
        input: &mut (impl Read + Send),
        pool: &mut Pool,
    ) -> io::Result<io::Result<u64>> {
        let size = stamp.size;
        let mut holes = files::Holes::default();
        let mut slot = self.create(item.path());
        let mut check = slot
            .as_ref()
            .ok()
            .map(|slot| Check::new(self.job.verify, &slot.file));
        let mut end = 0;
        loop {
            match byte(input)? {
                SPAN => {}
                DONE => break,
                BROKEN => return Ok(Err(get_reason(input)?)),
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
                    if let (Ok(out), Some(check)) = (&slot, &mut check) {
                        let written = self.check().and_then(|()| {
                            check.data(pos, data);
                            out.file.write_all_at(data, pos)
                        });
                        if let Err(e) = written {
                            slot = Err(if apply::fatal(&e) {
                                self.fail(e);
                                stopped()
                            } else {
                                e
                            });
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
        let details = get_details(input, Kind::File)?;
        Ok(slot.and_then(|slot| {
            self.check()?;
            if size != end {
                holes.record(end, size)?;
                slot.file.set_len(size)?;
            }
            // A volume without empty ranges still has every byte.
            let _ = holes.finish(&slot.file, self.job.cancel);
            self.check()?;
            if let Some(check) = check {
                check.confirm(&slot.file, self.job.cancel)?;
            }
            self.land(item, slot, stamp, details)?;
            Ok(size)
        }))
    }

    fn create(&self, path: &Path) -> io::Result<Slot> {
        let dir = folder(self.job.destination, parent(path))?;
        Slot::new(dir, self.job.temporary())
    }

    fn install(&self, items: Vec<(Item, Reply)>) {
        let mut parents = Parents::new(self.job.destination);
        for (item, reply) in items {
            if self.check().is_err() {
                self.finished();
                continue;
            }
            let result = match item.what {
                What::Folder => {
                    let own = reply.stamp.mode & 0o700 == 0o700;
                    if !own || reply.details.as_ref().is_some_and(Incoming::guarded) {
                        self.late.lock().unwrap().push((item, reply));
                        self.finished();
                        continue;
                    }
                    self.finish_folder(&item, reply)
                }
                _ => self.write(&item, reply, &mut parents),
            };
            self.settle(&item, result);
        }
    }

    fn write(&self, item: &Item, reply: Reply, parents: &mut Parents<'_>) -> io::Result<u64> {
        let dir = parents.open(item.path())?;
        let old = item.record.destination.as_ref();
        if reply.stamp.kind == Kind::Link {
            let temp = self.job.temporary();
            files::make_link(dir, &temp, &reply.stamp, |file| {
                match (reply.details, file) {
                    (Some(details), Some(file)) => {
                        details.apply(Destination::new(file)?, self.job.cancel)
                    }
                    _ => Ok(()),
                }
            })?;
            self.job.land(dir, &temp, name(item.path())?, old)?;
            return Ok(0);
        }
        let Some(data) = &reply.data else {
            return self.details(item, reply, dir);
        };
        let slot = Slot::new(dir.try_clone()?, self.job.temporary())?;
        let mut check = Check::new(self.job.verify, &slot.file);
        slot.file.write_all_at(data, 0)?;
        check.data(0, data);
        check.confirm(&slot.file, self.job.cancel)?;
        let size = data.len() as u64;
        self.land(item, slot, &reply.stamp, reply.details)?;
        self.job.moved.fetch_add(size, Relaxed);
        Ok(size)
    }

    /// Finish a complete private file and give it its name.
    fn land(
        &self,
        item: &Item,
        mut slot: Slot,
        stamp: &Stamp,
        details: Option<Incoming>,
    ) -> io::Result<()> {
        if let Some(details) = details {
            details.apply(Destination::new(&slot.file)?, self.job.cancel)?;
        }
        files::set_mode_time(&slot.file, stamp)?;
        slot.kept = true;
        let old = item.record.destination.as_ref();
        self.job
            .land(&slot.dir, &slot.name, name(item.path())?, old)?;
        self.landed(item, stamp, true);
        Ok(())
    }

    fn landed(&self, item: &Item, stamp: &Stamp, new: bool) {
        if let Some(group) = item.group() {
            let mut all = self.landed.lock().unwrap();
            Landed::note(&mut all, group, stamp.ino, item.path(), new);
        }
    }

    /// The contents already match. Bring over the date, permissions, and tags.
    fn details(&self, item: &Item, reply: Reply, dir: &File) -> io::Result<u64> {
        let output = scan::open_file(dir, name(item.path())?)?;
        let old = scan::metadata(fs::fstat(&output)?)?;
        let compared = item.record.destination.as_ref().ok_or_else(invalid)?;
        if !apply::matches(&old, compared, &reply.stamp) {
            return Err(apply::taken());
        }
        files::update(&output, || {
            if let Some(details) = reply.details {
                let output = Destination::reviewed(&output, old.links)?;
                details.apply(output, self.job.cancel)?;
            }
            files::set_mode_time(&output, &reply.stamp)
        })?;
        self.landed(item, &reply.stamp, false);
        Ok(0)
    }

    fn finish_folder(&self, item: &Item, reply: Reply) -> io::Result<u64> {
        let output = folder(self.job.destination, item.path())?;
        if let Some(details) = reply.details {
            details.apply(Destination::new(&output)?, self.job.cancel)?;
        }
        files::set_mode_time(&output, &reply.stamp)?;
        Ok(0)
    }
}
