use super::ahead::{self, Ahead, Pair, Slot};
use super::compare::{Comparator, Comparison};
use super::remote::{Far, Source};
use super::scan::{self, Entries, Kind, Listing, Root, Siblings, Stamp};
use super::{
    store::Store, Action, Cancellation, Mode, Reason, Record, Request, Review, Row, Scope,
};
use crate::job::Progress;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::thread;

struct Directory {
    path: PathBuf,
    matched_row: Option<usize>,
    source: Option<Stamp>,
    destination: Option<Stamp>,
    slot: Option<Arc<Slot>>,
}

struct Reader {
    jobs: mpsc::SyncSender<(PathBuf, Stamp)>,
    results: mpsc::Receiver<io::Result<Listing>>,
}

struct Readers<'scope, 'env> {
    scope: &'scope thread::Scope<'scope, 'env>,
    workers: super::Workers<'scope>,
}

// The planner owns the request and reply channels. Drop both ends on its
// side before joining, including when a later reader cannot start.
fn with_readers<'env>(
    plan: impl for<'scope> FnOnce(&mut Readers<'scope, 'env>) -> io::Result<()>,
) -> io::Result<()> {
    thread::scope(|scope| {
        let mut readers = Readers {
            scope,
            workers: super::Workers::new("directory reader panicked"),
        };
        plan(&mut readers).and(readers.workers.join())
    })
}

impl<'scope, 'env> Readers<'scope, 'env> {
    fn start(
        &mut self,
        root: &'scope Root,
        cancel: &'scope Cancellation,
        scratch: &'scope (dyn Fn() -> io::Result<File> + Sync),
    ) -> io::Result<Reader> {
        self.spawn(move |input, output| {
            #[cfg(target_os = "macos")]
            let _policy = match scan::inhibit_hydration() {
                Ok(policy) => policy,
                Err(e) => {
                    let _ = output.send(Err(e));
                    return;
                }
            };
            for (path, expected) in input {
                if output
                    .send(root.list_sorted(&path, &expected, cancel, scratch))
                    .is_err()
                {
                    break;
                }
            }
        })
    }

    fn spawn(
        &mut self,
        run: impl FnOnce(mpsc::Receiver<(PathBuf, Stamp)>, mpsc::SyncSender<io::Result<Listing>>)
            + Send
            + 'scope,
    ) -> io::Result<Reader> {
        let (jobs, input) = mpsc::sync_channel::<(PathBuf, Stamp)>(1);
        let (output, results) = mpsc::sync_channel(1);
        let worker = thread::Builder::new().spawn_scoped(self.scope, move || {
            run(input, output);
            Ok(())
        })?;
        self.workers.handles.push(worker);
        Ok(Reader { jobs, results })
    }
}

#[test]
fn directory_reader_failure_cannot_escape_review() {
    for caller_failed in [false, true] {
        let error = with_readers(|readers| {
            let _waiting = readers.spawn(|input, _| assert!(input.recv().is_err()))?;
            let _failed = readers.spawn(|_, _| panic!("listing failed"))?;
            if caller_failed {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            Ok(())
        })
        .unwrap_err();
        if caller_failed {
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        } else {
            assert_eq!(error.to_string(), "directory reader panicked");
        }
    }
}

impl Reader {
    fn submit(&self, path: &Path, stamp: &Stamp) -> io::Result<()> {
        self.jobs
            .send((path.to_owned(), stamp.clone()))
            .map_err(|_| io::Error::other("directory reader unavailable"))
    }

    fn receive(&self) -> io::Result<Listing> {
        self.results
            .recv()
            .map_err(|_| io::Error::other("directory reader stopped"))?
    }
}

struct Planner<'a> {
    request: &'a Request,
    cancel: &'a Cancellation,
    last_report: std::time::Instant,
    selected: Option<BTreeSet<&'a OsStr>>,
    excluded: HashSet<&'a OsStr>,
    /// The source streams its listings from another computer.
    far: bool,
    clock: Clock,
    comparator: Comparator,
    comparisons: HashMap<OsString, Comparison>,
    pending: Vec<Directory>,
    // Only destination-only directories in Mirror can need protection
    // propagated back from a descendant discovered in a later listing.
    removable: HashMap<PathBuf, usize>,
    // An existing group must map one-to-one. Every alias must authorize
    // the same operation before an exchange or an inode-wide metadata edit.
    source_groups: HashMap<(u64, u64), Option<(u64, u64)>>,
    destination_groups: HashMap<(u64, u64), (u64, u64)>,
    link_changes: HashMap<(u64, u64), LinkChanges>,
    review: Review,
}

struct LinkChanges {
    links: u64,
    action: Action,
    rows: Vec<(usize, u64)>,
}

fn literal(name: &OsStr) -> io::Result<&OsStr> {
    if name.as_bytes().contains(&0) || Path::new(name).file_name() != Some(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected one literal basename",
        ));
    }
    Ok(name)
}

