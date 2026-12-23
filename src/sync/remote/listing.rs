//! Compare with a source on another computer in one stream.
//!
//! The source lists its folders in the planner's order, several at a time,
//! and sends them in large windows. The receiver reads its own side of each
//! window, and asks for digests only where the listings cannot decide. Both
//! sides take changing folders as they are.
//!
//! Each reply is read in full before the next request, so neither side can
//! fill a pipe while the other does the same.
use super::*;
use crate::sync::ahead::{Ahead, Pair, Slot, WINDOW};
use crate::sync::compare::{rounds, Comparator, Comparison};
use crate::sync::plan::{Clock, Rules};
use source::Included;
use std::collections::{HashMap, VecDeque};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{SystemTime, UNIX_EPOCH};

/// Entries and folders in one window.
const ENTRIES: usize = 16 * 1024;
const FOLDERS: usize = 2048;
/// Clocks further apart than this do not order events between computers.
const SKEW: i64 = 5_000_000_000;
/// In `Question::rounds`: a digest of the details too.
const DETAILS: u8 = 1 << 3;

const LISTED: u8 = 1;
const GONE: u8 = 2;
const DENIED: u8 = 3;
const EVICTED: u8 = 4;

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |t| t.as_nanos() as i64)
}

fn count(r: &mut impl io::Read) -> io::Result<usize> {
    Ok(u32::from_be_bytes(wire::read(r)?) as usize)
}

fn descends(stamp: &Stamp) -> bool {
    stamp.kind == Kind::Dir && !stamp.privileged_mode()
}

// The source.

struct Pending {
    path: PathBuf,
    slot: Arc<Slot>,
    requested: bool,
}

/// Answer one comparison, from TREE until TEND.
pub(super) fn serve(
    root: &Root,
    io: &mut Connection,
    req: &Request,
    cancel: &Cancellation,
) -> io::Result<()> {
    send(io, b"TREE", &now().to_be_bytes())?;
    let names = Included::new(req);
    let ahead = Ahead::new(root, root, cancel, Rules::none());
    ahead.run(|| {
        let top = Slot::new(Path::new(""), Some(&root.initial), None);
        let mut pending = vec![Pending {
            path: PathBuf::new(),
            slot: Arc::new(top),
            requested: true,
        }];
        let mut comparator = Comparator::default();
        loop {
            cancel.check()?;
            match &tag(io)? {
                b"PROG" => progress(io, cancel)?,
                b"MORE" => {
                    let data = window(&ahead, &names, &mut pending, &mut comparator)?;
                    io.write_all(&data)?;
                    io.flush()?;
                }
                b"ASKS" => {
                    let asked = (0..count(io)?)
                        .map(|_| Question::read(io))
                        .collect::<io::Result<Vec<_>>>()?;
                    asked.iter().try_for_each(|ask| names.check(&ask.path))?;
                    let mut data = Vec::new();
                    for answer in digests(&root.fd, &asked, cancel)? {
                        data.push(answer.is_some().into());
                        for digest in answer.into_iter().flatten() {
                            data.extend_from_slice(&digest.to_be_bytes());
                        }
                    }
                    io.write_all(&data)?;
                    io.flush()?;
                }
                b"TEND" => return send(io, b"OKAY", &[]),
                _ => return Err(invalid()),
            }
        }
    })
}

