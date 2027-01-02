use super::ahead::{self, Ahead, Pair, Slot};
use super::compare::{Comparator, Comparison};
use super::remote::{Far, Source};
use super::scan::{self, Entries, Keeps, Kind, Names, Root, Siblings, Stamp};
use super::{
    store::Store, Action, Cancellation, Mode, Reason, Record, Request, Review, Row, Scope,
};
use crate::job::Progress;
use crate::Skipped;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

struct Directory {
    path: PathBuf,
    matched_row: Option<usize>,
    source: Option<Stamp>,
    destination: Option<Stamp>,
    slot: Option<Arc<Slot>>,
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
    names: Names,
    keeps: Keeps,
    comparator: Comparator,
    comparisons: HashMap<OsString, Comparison>,
    pending: Vec<Directory>,
    // Only destination-only directories in Mirror can need protection
    // propagated back from a descendant discovered in a later listing.
    removable: HashMap<PathBuf, usize>,
    shared: HashMap<(u64, u64), Shared>,
    review: Review,
}

/// A file with several names in the copy. Names with another source than the
/// first one get a file of their own. Details belong to the file, so they change
/// in place only if every name is in the review and has the same source.
struct Shared {
    links: u64,
    source: (u64, u64),
    details: Vec<SharedName>,
    strays: Vec<SharedName>,
}

/// Row, size, and the row of a folder whose date must then be restored.
type SharedName = (usize, u64, Option<usize>);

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
    source.check_pair(&destination, request)?;
    super::raise_file_limit();
    let mut planner = Planner::new(request, cancel, &source, &destination)?;
    planner.pending.push(Directory {
        path: PathBuf::new(),
        matched_row: None,
        source: Some(source.initial().clone()),
        destination: Some(destination.initial.clone()),
        slot: None,
    });

    if let Ok(local) = source.local() {
        let ahead = Ahead::new(local, &destination, cancel, planner.rules());
        ahead.run(|| planner.walk(&ahead, None, &source))?;
    } else {
        planner.far = true;
        planner.clock = Far::clock(&source)?;
        let rules = planner.rules();
        let mut far = Far::start(&source, &destination, request, rules)?;
        let ahead = Ahead::new(&destination, &destination, cancel, rules);
        ahead.run(|| {
            planner.walk(&ahead, Some(&mut far), &source)?;
            far.drain(&ahead)
        })?;
        far.finish()?;
    }
    planner.report(&source)?;
    for file in planner.shared.into_values() {
        let mut names = file.strays;
        if !names.is_empty() || file.details.len() as u64 != file.links {
            names.extend(file.details);
        }
        for (row, bytes, parent) in names {
            let review = &mut planner.review;
            review.records.replace_instead(row);
            review.summary.bytes_to_copy = checked_sum(review.summary.bytes_to_copy, bytes)?;
            if let Some(parent) = parent {
                review.records.restore_directory(parent);
            }
        }
    }
    planner.review.records.finish()?;
    // Folders may change meanwhile. Only the two at the top must stay.
    source.check_identity()?;
    destination.check_identity()?;
    cancel.check()?;
    let review = planner.review;
    let failures = review.summary.attention - review.summary.skipped_conflicts;
    if failures > 0 && review.summary.deletions > 0 {
        return review.keep_extras();
    }
    Ok(review)
}

fn changes_parent(action: Action, source: Option<&Stamp>) -> bool {
    matches!(action, Action::Add | Action::Replace | Action::Delete)
        || (action == Action::Metadata && source.is_some_and(|s| s.kind == Kind::Link))
}

impl super::Summary {
    fn add(&mut self, record: &Record) -> io::Result<()> {
        let row = &record.row;
        self.bytes_read_per_side = checked_sum(self.bytes_read_per_side, row.bytes_read_per_side)?;
        self.bytes_to_copy = checked_sum(self.bytes_to_copy, row.bytes_to_copy)?;
        self.deletions += usize::from(row.action == Action::Delete);
        self.conflicts += usize::from(row.action == Action::Conflict);
        self.quick_matches += usize::from(row.reason == Reason::QuickMatch);
        let special = (row.reason == Reason::Special).then(|| record.special());
        if let Some(kind) = special.flatten() {
            self.leave(kind);
        }
        Ok(())
    }

    fn leave(&mut self, kind: &'static str) {
        self.skipped += 1;
        self.skipped_conflicts += usize::from(kind == Skipped::CONFLICT);
        self.attention += usize::from(Skipped::expected(kind));
    }
}

