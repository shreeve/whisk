//! Read many folder pairs at once, while the planner joins them in order.
//!
//! The planner asks for the folders it will reach next. Workers list both
//! sides and settle whatever needs an open file, so the join rarely needs I/O.
//! Anything that changes meanwhile is taken as it was found.
use super::compare::{Comparator, Comparison};
use super::plan::{compare_pair, details_differ, Rules};
use super::scan::{self, Kind, Listing, Root, Siblings, Stamp};
use crate::job::Cancellation;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{Scope, ScopedJoinHandle};

/// Folders requested beyond the current one.
pub(super) const WINDOW: usize = 64;
/// Above this many entries waiting for the join, request one folder at a time.
const HELD: usize = 256 * 1024;
/// With more files to open than this, leave a folder's reads to the planner,
/// which shares them out.
const WIDE: usize = 256;

/// One folder's listings at the source (left) and destination (right), with
/// the comparisons already made.
#[derive(Default)]
pub(super) struct Pair {
    pub(super) left: Siblings,
    pub(super) right: Siblings,
    pub(super) evidence: HashMap<OsString, Comparison>,
    /// Some files still need to be opened and compared.
    pub(super) deferred: bool,
}

enum State {
    Waiting,
    Running,
    Done(Box<io::Result<Pair>>),
    Taken,
}

/// A folder to read, and then the result.
pub(super) struct Slot {
    path: PathBuf,
    source: Option<Stamp>,
    destination: Option<Stamp>,
    state: Mutex<State>,
    done: Condvar,
}

impl Slot {
    pub(super) fn new(path: &Path, source: Option<&Stamp>, destination: Option<&Stamp>) -> Self {
        Self {
            path: path.to_owned(),
            source: source.cloned(),
            destination: destination.cloned(),
            state: Mutex::new(State::Waiting),
            done: Condvar::new(),
        }
    }
}

#[derive(Default)]
struct Queue {
    slots: Vec<Arc<Slot>>,
    closed: bool,
}

pub(super) struct Ahead<'a> {
    pub(super) source: &'a Root,
    pub(super) destination: &'a Root,
    pub(super) cancel: &'a Cancellation,
    pub(super) rules: Rules,
    queue: Mutex<Queue>,
    work: Condvar,
    held: AtomicUsize,
    large: Arc<Mutex<()>>,
}

/// Wakes idle workers so they can finish, including after an early return.
struct Close<'a, 'b>(&'a Ahead<'b>);

impl Drop for Close<'_, '_> {
    fn drop(&mut self) {
        let mut queue = self.0.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.closed = true;
        queue.slots.clear();
        self.0.work.notify_all();
    }
}

impl<'a> Ahead<'a> {
    pub(super) fn new(
        source: &'a Root,
        destination: &'a Root,
        cancel: &'a Cancellation,
        rules: Rules,
    ) -> Self {
        Self {
            source,
            destination,
            cancel,
            rules,
            queue: Mutex::default(),
            work: Condvar::new(),
            held: AtomicUsize::new(0),
            large: Arc::default(),
        }
    }

    /// Run the planner beside the workers, and always join them.
    pub(super) fn run<T>(&self, plan: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        std::thread::scope(|scope| {
            // The planner reads a folder itself when no worker has started it.
            let workers: Vec<_> = (1..super::threads())
                .map_while(|_| self.spawn(scope).ok())
                .collect();
            let result = {
                let _close = Close(self);
                plan()
            };
            for worker in workers {
                let joined = worker.join();
                if joined.is_err() && result.is_ok() {
                    return Err(io::Error::other("folder reader panicked"));
                }
            }
            result
        })
    }

    fn spawn<'s>(&'s self, scope: &'s Scope<'s, '_>) -> io::Result<ScopedJoinHandle<'s, ()>> {
        std::thread::Builder::new().spawn_scoped(scope, move || {
            #[cfg(target_os = "macos")]
            let Ok(_policy) = scan::inhibit_hydration() else {
                return;
            };
            let mut comparator = Comparator::worker(&self.large);
            loop {
                let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                let slot = loop {
                    if let Some(slot) = queue.slots.pop() {
                        break slot;
                    }
                    if queue.closed {
                        return;
                    }
                    queue = self.work.wait(queue).unwrap_or_else(|e| e.into_inner());
                };
                drop(queue);
                self.fill(&slot, &mut comparator);
            }
        })
    }

    pub(super) fn roomy(&self) -> bool {
        self.held.load(Relaxed) < HELD
    }

    /// The last slot is the next one the planner needs.
    pub(super) fn request(&self, slots: Vec<Arc<Slot>>) {
        if !slots.is_empty() {
            let many = slots.len() > 1;
            self.queue.lock().unwrap().slots.extend(slots);
            if many {
                self.work.notify_all();
            } else {
                self.work.notify_one();
            }
        }
    }