pub(super) fn precise_times(dir: &File) -> bool {
    // Unknown volumes still get full comparisons, including network mounts
    // and filesystems which round mtimes to whole seconds.
    let Ok(fs) = rustix::fs::fstatfs(dir) else {
        return false;
    };
    #[cfg(target_os = "macos")]
    {
        fs.f_fstypename
            .iter()
            .take(5)
            .map(|&c| c as u8)
            .eq(*b"apfs\0")
    }
    #[cfg(target_os = "linux")]
    {
        // ext2/3/4 share a magic number; precision varies by inode format.
        matches!(fs.f_type as u32, 0x9123_683e | 0x5846_5342 | 0x0102_1994) // Btrfs, XFS, tmpfs
    }
}

pub(super) fn build(request: &Request, cancel: &Cancellation) -> io::Result<Review> {
    cancel.check()?;
    #[cfg(target_os = "macos")]
    let _policy = scan::inhibit_hydration()?;
    build_from(request, cancel, Source::Local(Root::open(&request.source)?))
}

pub(super) fn build_from(
    request: &Request,
    cancel: &Cancellation,
    source: Source,
) -> io::Result<Review> {
    cancel.check()?;
    let destination = Root::open(&request.destination)?;
    source.check_pair(&destination)?;
    let stream = request.stream_name()?;
    let mut planner = Planner::new(request, cancel, &source, &destination)?;
    planner.review.summary.quick_mode_available =
        source.precise() && precise_times(&destination.fd);
    planner.pending.push(Directory {
        path: PathBuf::new(),
        matched_row: None,
        source: Some(source.initial().clone()),
        destination: Some(destination.initial.clone()),
        slot: None,
    });

    let scratch = || source.scratch(&destination);
    if let Ok(local) = source.local() {
        let rules = planner.rules();
        let ahead = Ahead::new(local, &destination, cancel, rules, &scratch);
        ahead.run(|| planner.walk(&ahead, None, &source, stream))?;
    } else if !request.verify_content && stream.is_none() {
        planner.far = true;
        planner.clock = Far::open(&source)?;
        let rules = planner.rules();
        let mut far = Far::start(&source, &destination, request, rules)?;
        let ahead = Ahead::new(&destination, &destination, cancel, rules, &scratch);
        ahead.run(|| {
            planner.walk(&ahead, Some(&mut far), &source, stream)?;
            far.drain(&ahead)
        })?;
        far.finish()?;
    } else {
        // Keep the peer connection on this thread. While the source lists
        // remotely, a local worker can already list the destination.
        with_readers(|readers| {
            let worker = readers.start(&destination, cancel, &scratch)?;
            while let Some(directory) = planner.next(stream)? {
                let path = &directory.path;
                if let Some(d) = &directory.destination {
                    worker.submit(path, d)?;
                }
                let left = directory
                    .source
                    .as_ref()
                    .map(|s| source.list(path, s, cancel, &destination))
                    .transpose()?
                    .unwrap_or_default();
                let right = directory
                    .destination
                    .as_ref()
                    .map(|_| worker.receive())
                    .transpose()?;
                let listed = directory.source.is_some();
                planner.join(directory, left, split(right), &source, &destination)?;
                if listed {
                    source.end_list()?;
                }
            }
            Ok(())
        })?;
    }
    planner.report(&source)?;
    for group in planner.link_changes.into_values() {
        if group.rows.len() as u64 != group.links {
            for (row, bytes) in group.rows {
                planner.review.records.block_link_change(row);
                planner.review.summary.conflicts += 1;
                planner.review.summary.bytes_to_copy -= bytes;
            }
        }
    }
    planner.review.records.finish()?;
    // Local folders may change meanwhile. Only the roots must be the same ones.
    match source.local() {
        Err(_) if !planner.far => {
            source.revalidate()?;
            destination.revalidate()?;
        }
        _ => {
            source.check_identity()?;
            destination.check_identity()?;
        }
    }
    cancel.check()?;
    Ok(planner.review)
}

fn changes_parent(action: Action, source: Option<&Stamp>) -> bool {
    matches!(action, Action::Add | Action::Replace | Action::Delete)
        || (action == Action::Metadata && source.is_some_and(|s| s.kind == Kind::Link))
}

struct SelectedLinks {
    destination: Option<(u64, u64)>,
    action: Action,
    count: u64,
    split: bool,
}

// Both the receiver and a push controller derive the same omissions from
// the original rows. An unseen hard link could be inside a blocked subtree.
pub(super) struct Reduction {
    groups: HashMap<(u64, u64), SelectedLinks>,
    hidden_subtree: bool,
    pub(super) summary: super::Summary,
}

impl Reduction {
    pub(super) fn new(original: &super::Summary) -> Self {
        Self {
            groups: HashMap::new(),
            hidden_subtree: false,
            summary: super::Summary {
                empty_source: true,
                quick_mode_available: original.quick_mode_available,
                ..Default::default()
            },
        }
    }

    pub(super) fn observe(&mut self, item: &Record) {
        let Some(s) = &item.source else { return };
        let action = item.row.action;
        if s.kind == Kind::Dir && matches!(action, Action::Conflict | Action::Protect) {
            self.hidden_subtree = true;
        }
        if s.kind == Kind::File && s.links > 1 {
            let destination = item.destination.as_ref().map(|d| (d.dev, d.ino));
            let group = self.groups.entry((s.dev, s.ino)).or_insert(SelectedLinks {
                destination,
                action,
                count: 0,
                split: false,
            });
            group.count += 1;
            group.split |= group.destination != destination || group.action != action;
        }
    }