impl Review {
    fn leave(&mut self, path: PathBuf, kind: &'static str) {
        self.summary.leave(kind);
        self.unread.push(Skipped { path, kind });
    }

    /// The same review without its conflicts. Those items stay as they are.
    pub fn skip_conflicts(mut self, current: &Request, conflicts: usize) -> io::Result<Self> {
        self.current(current)?;
        if conflicts == 0 || conflicts != self.summary.conflicts {
            return Err(io::Error::other("conflict count does not match the review"));
        }
        let kept = self.summary.kept;
        self = self.reduce(|row| {
            let conflict = row.action == Action::Conflict;
            if conflict {
                (row.action, row.reason) = (Action::Protect, Reason::SkippedConflict);
            }
            conflict
        })?;
        self.summary.kept = kept;
        Ok(self)
    }

    /// The same review without deletions.
    fn keep_extras(self) -> io::Result<Self> {
        let kept = self.summary.deletions;
        let mut review = self.reduce(|row| {
            if row.action == Action::Delete {
                row.action = Action::Keep;
            }
            false
        })?;
        review.summary.kept = kept;
        Ok(review)
    }

    /// Change some rows so that less is done, and count again. `change` says
    /// whether a row is now a skipped conflict.
    fn reduce(mut self, change: impl Fn(&mut Row) -> bool) -> io::Result<Self> {
        let mut summary = super::Summary {
            empty_source: true,
            ..Default::default()
        };
        for item in &self.unread {
            summary.leave(item.kind);
        }
        let mut reduced = Store::new();
        let mut restore = HashMap::new();
        for item in super::records(&self.records) {
            self.cancel.check()?;
            let mut item = item?;
            if change(&mut item.row) {
                summary.leave(Skipped::CONFLICT);
            }
            summary.add(&item)?;
            let row = &mut item.row;
            if row.path.parent() == Some(Path::new("")) && row.action.source_witness() {
                summary.empty_source = false;
            }
            // Restore a matched parent's timestamp only if a surviving child
            // still changes its directory entry. Keep real metadata changes.
            if self.records.restores_directory(reduced.len(), row) {
                row.action = Action::Skip;
                restore.insert(row.path.clone(), reduced.len());
            } else if changes_parent(row.action, item.source.as_ref()) {
                if let Some(index) = restore.remove(row.path.parent().unwrap()) {
                    reduced.restore_directory(index);
                }
            }
            reduced.push(item, tempfile::tempfile)?;
        }
        reduced.finish()?;
        self.summary = summary;
        self.records = reduced;
        Ok(self)
    }
}

/// How one matched pair is judged from its listings alone.
#[derive(Clone, Copy)]
pub(super) struct Rules {
    quick: bool,
    copy: bool,
    clock: Clock,
    pub(super) names: Names,
    keeps: Keeps,
}

/// How change times at the source relate to those at the destination.
#[derive(Clone, Copy)]
pub(super) enum Clock {
    /// Nanoseconds to take from the source's time. Any uncertainty makes it
    /// less, so that a copy is trusted only if it is certainly newer.
    Offset(i64),
    Unrelated,
}

impl Clock {
    fn earlier(self, source: (i64, i64), destination: (i64, i64)) -> bool {
        let nanos = |t: (i64, i64)| i128::from(t.0) * 1_000_000_000 + i128::from(t.1);
        match self {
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
            names: Names::Unchecked,
            keeps: Keeps {
                tick: 1,
                modes: true,
            },
        }
    }

    /// Whether tags, permissions, or flags could still differ.
    pub(super) fn needs_details(self, s: &Stamp, d: &Stamp) -> bool {
        self.same_listing(s, d) && !self.details_match(s, d)
    }

    fn same_listing(self, s: &Stamp, d: &Stamp) -> bool {
        self.keeps.same_mode(s, d) && self.keeps.same_date(s, d)
    }

    fn quick_match(self, s: &Stamp, d: &Stamp) -> bool {
        self.quick && self.keeps.same_date(s, d)
    }

    /// Whether the contents count as equal without being read.
    pub(super) fn data_match(self, s: &Stamp, d: &Stamp) -> bool {
        s.size == 0 || self.quick_match(s, d)
    }

    /// Quick Mode trusts tags and permissions on a copy that is newer than
    /// the last change of any kind to its original. Edited tags change ctime.
    fn details_match(self, s: &Stamp, d: &Stamp) -> bool {
        s.plain && d.plain || (self.quick && self.clock.earlier(s.ctime, d.ctime))
    }