fn window(
    ahead: &Ahead<'_>,
    names: &Included<'_>,
    pending: &mut Vec<Pending>,
    comparator: &mut Comparator,
) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    let (mut entries, mut folders) = (0, 0);
    while entries < ENTRIES && folders < FOLDERS {
        let Some(Pending { path, slot, .. }) = pending.pop() else {
            break;
        };
        folders += 1;
        ahead.cancel.reading(Some(&path));
        let pair = match ahead.take(&slot, comparator) {
            Err(e) if !path.as_os_str().is_empty() => {
                data.push(match e.kind() {
                    io::ErrorKind::NotFound => GONE,
                    io::ErrorKind::PermissionDenied => DENIED,
                    _ if e.raw_os_error() == Some(libc::EDEADLK) => EVICTED,
                    _ => return Err(io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
                });
                put_path(&mut data, &path)?;
                continue;
            }
            pair => pair?,
        };
        data.push(LISTED);
        put_path(&mut data, &path)?;
        let start = pending.len();
        pair.left.chunks(1024, |rows| {
            let sent = rows.iter().filter(|(name, _)| names.selects(&path, name));
            let n = sent.clone().count();
            if n == 0 {
                return Ok(());
            }
            entries += n;
            data.extend_from_slice(&(n as u32).to_be_bytes());
            for (name, stamp) in sent {
                wire::path(&mut data, name)?;
                put_stamp(&mut data, stamp)?;
                if descends(stamp) && names.enters(&path, name) {
                    let path = path.join(name);
                    pending.push(Pending {
                        slot: Arc::new(Slot::new(&path, Some(stamp), None)),
                        path,
                        requested: false,
                    });
                }
            }
            Ok(())
        })?;
        data.extend_from_slice(&0u32.to_be_bytes());
        pending[start..].reverse();
        let wanted = if ahead.roomy() { WINDOW } else { 1 };
        let mut slots: Vec<_> = pending
            .iter_mut()
            .rev()
            .take(wanted)
            .filter_map(|p| (!std::mem::replace(&mut p.requested, true)).then(|| p.slot.clone()))
            .collect();
        slots.reverse();
        ahead.request(slots);
    }
    ahead.cancel.reading(None);
    data.extend_from_slice(&[0, u8::from(!pending.is_empty())]);
    Ok(data)
}

/// Digests of one item: any of its content rounds, then its details.
struct Question {
    path: PathBuf,
    size: u64,
    rounds: u8,
}

impl Question {
    fn read(io: &mut Connection) -> io::Result<Self> {
        let path = path(io)?;
        scan::check_path(&path)?;
        Ok(Self {
            path,
            size: number(io)?,
            rounds: wire::read::<1>(io)?[0],
        })
    }
}

/// None means that the item changed, vanished, or cannot be read.
fn digest(
    root: &File,
    ask: &Question,
    comparator: &mut Comparator,
    large: &Mutex<()>,
    cancel: &Cancellation,
) -> io::Result<Option<Vec<u128>>> {
    let answer = (|| {
        let dir = apply::folder(root, apply::parent(&ask.path))?;
        let name = ask.path.file_name().ok_or_else(invalid)?;
        let mut answer = Vec::new();
        if ask.rounds & !DETAILS != 0 {
            let file = scan::open_file(&dir, name)?;
            let live = file.metadata()?;
            if !live.is_file() || live.len() != ask.size {
                return Err(invalid());
            }
            for (i, (range, _)) in rounds(ask.size).enumerate() {
                if ask.rounds & 1 << i != 0 {
                    let _one = (range.end - range.start > 1 << 20).then(|| large.lock());
                    let read = |buf: &mut [u8], at| file.read_at(buf, at);
                    answer.push(comparator.digest(read, range, cancel)?);
                }
            }
        }
        if ask.rounds & DETAILS != 0 {
            let live = scan::lookup(&dir, name)?;
            let mut data = Vec::new();
            if let Some(file) = files::metadata_file(&dir, name, &live)? {
                attrs::Outgoing::new(&file)?.write(&mut data)?;
            }
            answer.push(xxhash_rust::xxh3::xxh3_128(&data));
        }
        Ok(answer)
    })();
    cancel.check()?;
    Ok(answer.ok())
}