    pub(super) fn reduce(&mut self, item: &mut Record) -> io::Result<()> {
        let alias = item
            .source
            .as_ref()
            .filter(|s| s.kind == Kind::File && s.links > 1)
            .is_some_and(|s| {
                let group = &self.groups[&(s.dev, s.ino)];
                // Unselected source names grant no authority. If the walk
                // stopped at a protected directory, a missing alias might
                // belong to that subtree. Never split a selected group.
                group.split
                    || group.count > s.links
                    || (self.hidden_subtree && group.count != s.links)
                    || item
                        .destination
                        .as_ref()
                        .is_some_and(|d| d.links != group.count)
            });
        let row = &mut item.row;
        let totals = &mut self.summary;
        if row.action == Action::Conflict || (alias && row.action != Action::Protect) {
            row.reason = if row.action == Action::Conflict {
                Reason::SkippedConflict
            } else {
                Reason::ConflictAlias
            };
            row.action = Action::Protect;
            row.bytes_to_copy = 0;
            totals.skipped += 1;
            totals.skipped_conflicts += 1;
        }
        if row.path.parent() == Some(Path::new("")) && row.action.source_witness() {
            totals.empty_source = false;
        }
        totals.bytes_to_copy = checked_sum(totals.bytes_to_copy, row.bytes_to_copy)?;
        totals.bytes_read_per_side =
            checked_sum(totals.bytes_read_per_side, row.bytes_read_per_side)?;
        totals.deletions += usize::from(row.action == Action::Delete);
        totals.quick_matches += usize::from(row.reason == Reason::QuickMatch);
        totals.skipped += usize::from(row.reason == Reason::Special && item.source.is_some());
        Ok(())
    }
}

impl Review {
    /// Consume a blocked review and return a fresh preview only. The receiver
    /// must reproduce every decision and identity before reducing authority.
    pub fn skip_conflicts(self, current: &Request, conflicts: usize) -> io::Result<Self> {
        self.current(current)?;
        if conflicts == 0 || conflicts != self.summary.conflicts {
            return Err(io::Error::other("conflict count does not match the review"));
        }
        #[cfg(target_os = "macos")]
        let _policy = scan::inhibit_hydration()?;
        self.source.revalidate()?;
        self.destination.revalidate()?;
        let mut fresh = build_from(current, &self.cancel, self.source.pin()?)?;
        let stale = || io::Error::other("folders changed; preview again");
        if fresh.destination.initial != self.destination.initial
            || fresh.len() != self.len()
            || fresh.summary.conflicts != conflicts
        {
            return Err(stale());
        }
        let mut reduction = Reduction::new(&fresh.summary);
        for (old, live) in super::records(&self.records).zip(super::records(&fresh.records)) {
            self.cancel.check()?;
            let item = live?;
            if old? != item {
                return Err(stale());
            }
            reduction.observe(&item);
        }
        drop(self);
        let mut reduced = Store::new();
        let mut restore = HashMap::new();
        for item in super::records(&fresh.records) {
            fresh.cancel.check()?;
            let mut item = item?;
            reduction.reduce(&mut item)?;
            let row = &mut item.row;
            // Restore a matched parent's timestamp only if a surviving child
            // still changes its directory entry. Keep real metadata changes.
            if fresh.records.restores_directory(reduced.len(), row) {
                row.action = Action::Skip;
                restore.insert(row.path.clone(), reduced.len());
            } else if changes_parent(row.action, item.source.as_ref()) {
                if let Some(index) = restore.remove(row.path.parent().unwrap()) {
                    reduced.restore_directory(index);
                }
            }
            reduced.push(item, || fresh.source.scratch(&fresh.destination))?;
        }
        reduced.finish()?;
        fresh.summary = reduction.summary;
        fresh.records = reduced;
        fresh.source.revalidate()?;
        fresh.destination.revalidate()?;
        fresh.cancel.check()?;
        Ok(fresh)
    }
}

/// How one matched pair is judged from its listings alone.
#[derive(Clone, Copy)]
pub(super) struct Rules {
    quick: bool,
    copy: bool,
    clock: Clock,
}

/// How change times at the source relate to those at the destination.
#[derive(Clone, Copy)]
pub(super) enum Clock {
    /// Nanoseconds to take from the source's time, with any uncertainty.
    Offset(i64),
    Unrelated,
}

impl Clock {
    fn earlier(self, source: (i64, i64), destination: (i64, i64)) -> bool {
        let nanos = |t: (i64, i64)| i128::from(t.0) * 1_000_000_000 + i128::from(t.1);
        match self {
            // The margin of an offset always counts against trusting a copy.
            Self::Offset(0) => source < destination,
            Self::Offset(offset) => nanos(source) - i128::from(offset) < nanos(destination),
            Self::Unrelated => false,
        }
    }
}

impl Rules {
    /// For listing one side only.
    pub(super) fn none() -> Self {
        Self {
            quick: false,
            copy: true,
            clock: Clock::Unrelated,
        }
    }

    /// Whether tags, permissions, or flags could still differ.
    pub(super) fn needs_details(self, s: &Stamp, d: &Stamp) -> bool {
        s.mode == d.mode && s.mtime == d.mtime && !self.details_match(s, d)
    }

