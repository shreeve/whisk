use super::compare::{Comparator, Comparison};
use super::remote::Source;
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
use std::sync::mpsc;
use std::thread;

struct Directory {
    path: PathBuf,
    matched_row: Option<usize>,
    source: Option<Stamp>,
    destination: Option<Stamp>,
}

struct Reader {
    jobs: mpsc::SyncSender<(PathBuf, Stamp)>,
    results: mpsc::Receiver<io::Result<Listing>>,
}

impl Reader {
    fn start<'scope, 'env>(
        scope: &'scope thread::Scope<'scope, 'env>,
        root: &'scope Root,
        cancel: &'scope Cancellation,
        scratch: &'scope (dyn Fn() -> io::Result<File> + Sync),
    ) -> io::Result<Self> {
        let (jobs, input) = mpsc::sync_channel::<(PathBuf, Stamp)>(1);
        let (output, results) = mpsc::sync_channel(1);
        thread::Builder::new().spawn_scoped(scope, move || {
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
        })?;
        Ok(Self { jobs, results })
    }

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
    let mut planner = Planner::new(request, cancel, &source, &destination)?;
    let precise = source.precise() && precise_times(&destination.fd);
    planner.review.summary.quick_mode_available = precise;
    // On Darwin, precise_times currently recognizes only APFS.
    let prefetch = cfg!(target_os = "macos") && precise;
    planner.pending.push(Directory {
        path: PathBuf::new(),
        matched_row: None,
        source: Some(source.initial().clone()),
        destination: Some(destination.initial.clone()),
    });

    // Keep at most one additional sibling pair in flight. A depth-first
    // descent may delay consuming that pair; its stack index stays fixed.
    let scratch = || source.scratch(&destination);
    thread::scope(|scope| -> io::Result<()> {
        // Keep the peer connection on the calling thread. While the source
        // lists remotely, the local worker can already list the destination.
        let remote = source.is_remote();
        let worker = Reader::start(
            scope,
            if remote {
                &destination
            } else {
                source.local()?
            },
            cancel,
            &scratch,
        )?;
        let mut extra: Option<(Reader, Reader)> = None;
        let mut ahead = None;
        while let Some(directory) = planner.pending.pop() {
            cancel.check()?;
            if let Some((left, right)) = &extra {
                if ahead == Some(planner.pending.len()) {
                    let a = left.receive()?;
                    let b = right.receive()?;
                    scan::check_dir(&a.dir, directory.source.as_ref().unwrap())?;
                    scan::check_dir(&b.dir, directory.destination.as_ref().unwrap())?;
                    planner.join(directory, split(Some(a)), Some(b), &source, &destination)?;
                    ahead = None;
                    continue;
                }
            }
            let path = &directory.path;
            if remote {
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
                planner.join(directory, left, right, &source, &destination)?;
                if listed {
                    source.end_list()?;
                }
                continue;
            }
            let (left, right) = match (&directory.source, &directory.destination) {
                (Some(a), Some(b)) => {
                    worker.submit(path, a)?;
                    // Only local APFS has been measured with four active
                    // readers. Avoid creating extra threads for small jobs.
                    if prefetch && ahead.is_none() && planner.pending.len() >= 8 {
                        let next = planner.pending.last().unwrap();
                        if let (Some(a), Some(b)) = (&next.source, &next.destination) {
                            if extra.is_none() {
                                extra = Some((
                                    Reader::start(scope, source.local()?, cancel, &scratch)?,
                                    Reader::start(scope, &destination, cancel, &scratch)?,
                                ));
                            }
                            let (left, right) = extra.as_ref().unwrap();
                            left.submit(&next.path, a)?;
                            right.submit(&next.path, b)?;
                            ahead = Some(planner.pending.len() - 1);
                        }
                    }
                    let right = destination.list_sorted(path, b, cancel, &scratch)?;
                    (split(Some(worker.receive()?)), Some(right))
                }
                (Some(a), None) => (source.list(path, a, cancel, &destination)?, None),
                (None, Some(b)) => (
                    Default::default(),
                    Some(destination.list_sorted(path, b, cancel, &scratch)?),
                ),
                (None, None) => unreachable!("one side must exist"),
            };
            planner.join(directory, left, right, &source, &destination)?;
        }
        Ok(())
    })?;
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
    source.revalidate()?;
    destination.revalidate()?;
    cancel.check()?;
    Ok(planner.review)
}