fn digests(
    root: &File,
    asked: &[Question],
    cancel: &Cancellation,
) -> io::Result<Vec<Option<Vec<u128>>>> {
    let next = AtomicUsize::new(0);
    let large = Mutex::new(());
    let work = || -> io::Result<Vec<_>> {
        #[cfg(target_os = "macos")]
        let _policy = scan::inhibit_hydration()?;
        let mut comparator = Comparator::default();
        let mut done = Vec::new();
        while let Some((i, ask)) = Some(next.fetch_add(1, Relaxed)).and_then(|i| {
            let ask = asked.get(i)?;
            Some((i, ask))
        }) {
            done.push((i, digest(root, ask, &mut comparator, &large, cancel)?));
        }
        Ok(done)
    };
    let mut answers: Vec<Option<Vec<u128>>> = Vec::new();
    answers.resize_with(asked.len(), || None);
    std::thread::scope(|scope| -> io::Result<()> {
        let others: Vec<_> = (1..threads().min(asked.len().div_ceil(4)))
            .map(|_| scope.spawn(work))
            .collect();
        let mut result = work();
        for other in others {
            let done = other
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("comparison worker panicked")));
            result = result.and_then(|mut all| {
                all.extend(done?);
                Ok(all)
            });
        }
        for (i, answer) in result? {
            answers[i] = answer;
        }
        Ok(())
    })?;
    Ok(answers)
}

// The receiver.

struct Frame {
    path: PathBuf,
    /// The destination has this folder too, and `pair` includes it.
    shared: bool,
    pair: io::Result<Pair>,
}

/// An undecided pair, by its frame and name.
struct Open {
    frame: usize,
    name: OsString,
    question: Question,
    /// The decision if no content is in doubt.
    settled: Reason,
    details: bool,
    read: u64,
}

/// The receiver's side: a source on another computer, read folder by folder.
pub(in crate::sync) struct Far<'a> {
    source: &'a Source,
    names: Included<'a>,
    rules: Rules,
    comparator: Comparator,
    /// Folders on both sides, with a reader that may already be at work.
    shared: HashMap<PathBuf, Arc<Slot>>,
    frames: VecDeque<Frame>,
    more: bool,
}

impl<'a> Far<'a> {
    /// Ask for the source's clock, and say how it relates to this one.
    pub(in crate::sync) fn clock(source: &'a Source) -> io::Result<Clock> {
        source.channel()?.with(|io| {
            let before = now();
            send(io, b"TREE", &[])?;
            expect(io, b"TREE")?;
            let theirs = i64::from_be_bytes(wire::read(io)?);
            let after = now();
            // Allow for the reply's travel time and coarse clocks. A change at
            // the source then seems later than it was, never earlier.
            let offset = theirs.saturating_sub(before / 2 + after / 2);
            let margin = (after - before).max(0).saturating_add(1_000_000_000);
            Ok(if offset.abs() < SKEW {
                Clock::Offset(offset.saturating_sub(margin))
            } else {
                Clock::Unrelated
            })
        })
    }

    pub(in crate::sync) fn start(
        source: &'a Source,
        destination: &Root,
        req: &'a Request,
        rules: Rules,
    ) -> io::Result<Self> {
        let top = Slot::new(Path::new(""), None, Some(&destination.initial));
        source.channel()?.with(|io| send(io, b"MORE", &[]))?;
        Ok(Self {
            source,
            names: Included::new(req),
            rules,
            comparator: Comparator::default(),
            shared: HashMap::from([(PathBuf::new(), Arc::new(top))]),
            frames: VecDeque::new(),
            more: true,
        })
    }

    pub(in crate::sync) fn finish(self) -> io::Result<()> {
        if self.more {
            return Err(invalid());
        }
        self.source.channel()?.with(|io| {
            send(io, b"TEND", &[])?;
            expect(io, b"OKAY")
        })
    }

    /// The planner skips folders below a conflict. Everything else arrives in
    /// the order that it asks.
    pub(in crate::sync) fn take(
        &mut self,
        path: &Path,
        shared: bool,
        ahead: &Ahead<'_>,
    ) -> io::Result<Pair> {
        loop {
            while let Some(frame) = self.frames.pop_front() {
                if frame.path.as_os_str() == path.as_os_str() {
                    // Never mistake a folder that was not read for an empty one.
                    if frame.pair.is_ok() && frame.shared != shared {
                        return Err(invalid());
                    }
                    return frame.pair;
                }
            }
            if !self.more {
                return Err(invalid());
            }
            self.fetch(ahead)?;
        }
    }