    fn quick_match(self, s: &Stamp, d: &Stamp) -> bool {
        self.quick && s.mtime == d.mtime
    }

    pub(super) fn data_match(self, s: &Stamp, d: &Stamp) -> bool {
        s.size == 0 || self.quick_match(s, d)
    }

    /// Quick Mode trusts tags and permissions on a copy that is newer than
    /// the last change of any kind to its original. Edited tags change ctime.
    fn details_match(self, s: &Stamp, d: &Stamp) -> bool {
        s.plain && d.plain || (self.quick && self.clock.earlier(s.ctime, d.ctime))
    }

    pub(super) fn needs_open(self, s: &Stamp, d: &Stamp) -> bool {
        if self.copy || s.kind != d.kind || s.kind.skipped().is_some() || s.target != d.target {
            return false;
        }
        let details = self.needs_details(s, d);
        if s.kind != Kind::File {
            return details;
        }
        s.can_pair_file(d)
            && s.size == d.size
            && (s.mode | d.mode) & 0o6000 == 0
            && (details || !self.data_match(s, d))
    }
}

impl<'a> Planner<'a> {
    fn rules(&self) -> Rules {
        Rules {
            quick: self.request.quick_mode && self.review.summary.quick_mode_available,
            copy: self.request.mode == Mode::Copy,
            clock: self.clock,
        }
    }

    fn next(&mut self, stream: Option<&OsStr>) -> io::Result<Option<Directory>> {
        self.cancel.check()?;
        let Some(directory) = self.pending.pop() else {
            return Ok(None);
        };
        if stream == Some(directory.path.as_os_str())
            && directory.destination.is_none()
            && directory
                .source
                .as_ref()
                .is_some_and(|s| s.mode & 0o200 != 0)
            && self.review.len() == 1
            && self.pending.is_empty()
        {
            self.review.summary.streaming = true;
            return Ok(None);
        }
        Ok(Some(directory))
    }

    /// Join local folders in order while workers read the ones that follow.
    fn walk(
        &mut self,
        ahead: &Ahead<'_>,
        mut far: Option<&mut Far<'_>>,
        source: &Source,
        stream: Option<&OsStr>,
    ) -> io::Result<()> {
        // Anything that needs an exact snapshot still stops at the first error.
        let exact = self.request.verify_content || (self.request.mode == Mode::Copy && !self.far);
        let mut comparator = Comparator::default();
        while let Some(mut directory) = self.next(stream)? {
            self.cancel.reading(Some(&directory.path));
            let taken = match &mut far {
                Some(far) if directory.source.is_some() => far.take(&directory.path, ahead),
                _ => {
                    let slot = directory
                        .slot
                        .take()
                        .unwrap_or_else(|| Arc::new(request_slot(&directory)));
                    ahead.take(&slot, &mut comparator)
                }
            };
            let pair = match taken {
                Err(e)
                    if !exact
                        && !directory.path.as_os_str().is_empty()
                        && e.kind() == io::ErrorKind::NotFound =>
                {
                    continue
                }
                Err(e)
                    if !exact
                        && !directory.path.as_os_str().is_empty()
                        && e.kind() == io::ErrorKind::PermissionDenied =>
                {
                    self.review.summary.skipped += 1;
                    self.review.unread.push(crate::Skipped {
                        path: directory.path,
                        kind: crate::Skipped::DENIED,
                    });
                    continue;
                }
                result => result.map_err(|e| {
                    io::Error::new(e.kind(), format!("{}: {e}", directory.path.display()))
                })?,
            };
            let Pair {
                left,
                right,
                evidence,
                deferred,
            } = pair;
            // The join needs the folders themselves only for leftover reads
            // and for name checks that depend on the destination's own rules.
            let open = deferred
                || self.request.mode == Mode::Mirror
                    && (cfg!(target_os = "linux") || !self.excluded.is_empty());
            let reopen = |root: &Root, stamp: &Option<Stamp>| {
                stamp
                    .as_ref()
                    .filter(|_| open)
                    .map(|_| root.reopen(&directory.path))
                    .transpose()
            };
            let left = match far {
                Some(_) => (None, left),
                None => (reopen(ahead.source, &directory.source)?, left),
            };
            let right = (reopen(ahead.destination, &directory.destination)?, right);
            self.comparisons = evidence;
            self.join(directory, left, right, source, ahead.destination)?;
            self.comparisons.clear();
            let roomy = ahead.roomy();
            let mut slots: Vec<_> = self
                .pending
                .iter_mut()
                .rev()
                .take(if roomy { ahead::WINDOW } else { 1 })
                .filter(|d| d.slot.is_none() && (far.is_none() || d.source.is_none()))
                .map(|d| {
                    let slot = Arc::new(request_slot(d));
                    d.slot = Some(slot.clone());
                    slot
                })
                .collect();
            slots.reverse();
            ahead.request(slots);
        }
        self.cancel.reading(None);
        Ok(())
    }

    fn report(&self, source: &Source) -> io::Result<()> {
        let snapshot = Progress {
            entries: self.review.len(),
            ..Progress::default()
        };
        self.cancel.report(snapshot);
        source.report(snapshot)
    }