impl<'a> Planner<'a> {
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
            },
        })
    }

    fn join(
        &mut self,
        parent: Directory,
        left: (Option<File>, Siblings),
        right: Option<Listing>,
        source: &Source,
        destination: &Root,
    ) -> io::Result<()> {
        let top = parent.path.as_os_str().is_empty();
        let (src, a) = left;
        let (dst, b) = split(right);
        let start = self.pending.len();
        let mut found = 0;
        if top {
            self.review.summary.empty_source = a.len() == 0;
        }
        let scratch = || source.scratch(destination);
        a.windows(b, self.cancel, &scratch, |mut a, mut b| {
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
        if let (Some(dir), Some(stamp)) = (src, parent.source) {
            scan::check_dir(&dir, &stamp)?;
        }
        if let (Some(dir), Some(stamp)) = (dst, parent.destination) {
            scan::check_dir(&dir, &stamp)?;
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
        let remote = dst.filter(|_| source.is_remote() && self.request.mode != Mode::Copy);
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
                if !self.comparisons.is_empty() {
                    return Err(io::Error::other("incomplete comparison window"));
                }
                if let Some(dir) = remote {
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
                if matches!(action, Action::Add | Action::Replace | Action::Delete)
                    || (action == Action::Metadata && s.as_ref().unwrap().kind == Kind::Link)
                {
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
                });
            }
            let totals = &mut self.review.summary;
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
        if !self.comparisons.is_empty() {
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
        self.request.quick_mode && self.review.summary.quick_mode_available && s.mtime == d.mtime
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

    // Only dispatch candidates which actually require descriptor I/O. Keep
    // large sequential reads inline and bound each window by source rows.
    fn local_window(
        &mut self,
        dirs: (&File, &File),
        left: &[(OsString, Stamp)],
        right: &[(OsString, Stamp)],
    ) -> io::Result<()> {
        let mut queue = Vec::new();
        let mut right = right.iter().peekable();
        for (name, s) in left {
            while right.next_if(|(n, _)| n < name).is_some() {}
            let Some((_, d)) = right.next_if(|(n, _)| n == name) else {
                continue;
            };
            if !s.can_pair_file(d)
                || s.size != d.size
                || (s.mode | d.mode) & 0o6000 != 0
                || self.excluded.contains(name.as_os_str())
            {
                continue;
            }
            let data_match = s.size == 0 || self.quick_match(s, d);
            if data_match {
                if s.plain && d.plain || s.mode != d.mode || s.mtime != d.mtime {
                    continue;
                }
            } else if s.size > 1024 * 1024 {
                continue;
            }
            queue.push((name, s, d, data_match, None));
        }
        if queue.len() < 32 {
            return Ok(());
        }
        let cancel = self.cancel;
        let width = queue.len().div_ceil(4);
        thread::scope(|scope| -> io::Result<()> {
            let mut workers = Vec::new();
            for chunk in queue.chunks_mut(width) {
                workers.push(thread::Builder::new().spawn_scoped(
                    scope,
                    move || -> io::Result<()> {
                        #[cfg(target_os = "macos")]
                        let _policy = scan::inhibit_hydration()?;
                        let mut comparator = None;
                        for (name, s, d, data_match, result) in chunk {
                            cancel.check()?;
                            *result = Some(
                                compare_pair(
                                    dirs,
                                    name,
                                    s,
                                    d,
                                    (!*data_match).then(|| {
                                        comparator.get_or_insert_with(Comparator::default)
                                    }),
                                    cancel,
                                )
                                .map_err(|e| {
                                    io::Error::new(e.kind(), format!("comparison of {name:?}: {e}"))
                                })?,
                            );
                        }
                        Ok(())
                    },
                )?);
            }
            for worker in workers {
                worker
                    .join()
                    .map_err(|_| io::Error::other("comparison worker panicked"))??;
            }
            Ok(())
        })?;
        for (name, _, _, _, result) in queue {
            self.comparisons.insert(name.clone(), result.unwrap());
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
        if matched == Skip && evidence.is_none() && !(s.plain && d.plain) {
            if let (Some(src), Some(dst)) = (src, dst) {
                let a = super::remote::payload::metadata_file(src, name, s)?;
                let b = super::remote::payload::metadata_file(dst, name, d)?;
                if let (Some(a), Some(b)) = (a, b) {
                    let equal = super::stage::metadata::equivalent(&a, &b)?;
                    if scan::lookup(src, name)? != *s || scan::lookup(dst, name)? != *d {
                        return Err(io::Error::other("metadata changed during comparison"));
                    }
                    if !equal {
                        return Ok((Metadata, reason, 0));
                    }
                }
            }
        }
        Ok((matched, reason, 0))
    }
}

fn compare_pair(
    (src, dst): (&File, &File),
    name: &OsStr,
    s: &Stamp,
    d: &Stamp,
    comparator: Option<&mut Comparator>,
    cancel: &Cancellation,
) -> io::Result<Comparison> {
    let a = scan::open_regular(src, name, s)?;
    let b = scan::open_regular(dst, name, d)?;
    let mut result = if let Some(c) = comparator {
        c.compare(&a, &b, s.size, cancel)?
    } else {
        Comparison {
            decision: if s.size == 0 {
                Reason::Empty
            } else {
                Reason::QuickMatch
            },
            bytes_per_side: 0,
            metadata_changed: false,
        }
    };
    if matches!(
        result.decision,
        Reason::ContentEqual | Reason::QuickMatch | Reason::Empty
    ) && s.mode == d.mode
        && s.mtime == d.mtime
        && !(s.plain && d.plain)
    {
        result.metadata_changed = !super::stage::metadata::equivalent(&a, &b)?;
    }
    scan::check_regular(src, name, &a, s)?;
    scan::check_regular(dst, name, &b, d)?;
    Ok(result)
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