    /// Read what the planner skipped at the end of the stream.
    pub(in crate::sync) fn drain(&mut self, ahead: &Ahead<'_>) -> io::Result<()> {
        while self.more {
            self.frames.clear();
            self.fetch(ahead)?;
        }
        Ok(())
    }

    fn fetch(&mut self, ahead: &Ahead<'_>) -> io::Result<()> {
        let cancel = ahead.cancel;
        let device = self.source.initial().dev;
        let mut frames = Vec::new();
        self.more = self.source.channel()?.with(|io| loop {
            cancel.check()?;
            let status = match wire::read::<1>(io)?[0] {
                0 => return flag(io),
                status @ LISTED..=EVICTED => status,
                other => return Err(unexpected(other, io)),
            };
            let path = path(io)?;
            let mut pair = Pair::default();
            let pair = match status {
                LISTED => {
                    loop {
                        let rows = count(io)?;
                        if rows == 0 {
                            break;
                        }
                        for _ in 0..rows {
                            let name = super::path(io)?.into_os_string();
                            scan::check_name(&name)?;
                            if pair.left.last_name().is_some_and(|last| last >= &name) {
                                return Err(invalid());
                            }
                            let stamp = get_stamp(io, device)?;
                            pair.left.push(name, stamp, &tempfile::tempfile, cancel)?;
                        }
                    }
                    pair.left.finish(&tempfile::tempfile, cancel)?;
                    Ok(pair)
                }
                GONE => Err(io::ErrorKind::NotFound.into()),
                DENIED => Err(io::ErrorKind::PermissionDenied.into()),
                EVICTED => Err(io::Error::from_raw_os_error(libc::EDEADLK)),
                _ => return Err(invalid()),
            };
            frames.push(Frame {
                path,
                shared: false,
                pair,
            });
        })?;
        let mut open = Vec::new();
        for (index, frame) in frames.iter_mut().enumerate() {
            cancel.check()?;
            let slot = self.shared.remove(&frame.path);
            let Ok(pair) = &mut frame.pair else {
                continue;
            };
            let names = self.rules.names;
            let Some(slot) = slot else {
                // Even a new folder needs names that its disk can tell apart.
                if let Err(e) = pair.left.pair_names(&mut pair.right, names, cancel) {
                    frame.pair = Err(e);
                }
                continue;
            };
            frame.shared = true;
            let own = ahead.take(&slot, &mut self.comparator).and_then(|own| {
                pair.right = own.right;
                pair.left.pair_names(&mut pair.right, names, cancel)
            });
            match own {
                Ok(()) => self.match_up(index, &frame.path, pair, ahead, &mut open),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => frame.pair = Err(e),
            }
        }
        while !open.is_empty() {
            open = self.ask(open, &mut frames, ahead)?;
        }
        if self.more {
            self.source.channel()?.with(|io| send(io, b"MORE", &[]))?;
        }
        self.frames.extend(frames);
        Ok(())
    }

    fn match_up(
        &mut self,
        index: usize,
        path: &Path,
        pair: &Pair,
        ahead: &Ahead<'_>,
        open: &mut Vec<Open>,
    ) {
        let mut slots = Vec::new();
        let mut share = |name: &OsString, s: &Stamp, d: &Stamp| {
            if descends(s) && d.kind == Kind::Dir && self.names.enters(path, name) {
                let path = path.join(name);
                let slot = Arc::new(Slot::new(&path, None, Some(d)));
                self.shared.insert(path, slot.clone());
                slots.push(slot);
            }
        };
        let (Some(left), Some(right)) = (pair.left.memory(), pair.right.memory()) else {
            // The planner compares the files in a folder this large by itself.
            let own: HashMap<_, _> = pair.right.folders().map(|(n, d)| (n, d)).collect();
            for (name, s) in pair.left.folders() {
                if let Some(d) = own.get(name) {
                    share(name, s, d);
                }
            }
            return;
        };
        let mut right = right.iter().peekable();
        for (name, s) in left {
            while right.next_if(|(n, _)| n < name).is_some() {}
            let Some((_, d)) = right.next_if(|(n, _)| n == name) else {
                continue;
            };
            if !self.names.enters(path, name) {
                continue;
            }
            share(name, s, d);
            if !self.rules.needs_open(s, d) {
                continue;
            }
            let last = rounds(s.size).count() as u8 - 1;
            let settled = match s.kind {
                Kind::File if s.size == 0 => Reason::Empty,
                Kind::File => Reason::QuickMatch,
                _ => Reason::Directory,
            };
            let content = s.kind == Kind::File && !self.rules.data_match(s, d);
            let details = self.rules.needs_details(s, d);
            open.push(Open {
                frame: index,
                name: name.clone(),
                question: Question {
                    path: path.join(name),
                    size: s.size,
                    // Edits often show at the start of a large file.
                    rounds: match content {
                        false => DETAILS,
                        true if last > 0 => (1 << last) - 1,
                        true => 1 << last | if details { DETAILS } else { 0 },
                    },
                },
                settled,
                details,
                read: 0,
            });
        }
        if ahead.roomy() {
            slots.reverse();
            ahead.request(slots);
        }
    }