    fn new(
        request: &'a Request,
        cancel: &'a Cancellation,
        source: &Source,
        destination: &Root,
    ) -> io::Result<Self> {
        let excluded = request
            .excluded
            .iter()
            .map(|n| literal(n))
            .collect::<io::Result<HashSet<_>>>()?;
        let selected = match &request.scope {
            Scope::All => None,
            Scope::Selected(names) => {
                let mut set = BTreeSet::new();
                for name in names {
                    cancel.check()?;
                    let name = literal(name)?;
                    if excluded.contains(name) || !set.insert(name) {
                        return Err(io::Error::other("excluded or duplicate selection"));
                    }
                }
                if set.is_empty() {
                    return Err(io::Error::other(
                        "empty selection requires explicit whole-folder scope",
                    ));
                }
                Some(set)
            }
        };
        Ok(Self {
            request,
            cancel,
            last_report: std::time::Instant::now(),
            selected,
            excluded,
            far: false,
            clock: Clock::Offset(0),
            comparator: Comparator::default(),
            comparisons: HashMap::new(),
            pending: Vec::new(),
            removable: HashMap::new(),
            source_groups: HashMap::new(),
            destination_groups: HashMap::new(),
            link_changes: HashMap::new(),
            review: Review {
                records: Store::new(),
                summary: Default::default(),
                request: request.clone(),
                source: source.pin()?,
                destination: destination.pin()?,
                cancel: cancel.clone(),
                unread: Vec::new(),
            },
        })
    }

    fn join(
        &mut self,
        parent: Directory,
        left: (Option<File>, Siblings),
        right: (Option<File>, Siblings),
        source: &Source,
        destination: &Root,
    ) -> io::Result<()> {
        let top = parent.path.as_os_str().is_empty();
        let (src, a) = left;
        let (dst, b) = right;
        let start = self.pending.len();
        let mut found = 0;
        if top {
            self.review.summary.empty_source = true;
        }
        // An exclusion can protect a destination-only tree even when there
        // is no source entry to trigger a spelling check.
        let mut unmatched = if self.request.mode == Mode::Mirror && b.len() != 0 {
            self.excluded.clone()
        } else {
            HashSet::new()
        };
        let scratch = || source.scratch(destination);
        a.windows(b, self.cancel, &scratch, |mut a, mut b| {
            if !unmatched.is_empty() {
                for (name, _) in &b {
                    unmatched.remove(name.as_os_str());
                }
            }
            if top {
                if let Some(names) = &self.selected {
                    a.retain(|(n, _)| names.contains(n.as_os_str()));
                    b.retain(|(n, _)| names.contains(n.as_os_str()));
                    found += a.len();
                }
            }
            self.join_window(
                &parent,
                (src.as_ref(), a),
                (dst.as_ref(), b),
                source,
                &scratch,
            )
        })?;
        if let Some(dir) = &dst {
            for name in unmatched {
                self.cancel.check()?;
                scan::check_unmatched_name(dir, name)?;
            }
        }
        if top
            && self
                .selected
                .as_ref()
                .is_some_and(|names| found != names.len())
        {
            return Err(io::Error::other(
                "missing selected source; refresh the folder",
            ));
        }
        // Reverse once across all windows to keep the global traversal order.
        self.pending[start..].reverse();
        if source.is_remote() && !self.far {
            if let (Some(dir), Some(stamp)) = (dst, parent.destination) {
                scan::check_dir(&dir, &stamp)?;
            }
        }
        Ok(())
    }