    pub(super) fn take(&self, slot: &Slot, comparator: &mut Comparator) -> io::Result<Pair> {
        self.fill(slot, comparator);
        let mut state = slot.state.lock().unwrap();
        while !matches!(*state, State::Done(_)) {
            state = slot.done.wait(state).unwrap();
        }
        let State::Done(result) = std::mem::replace(&mut *state, State::Taken) else {
            unreachable!("the loop above ends with a result");
        };
        let result = *result;
        if let Ok(pair) = &result {
            self.held
                .fetch_sub(pair.left.len() + pair.right.len(), Relaxed);
        }
        result
    }

    fn fill(&self, slot: &Slot, comparator: &mut Comparator) {
        {
            let mut state = slot.state.lock().unwrap();
            if !matches!(*state, State::Waiting) {
                return;
            }
            *state = State::Running;
        }
        // Never leave the planner waiting for a worker that panicked.
        let read = std::panic::AssertUnwindSafe(|| self.read(slot, comparator));
        let result = std::panic::catch_unwind(read)
            .unwrap_or_else(|_| Err(io::Error::other("folder reader panicked")));
        if let Ok(pair) = &result {
            self.held
                .fetch_add(pair.left.len() + pair.right.len(), Relaxed);
        }
        *slot.state.lock().unwrap() = State::Done(Box::new(result));
        slot.done.notify_all();
    }

    fn list(&self, root: &Root, path: &Path, stamp: Option<&Stamp>) -> io::Result<Listing> {
        let stamp = stamp.ok_or(io::ErrorKind::InvalidInput)?;
        root.list_now(path, stamp, self.cancel, &tempfile::tempfile)
    }

    fn read(&self, slot: &Slot, comparator: &mut Comparator) -> io::Result<Pair> {
        self.cancel.check()?;
        let path = &slot.path;
        let left = || self.list(self.source, path, slot.source.as_ref());
        let right = || self.list(self.destination, path, slot.destination.as_ref());
        let (left, mut right) = match (&slot.source, &slot.destination) {
            (Some(_), None) => (Some(left()?), None),
            (None, _) => (None, Some(right()?)),
            // A wide folder is worth another thread. APFS reports 32 bytes per entry.
            (Some(s), Some(_)) if s.size > 32 * 4096 => std::thread::scope(|scope| {
                let other = scope.spawn(|| {
                    #[cfg(target_os = "macos")]
                    let _policy = scan::inhibit_hydration()?;
                    right()
                });
                let left = left();
                let right = other
                    .join()
                    .unwrap_or_else(|_| Err(io::Error::other("folder reader panicked")));
                io::Result::Ok((Some(left?), Some(right?)))
            })?,
            _ => (Some(left()?), Some(right()?)),
        };
        let mut pair = Pair::default();
        // Without a destination listing, this still finds source names that
        // would clash on the destination disk.
        if let Some(a) = &left {
            let other = right.as_mut().map_or(&mut pair.right, |r| &mut r.entries);
            a.entries.pair_names(other, self.rules.names, self.cancel)?;
        }
        if let (Some(a), Some(b)) = (&left, &right) {
            // At the top, unselected neighbors must not be opened.
            match (a.entries.memory(), b.entries.memory()) {
                (Some(x), Some(y)) if !path.as_os_str().is_empty() => {
                    self.settle((&a.dir, &b.dir), (x, y), comparator, &mut pair)?;
                }
                _ => pair.deferred = true,
            }
        }
        let entries = |side: Option<Listing>| side.map(|l| l.entries).unwrap_or_default();
        pair.left = entries(left);
        if right.is_some() {
            pair.right = entries(right);
        }
        Ok(pair)
    }

    fn settle(
        &self,
        dirs: (&File, &File),
        (left, right): (&scan::Entries, &scan::Entries),
        comparator: &mut Comparator,
        pair: &mut Pair,
    ) -> io::Result<()> {
        let mut right = right.iter().peekable();
        let mut queue = Vec::new();
        for (name, s) in left {
            while right.next_if(|(n, _)| n < name).is_some() {}
            let Some((_, d)) = right.next_if(|(n, _)| n == name) else {
                continue;
            };
            if self.rules.needs_open(s, d) {
                queue.push((name, s, d));
            }
        }
        if queue.len() > WIDE {
            pair.deferred = true;
            return Ok(());
        }
        for (name, s, d) in queue {
            self.cancel.check()?;
            let result = if s.kind == Kind::File {
                let read = !self.rules.data_match(s, d);
                if read && Comparator::defer(&self.large, s.size)? {
                    pair.deferred = true;
                    continue;
                }
                compare_pair(
                    dirs,
                    name,
                    s,
                    d,
                    read.then_some(&mut *comparator),
                    self.rules,
                    self.cancel,
                )?
            } else {
                Comparison {
                    decision: super::Reason::Directory,
                    bytes_per_side: 0,
                    metadata_changed: details_differ(dirs, name, s, d),
                }
            };
            pair.evidence.insert(name.clone(), result);
        }
        Ok(())
    }
}