    /// Ask both sides, record what that decides, and return the rest.
    fn ask(
        &mut self,
        open: Vec<Open>,
        frames: &mut [Frame],
        ahead: &Ahead<'_>,
    ) -> io::Result<Vec<Open>> {
        let mut data = (open.len() as u32).to_be_bytes().to_vec();
        for item in &open {
            put_path(&mut data, &item.question.path)?;
            data.extend_from_slice(&item.question.size.to_be_bytes());
            data.push(item.question.rounds);
        }
        let (asked, mut open): (Vec<_>, Vec<_>) = open
            .into_iter()
            .map(|item| {
                let rest = (item.frame, item.name, item.settled, item.details, item.read);
                (item.question, rest)
            })
            .unzip();
        let (own, theirs) = self.source.channel()?.with(|io| {
            send(io, b"ASKS", &data)?;
            let own = digests(&ahead.destination.fd, &asked, ahead.cancel)?;
            let mut theirs = Vec::with_capacity(asked.len());
            for ask in &asked {
                theirs.push(match wire::read::<1>(io)?[0] {
                    0 => None,
                    1 => Some(
                        (0..ask.rounds.count_ones())
                            .map(|_| Ok(u128::from_be_bytes(wire::read(io)?)))
                            .collect::<io::Result<Vec<_>>>()?,
                    ),
                    other => return Err(unexpected(other, io)),
                });
            }
            Ok((own, theirs))
        })?;
        let mut again = Vec::new();
        let sides = own.into_iter().zip(theirs);
        for ((mut question, rest), (own, theirs)) in
            asked.into_iter().zip(open.drain(..)).zip(sides)
        {
            let (frame, name, settled, details, mut read) = rest;
            let content = question.rounds & !DETAILS;
            let last = rounds(question.size).count() as u8 - 1;
            let mut result = Comparison {
                decision: if content == 0 {
                    settled
                } else {
                    Reason::ContentMismatch
                },
                bytes_per_side: read,
                metadata_changed: true,
            };
            if let (Some(own), Some(theirs)) = (own, theirs) {
                let mut pairs = own.iter().zip(&theirs);
                let mut mismatch = None;
                for (i, (range, reason)) in rounds(question.size).enumerate() {
                    if content & 1 << i != 0 {
                        read += range.end - range.start;
                        let same = pairs.next().is_some_and(|(a, b)| a == b);
                        mismatch = mismatch.or((!same).then_some(reason));
                    }
                }
                if mismatch.is_none() && content != 0 && content & 1 << last == 0 {
                    question.rounds = 1 << last | if details { DETAILS } else { 0 };
                    again.push(Open {
                        frame,
                        name,
                        question,
                        settled,
                        details,
                        read,
                    });
                    continue;
                }
                result.bytes_per_side = read;
                if content != 0 {
                    result.decision = mismatch.unwrap_or(Reason::ContentEqual);
                }
                result.metadata_changed = pairs.next().is_some_and(|(a, b)| a != b);
            }
            if let Ok(pair) = &mut frames[frame].pair {
                pair.evidence.insert(name, result);
            }
        }
        Ok(again)
    }
}