    fn join_window(
        &mut self,
        parent: &Directory,
        (src, a): (Option<&File>, Entries),
        (dst, b): (Option<&File>, Entries),
        source: &Source,
        scratch: &dyn Fn() -> io::Result<File>,
    ) -> io::Result<()> {
        let remote =
            dst.filter(|_| source.is_remote() && !self.far && self.request.mode != Mode::Copy);
        let parallel = match (src, dst) {
            (Some(left), Some(right))
                if cfg!(target_os = "macos")
                    && self.review.summary.quick_mode_available
                    && self.request.mode != Mode::Copy
                    && a.len().min(b.len()) >= 64 =>
            {
                Some((left, right))
            }
            _ => None,
        };
        let mut a = a.into_iter();
        let mut b = b.into_iter();
        let mut next_window = a.len();
        while a.len() != 0 || b.len() != 0 {
            self.cancel.check()?;
            if a.len() == next_window && next_window != 0 {
                let width = a.len().min(1024);
                let left = &a.as_slice()[..width];
                if let Some(dir) = remote {
                    if !self.comparisons.is_empty() {
                        return Err(io::Error::other("incomplete comparison window"));
                    }
                    self.remote_window(source, dir, left, b.as_slice())?;
                } else if let Some(dirs) = parallel {
                    self.local_window(dirs, left, b.as_slice())?;
                }
                next_window -= width;
            }
            let (name, s, d) = match (a.as_slice().first(), b.as_slice().first()) {
                (Some((x, _)), Some((y, _))) if x == y => {
                    let (name, stamp) = a.next().unwrap();
                    (name, Some(stamp), Some(b.next().unwrap().1))
                }
                (None, Some(_)) => {
                    let (name, stamp) = b.next().unwrap();
                    (name, None, Some(stamp))
                }
                (Some((x, _)), Some((y, _))) if x > y => {
                    let (name, stamp) = b.next().unwrap();
                    (name, None, Some(stamp))
                }
                _ => {
                    let (name, stamp) = a.next().unwrap();
                    (name, Some(stamp), None)
                }
            };
            let path = parent.path.join(&name);
            // A source spelling protected now or by a later reduction must
            // never resolve to a different row proposed for Mirror deletion.
            #[cfg(target_os = "linux")]
            if let Some(dir) = dst.filter(|_| self.request.mode == Mode::Mirror && d.is_none()) {
                scan::check_unmatched_name(dir, &name)?;
            }
            let (mut action, mut reason, read) = self
                .decide(&name, s.as_ref(), d.as_ref(), src, dst)
                .map_err(|e| io::Error::new(e.kind(), format!("comparison of {path:?}: {e}")))?;
            if !matches!(action, Action::Conflict | Action::Protect | Action::Keep) {
                if let Some(src) = s.as_ref().filter(|s| s.kind == Kind::File && s.links > 1) {
                    let key = (src.dev, src.ino);
                    let dest = d.as_ref().map(|d| (d.dev, d.ino));
                    let split = self
                        .source_groups
                        .insert(key, dest)
                        .is_some_and(|old| old != dest);
                    let joined = dest.is_some_and(|id| {
                        self.destination_groups
                            .insert(id, key)
                            .is_some_and(|old| old != key)
                    });
                    if split || joined {
                        (action, reason) = (Action::Conflict, Reason::HardLink);
                    } else if matches!(action, Action::Replace | Action::Metadata) {
                        let group =
                            self.link_changes
                                .entry(dest.unwrap())
                                .or_insert_with(|| LinkChanges {
                                    links: d.as_ref().unwrap().links,
                                    action,
                                    rows: Vec::new(),
                                });
                        if action != group.action {
                            (action, reason) = (Action::Conflict, Reason::HardLink);
                        } else {
                            let bytes = if action == Action::Replace {
                                src.size
                            } else {
                                0
                            };
                            group.rows.push((self.review.len(), bytes));
                        }
                    }
                }
            }
            if let Some(index) = parent.matched_row {
                if changes_parent(action, s.as_ref()) {
                    self.review.records.restore_directory(index);
                }
            }
            let copy = match (&s, action) {
                (Some(item), Action::Add | Action::Replace) if item.kind == Kind::File => item.size,
                _ => 0,
            };
            if matches!(action, Action::Protect | Action::Conflict) {
                self.protect_ancestors(&path)?;
            }
            if s.as_ref().or(d.as_ref()).unwrap().kind == Kind::Dir
                && !matches!(action, Action::Protect | Action::Conflict | Action::Keep)
            {
                if action == Action::Delete {
                    self.removable.insert(path.clone(), self.review.len());
                }
                self.pending.push(Directory {
                    path: path.clone(),
                    matched_row: (action == Action::Skip).then_some(self.review.len()),
                    source: s.clone(),
                    destination: d.clone(),
                    slot: None,
                });
            }
            let totals = &mut self.review.summary;
            if parent.path.as_os_str().is_empty() && action.source_witness() {
                totals.empty_source = false;
            }
            totals.bytes_read_per_side = checked_sum(totals.bytes_read_per_side, read)?;
            totals.bytes_to_copy = checked_sum(totals.bytes_to_copy, copy)?;
            totals.deletions += usize::from(action == Action::Delete);
            totals.conflicts += usize::from(action == Action::Conflict);
            totals.quick_matches += usize::from(reason == Reason::QuickMatch);
            totals.skipped += usize::from(reason == Reason::Special && s.is_some());
            let row = Row {
                path,
                action,
                reason,
                bytes_to_copy: copy,
                bytes_read_per_side: read,
            };
            self.review.records.push(
                Record {
                    row,
                    digest: None,
                    source: s,
                    destination: d,
                },
                scratch,
            )?;
            if self.review.len() % 128 == 0 && self.last_report.elapsed().as_millis() >= 100 {
                self.report(source)?;
                self.last_report = std::time::Instant::now();
            }
        }
        if remote.is_some() && !self.comparisons.is_empty() {
            return Err(io::Error::other("unconsumed comparisons"));
        }
        Ok(())
    }

    fn protect_ancestors(&mut self, path: &Path) -> io::Result<()> {
        for parent in path.ancestors().skip(1) {
            let Some(index) = self.removable.remove(parent) else {
                break;
            };
            self.review.records.protect(index)?;
            self.review.summary.deletions -= 1;
        }
        Ok(())
    }

    fn quick_match(&self, s: &Stamp, d: &Stamp) -> bool {
        self.rules().quick_match(s, d)
    }