    /// Whether judging this pair takes opening it.
    pub(super) fn needs_open(self, s: &Stamp, d: &Stamp) -> bool {
        if self.copy || s.kind != d.kind || s.kind.skipped().is_some() || s.target != d.target {
            return false;
        }
        let details = self.needs_details(s, d);
        if s.kind != Kind::File {
            return details;
        }
        s.size == d.size && (s.mode | d.mode) & 0o6000 == 0 && (details || !self.data_match(s, d))
    }
}

impl<'a> Planner<'a> {
    fn rules(&self) -> Rules {
        Rules {
            quick: self.request.quick_mode,
            copy: self.request.mode == Mode::Copy,
            clock: self.clock,
            names: self.names,
            keeps: self.keeps,
        }
    }

    /// Join local folders in order while workers read the ones that follow.
    fn walk(
        &mut self,
        ahead: &Ahead<'_>,
        mut far: Option<&mut Far<'_>>,
        source: &Source,
    ) -> io::Result<()> {
        let mut comparator = Comparator::default();
        while let Some(mut directory) = self.pending.pop() {
            self.cancel.check()?;
            self.cancel.reading(Some(&directory.path));
            let taken = match &mut far {
                Some(far) if directory.source.is_some() => {
                    far.take(&directory.path, directory.destination.is_some(), ahead)
                }
                _ => {
                    let slot = directory
                        .slot
                        .take()
                        .unwrap_or_else(|| Arc::new(request_slot(&directory)));
                    ahead.take(&slot, &mut comparator)
                }
            };
            let pair = match taken {
                Err(e) if directory.path.as_os_str().is_empty() => return Err(e),
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                // No folder is to blame for that.
                Err(e) if e.kind() == io::ErrorKind::ConnectionAborted => return Err(e),
                Err(e) => {
                    let Some(kind) = unreadable(&e) else {
                        let message = format!("{}: {e}", directory.path.display());
                        return Err(io::Error::new(e.kind(), message));
                    };
                    // Nothing in there is copied, so nothing is deleted.
                    self.protect_ancestors(&directory.path.join("_"))?;
                    self.review.leave(directory.path, kind);
                    continue;
                }
                Ok(pair) => pair,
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
            self.join(directory, left, right, source)?;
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
            items: self.review.len(),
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
        let checked = |name: &'a OsString| scan::check_name(name).map(|()| name.as_os_str());
        let excluded = request
            .excluded
            .iter()
            .map(checked)
            .collect::<io::Result<HashSet<_>>>()?;
        let selected = match &request.scope {
            Scope::All => None,
            Scope::Selected(names) => {
                let mut set = BTreeSet::new();
                for name in names {
                    cancel.check()?;
                    let name = checked(name)?;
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
            names: destination.names(),
            keeps: source.keeps().and(destination.keeps()),
            comparator: Comparator::default(),
            comparisons: HashMap::new(),
            pending: Vec::new(),
            removable: HashMap::new(),
            shared: HashMap::new(),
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
    ) -> io::Result<()> {
        let top = parent.path.as_os_str().is_empty();
        let (src, a) = left;
        let (dst, b) = right;
        let start = self.pending.len();
        let mut missing = match (&self.selected, top) {
            (Some(names), true) => names.clone(),
            _ => Default::default(),
        };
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
        let scratch = tempfile::tempfile;
        a.windows(b, self.names, self.cancel, &scratch, |mut a, mut b| {
            if !unmatched.is_empty() {
                for (name, _) in &b {
                    unmatched.remove(name.as_os_str());
                }
            }
            if top {
                if let Some(names) = &self.selected {
                    a.retain(|(n, _)| names.contains(n.as_os_str()));
                    b.retain(|(n, _)| names.contains(n.as_os_str()));
                    for (name, _) in &a {
                        missing.remove(name.as_os_str());
                    }
                }
            }
            self.join_window(&parent, (src.as_ref(), a), (dst.as_ref(), b), source)
        })?;
        if let Some(dir) = &dst {
            for name in unmatched {
                self.cancel.check()?;
                scan::check_unmatched_name(dir, name)?;
            }
        }
        if !missing.is_empty() && self.request.mode != Mode::Copy {
            return Err(io::Error::other(
                "a selected item is no longer there. Refresh the folder.",
            ));
        }
        // A copy brings what is there, and lists the rest.
        for name in missing {
            self.review.leave(name.into(), Skipped::GONE);
        }
        // Reverse once across all windows to keep the global traversal order.
        self.pending[start..].reverse();
        Ok(())
    }

    fn join_window(
        &mut self,
        parent: &Directory,
        (src, a): (Option<&File>, Entries),
        (dst, b): (Option<&File>, Entries),
        source: &Source,
    ) -> io::Result<()> {
        let parallel = match (src, dst) {
            (Some(left), Some(right))
                if cfg!(target_os = "macos")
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
                if let Some(dirs) = parallel {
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
            // A name that only the source has must not reach a destination
            // item under another spelling, which a Mirror would delete.
            #[cfg(target_os = "linux")]
            if let Some(dir) = dst.filter(|_| self.request.mode == Mode::Mirror && d.is_none()) {
                scan::check_unmatched_name(dir, &name)?;
            }
            let (action, reason, read) = self
                .decide(&name, s.as_ref(), d.as_ref(), src, dst)
                .map_err(|e| io::Error::new(e.kind(), format!("comparison of {path:?}: {e}")))?;
            if let (Action::Metadata | Action::Skip, Some(s), Some(d)) = (action, &s, &d) {
                if d.kind == Kind::File && d.links > 1 {
                    let source = (s.dev, s.ino);
                    let file = self.shared.entry((d.dev, d.ino)).or_insert(Shared {
                        links: d.links,
                        source,
                        details: Vec::new(),
                        strays: Vec::new(),
                    });
                    let name = (self.review.len(), s.size, parent.matched_row);
                    if file.source != source {
                        file.strays.push(name);
                    } else if action == Action::Metadata {
                        file.details.push(name);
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
            let row = Row {
                path,
                action,
                reason,
                bytes_to_copy: copy,
                bytes_read_per_side: read,
            };
            let record = Record {
                row,
                source: s,
                destination: d,
            };
            totals.add(&record)?;
            self.review.records.push(record, tempfile::tempfile)?;
            if self.review.len() % 128 == 0 && self.last_report.elapsed().as_millis() >= 100 {
                self.report(source)?;
                self.last_report = std::time::Instant::now();
            }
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

    // Compare in parallel the files in one window that must be opened. The
    // four workers share one lock, so only one reads a large file at a time.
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
                            // While another worker reads a large file, leave large
                            // pairs that need reading to the ordered join.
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
                                    rules,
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
            let evicted = destination.is_some_and(|d| d.kind == Kind::Evicted);
            return Ok(if source.is_some() && (!evicted || mode == Mode::Copy) {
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
        let rules = self.rules();
        let evidence = self.comparisons.remove(name);
        let matched =
            if !rules.same_listing(s, d) || evidence.as_ref().is_some_and(|r| r.metadata_changed) {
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
            Kind::File if rules.quick_match(s, d) => QuickMatch,
            Kind::File => {
                let result = match evidence {
                    Some(evidence) => evidence,
                    // Only a folder too large for memory has undecided files.
                    None if self.far => return Ok((Replace, ContentMismatch, 0)),
                    None => compare_pair(
                        (
                            src.ok_or_else(|| io::Error::other("missing folder"))?,
                            dst.unwrap(),
                        ),
                        name,
                        s,
                        d,
                        Some(&mut self.comparator),
                        rules,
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
        if matched == Skip && evidence.is_none() && !rules.details_match(s, d) {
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
    rules: Rules,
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
    ) && rules.same_listing(s, d)
        && !(s.plain && d.plain)
    {
        result.metadata_changed = !super::files::metadata::equivalent(&a, &b).unwrap_or(false);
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
    let open = super::files::metadata_file;
    match (open(src, name, s), open(dst, name, d)) {
        (Ok(Some(a)), Ok(Some(b))) => !super::files::metadata::equivalent(&a, &b).unwrap_or(false),
        (Ok(None), Ok(None)) => false,
        _ => true,
    }
}

/// Why a folder's contents are left alone, unless the whole job must stop.
fn unreadable(error: &io::Error) -> Option<&'static str> {
    match error.kind() {
        _ if error.raw_os_error() == Some(libc::EDEADLK) => Some(Skipped::EVICTED),
        io::ErrorKind::PermissionDenied => Some(Skipped::DENIED),
        io::ErrorKind::AlreadyExists => Some(Skipped::CLASH),
        _ => None,
    }
}

fn request_slot(directory: &Directory) -> Slot {
    Slot::new(
        &directory.path,
        directory.source.as_ref(),
        directory.destination.as_ref(),
    )
}

fn checked_sum(total: u64, bytes: u64) -> io::Result<u64> {
    total
        .checked_add(bytes)
        .ok_or_else(|| io::Error::other("comparison byte count overflow"))
}