    // Bound both the evidence map and the candidate lists independently of
    // sibling count. Only the current window survives while the join runs.
    fn remote_window(
        &mut self,
        source: &Source,
        dir: &File,
        left: &[(OsString, Stamp)],
        right: &[(OsString, Stamp)],
    ) -> io::Result<()> {
        let mut candidates = Vec::new();
        let mut attributes = Vec::new();
        let mut right = right.iter().peekable();
        for (name, s) in left {
            self.cancel.check()?;
            while right.next_if(|(other, _)| other < name).is_some() {}
            let Some((_, d)) = right.next_if(|(other, _)| other == name) else {
                continue;
            };
            if self.needs_digest(name, s, d) {
                candidates.push((name.as_os_str(), s, d));
            }
            if !self.excluded.contains(name.as_os_str())
                && s.kind == d.kind
                && s.kind.skipped().is_none()
                && !(s.plain && d.plain)
                && (s.kind == Kind::Dir || s.can_pair_file(d) || (s.links == 1 && d.links == 1))
                && !s.privileged_mode()
                && s.mode == d.mode
                && s.mtime == d.mtime
                && s.target == d.target
                && (s.kind != Kind::File || s.size == d.size)
            {
                attributes.push((name.as_os_str(), s, d));
            }
        }
        self.comparisons = source.comparisons(&candidates, &attributes, dir, self.cancel)?;
        Ok(())
    }

    // Only dispatch candidates which require descriptor I/O. Each window
    // shares one lock for large whole-file reads across all four workers.
    fn local_window(
        &mut self,
        dirs: (&File, &File),
        left: &[(OsString, Stamp)],
        right: &[(OsString, Stamp)],
    ) -> io::Result<()> {
        let rules = self.rules();
        let mut queue = Vec::new();
        let mut right = right.iter().peekable();
        for (name, s) in left {
            while right.next_if(|(n, _)| n < name).is_some() {}
            let Some((_, d)) = right.next_if(|(n, _)| n == name) else {
                continue;
            };
            if s.kind == Kind::File
                && rules.needs_open(s, d)
                && !self.excluded.contains(name.as_os_str())
                && !self.comparisons.contains_key(name)
            {
                queue.push((name, s, d, rules.data_match(s, d), None));
            }
        }
        if queue.len() < 32 {
            return Ok(());
        }
        let cancel = self.cancel;
        let width = queue.len().div_ceil(4);
        thread::scope(|scope| -> io::Result<()> {
            let mut workers = super::Workers::new("comparison worker panicked");
            let serial = std::sync::Arc::new(std::sync::Mutex::new(()));
            for chunk in queue.chunks_mut(width) {
                let serial = serial.clone();
                let worker =
                    thread::Builder::new().spawn_scoped(scope, move || -> io::Result<()> {
                        #[cfg(target_os = "macos")]
                        let _policy = scan::inhibit_hydration()?;
                        let mut comparator = None;
                        for (name, s, d, data_match, result) in chunk {
                            cancel.check()?;
                            // Leave unopened large pairs for the ordered join while a
                            // survivor needs a full read. Never repeat a completed probe.
                            if !*data_match && Comparator::defer(&serial, s.size)? {
                                continue;
                            }
                            *result = Some(
                                compare_pair(
                                    dirs,
                                    name,
                                    s,
                                    d,
                                    (!*data_match).then(|| {
                                        comparator
                                            .get_or_insert_with(|| Comparator::worker(&serial))
                                    }),
                                    cancel,
                                )
                                .map_err(|e| {
                                    io::Error::new(e.kind(), format!("comparison of {name:?}: {e}"))
                                })?,
                            );
                        }
                        Ok(())
                    });
                workers.push(worker)?;
            }
            workers.join()
        })?;
        for (name, _, _, _, result) in queue {
            if let Some(result) = result {
                self.comparisons.insert(name.clone(), result);
            }
        }
        Ok(())
    }

    fn needs_digest(&self, name: &OsStr, s: &Stamp, d: &Stamp) -> bool {
        self.request.mode != Mode::Copy
            && !self.excluded.contains(name)
            && s.can_pair_file(d)
            && (s.mode | d.mode) & 0o6000 == 0
            && s.size == d.size
            && s.size != 0
            && !self.quick_match(s, d)
    }

    fn decide(
        &mut self,
        name: &OsStr,
        source: Option<&Stamp>,
        destination: Option<&Stamp>,
        src: Option<&File>,
        dst: Option<&File>,
    ) -> io::Result<(Action, Reason, u64)> {
        use Action::*;
        use Reason::*;
        let mode = self.request.mode;
        let items = [source, destination];
        if self.excluded.contains(name) {
            return Ok((Protect, Excluded, 0));
        }
        if source.is_some_and(|s| s.kind.skipped().is_some()) {
            return Ok((Protect, Special, 0));
        }
        if destination.is_some_and(|d| d.kind.skipped().is_some()) {
            return Ok(if source.is_some() {
                (Conflict, TypeMismatch, 0)
            } else {
                (Protect, Special, 0)
            });
        }
        if source.is_none() && mode != Mode::Mirror {
            return Ok((Keep, DestinationOnly, 0));
        }
        if destination.is_some() && mode == Mode::Copy {
            return Ok((Conflict, Occupied, 0));
        }
        for item in items.into_iter().flatten() {
            if item.privileged_mode() {
                return Ok((Conflict, PrivilegedMode, 0));
            }
            if item.kind != Kind::Dir && item.links > 1 {
                if let (Some(a), Some(b)) = (source, destination) {
                    if a.can_pair_file(b) {
                        continue;
                    }
                }
                return Ok(if item.kind == Kind::File && destination.is_none() {
                    (Add, HardLink, 0)
                } else {
                    (Conflict, HardLink, 0)
                });
            }
        }
        let Some(s) = source else {
            return Ok((Delete, DestinationOnly, 0));
        };
        let Some(d) = destination else {
            return Ok((Add, SourceOnly, 0));
        };
        if s.kind != d.kind {
            return Ok(if s.kind == Kind::Dir || d.kind == Kind::Dir {
                (Conflict, TypeMismatch, 0)
            } else {
                (Replace, TypeMismatch, 0)
            });
        }
        let evidence = self.comparisons.remove(name);
        let matched = if s.mode != d.mode
            || s.mtime != d.mtime
            || evidence.as_ref().is_some_and(|r| r.metadata_changed)
        {
            Metadata
        } else {
            Skip
        };
        let reason = match s.kind {
            Kind::Dir => Directory,
            Kind::Link if s.target != d.target => return Ok((Replace, LinkMismatch, 0)),
            Kind::Link => LinkEqual,
            Kind::File if s.size != d.size => return Ok((Replace, Size, 0)),
            Kind::File if s.size == 0 => Empty,
            Kind::File if self.quick_match(s, d) => QuickMatch,
            Kind::File => {
                let result = match evidence {
                    Some(evidence) => evidence,
                    // Only a folder too large for memory has undecided files.
                    None if self.far => return Ok((Replace, ContentMismatch, 0)),
                    None => compare_pair(
                        (
                            src.ok_or_else(|| io::Error::other("missing remote comparison"))?,
                            dst.unwrap(),
                        ),
                        name,
                        s,
                        d,
                        Some(&mut self.comparator),
                        self.cancel,
                    )?,
                };
                let action = if result.decision != ContentEqual {
                    Replace
                } else if matched == Metadata || result.metadata_changed {
                    Metadata
                } else {
                    Skip
                };
                return Ok((action, result.decision, result.bytes_per_side));
            }
            _ => unreachable!("special files are protected before content comparison"),
        };
        if matched == Skip && evidence.is_none() && !self.rules().details_match(s, d) {
            if self.far {
                return Ok((Metadata, reason, 0));
            }
            if let (Some(src), Some(dst)) = (src, dst) {
                if details_differ((src, dst), name, s, d) {
                    return Ok((Metadata, reason, 0));
                }
            }
        }
        Ok((matched, reason, 0))
    }
}

/// Compare two local files as they are now. One that changed, vanished, or
/// cannot be read counts as different, so the copy itself reports the reason.
pub(super) fn compare_pair(
    (src, dst): (&File, &File),
    name: &OsStr,
    s: &Stamp,
    d: &Stamp,
    comparator: Option<&mut Comparator>,
    cancel: &Cancellation,
) -> io::Result<Comparison> {
    let different = |decision| Comparison {
        decision,
        bytes_per_side: 0,
        metadata_changed: true,
    };
    let quick = if s.size == 0 {
        Reason::Empty
    } else {
        Reason::QuickMatch
    };
    let unreadable = if comparator.is_some() {
        Reason::ContentMismatch
    } else {
        quick
    };
    let (Ok(a), Ok(b)) = (scan::open_file(src, name), scan::open_file(dst, name)) else {
        return Ok(different(unreadable));
    };
    let same = |file: &File, stamp: &Stamp| {
        file.metadata()
            .is_ok_and(|m| m.is_file() && m.len() == stamp.size)
    };
    if !same(&a, s) || !same(&b, d) {
        return Ok(different(Reason::ContentMismatch));
    }
    let mut result = match comparator {
        Some(c) => match c.compare(&a, &b, s.size, cancel) {
            Err(e) if e.kind() != io::ErrorKind::Interrupted => return Ok(different(unreadable)),
            result => result?,
        },
        None => Comparison {
            decision: quick,
            bytes_per_side: 0,
            metadata_changed: false,
        },
    };
    if matches!(
        result.decision,
        Reason::ContentEqual | Reason::QuickMatch | Reason::Empty
    ) && s.mode == d.mode
        && s.mtime == d.mtime
        && !(s.plain && d.plain)
    {
        result.metadata_changed = !super::stage::metadata::equivalent(&a, &b).unwrap_or(false);
    }
    Ok(result)
}

/// Whether tags, permissions, or flags differ on two folders, links, or files.
pub(super) fn details_differ(
    (src, dst): (&File, &File),
    name: &OsStr,
    s: &Stamp,
    d: &Stamp,
) -> bool {
    let open = super::remote::payload::metadata_file;
    match (open(src, name, s), open(dst, name, d)) {
        (Ok(Some(a)), Ok(Some(b))) => !super::stage::metadata::equivalent(&a, &b).unwrap_or(false),
        (Ok(None), Ok(None)) => false,
        _ => true,
    }
}

fn request_slot(directory: &Directory) -> Slot {
    Slot::new(
        &directory.path,
        directory.source.as_ref(),
        directory.destination.as_ref(),
    )
}

fn split(listing: Option<Listing>) -> (Option<File>, Siblings) {
    match listing {
        Some(listing) => (Some(listing.dir), listing.entries),
        None => (None, Default::default()),
    }
}

fn checked_sum(total: u64, bytes: u64) -> io::Result<u64> {
    total
        .checked_add(bytes)
        .ok_or_else(|| io::Error::other("comparison byte count overflow"))
}
