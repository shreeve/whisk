//! Execute only approved operations. The original review and its
//! cancellation token move into a single-use capability.
use super::journal::{self, CopyOutcome, Transaction};
use super::mutation::{self, Targets};
use super::remote::{Source, Version};
use super::scan::{self, Kind, Stamp};
use super::tree::{self, Parent, Tree};
use super::Cancellation;
use super::{records, stage, store::Store, Action, Mode, Record, Request, Review};
use crate::job::{Phase, Progress};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

fn reverse(store: &Store) -> impl Iterator<Item = io::Result<Record>> + '_ {
    let mut end = store.len();
    let mut batch = Vec::new();
    std::iter::from_fn(move || {
        if batch.is_empty() && end != 0 {
            let start = end.saturating_sub(256);
            match store.page(start, end - start) {
                Ok(rows) => batch = rows,
                Err(e) => {
                    end = 0;
                    return Some(Err(e));
                }
            }
            end = start;
        }
        batch.pop().map(Ok)
    })
}

// Validate one page of remote versions in one round trip. Local lookups
// stay inline, and the last check immediately before each rename stays live.
fn checked_rows<'a>(
    store: &'a Store,
    source: &'a Source,
    cancel: &'a Cancellation,
    staged: bool,
) -> impl Iterator<Item = io::Result<(Record, Option<Version>)>> + 'a {
    let mut rows = records(store);
    let mut pending = Vec::with_capacity(if source.is_remote() { 128 } else { 0 });
    std::iter::from_fn(move || {
        if !source.is_remote() {
            return rows.next().map(|row| row.map(|item| (item, None)));
        }
        if pending.is_empty() {
            for row in rows.by_ref().take(128) {
                match row {
                    Ok(item) => pending.push((item, None)),
                    Err(e) => return Some(Err(e)),
                }
            }
            if pending.is_empty() {
                return None;
            }
            let active = |item: &Record| {
                (mutation::private_slot(item) && (!staged || item.destination.is_some()))
                    || mutation::in_place(item)
                    || item.row.reason == super::Reason::Special && item.source.is_some()
            };
            let versions: Vec<_> = pending
                .iter()
                .filter(|(item, _)| active(item))
                .map(|(item, _)| (item.row.path.as_path(), item.source.as_ref().unwrap()))
                .collect();
            if !versions.is_empty() {
                let result = cancel.check().and_then(|_| source.present_batch(&versions));
                let present = match result {
                    Ok(v) if v.len() == versions.len() => v,
                    Ok(_) => return Some(Err(io::ErrorKind::InvalidData.into())),
                    Err(e) => return Some(Err(e)),
                };
                for ((_, state), value) in pending
                    .iter_mut()
                    .filter(|(item, _)| active(item))
                    .zip(present)
                {
                    *state = Some(value);
                }
            }
            pending.reverse();
        }
        pending.pop().map(Ok)
    })
}

type CheckedRow = io::Result<(Record, Option<Version>)>;

// Once Copy has published, the remote source can check the next 128 names
// while the receiver reconciles the current page. No pages queue up: the
// sender must hand off each complete page before it can start another.
fn with_final_rows<T>(
    store: &Store,
    source: &Source,
    cancel: &Cancellation,
    mode: Mode,
    consume: impl FnOnce(&mut dyn Iterator<Item = CheckedRow>) -> io::Result<T>,
) -> io::Result<T> {
    let mut rows = checked_rows(store, source, cancel, true);
    if mode != Mode::Copy || !source.is_remote() || store.len() <= 128 {
        return consume(&mut rows);
    }
    std::thread::scope(|scope| {
        let (send, recv) = std::sync::mpsc::sync_channel(0);
        let reader = std::thread::Builder::new().spawn_scoped(scope, move || loop {
            let mut page = Vec::with_capacity(128);
            for row in rows.by_ref().take(128) {
                let failed = row.is_err();
                page.push(row);
                if failed {
                    break;
                }
            }
            let last = page.len() < 128 || page.last().is_some_and(Result::is_err);
            if page.is_empty() || send.send(page).is_err() || last {
                break;
            }
        })?;
        let result = consume(&mut recv.into_iter().flatten());
        reader
            .join()
            .map_err(|_| io::Error::other("final source check panicked"))?;
        result
    })
}

/// Current logical work, excluding skipped sources.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CopyTotals {
    pub entries: usize,
    pub bytes: u64,
}

/// Approval for exactly one completed Update or Mirror review. Occupied
/// mutations require the caller to establish that there are no other writers.
#[derive(Debug, Default, Clone, Copy, Eq, PartialEq)]
pub struct SyncAuthorization {
    pub quiescent: bool,
    pub deletions: usize,
    pub confirm_empty: bool,
}

struct Work<F> {
    totals: CopyTotals,
    missing: HashSet<PathBuf>,
    edited: HashSet<PathBuf>,
    directories: Tree,
    report: F,
}

// Give workers immutable access to the reviewed directories and skipped paths.
// The caller retains the progress callback and serializes the resulting records.
struct Inputs<'a> {
    source: &'a Source,
    directories: &'a Tree,
    missing: &'a HashSet<PathBuf>,
}

impl<F: FnMut(CopyTotals)> Work<F> {
    fn skip(&mut self, item: &Record) {
        if self.missing.insert(item.row.path.clone()) {
            self.totals.entries -= 1;
            self.totals.bytes -= item.row.bytes_to_copy;
            (self.report)(self.totals);
        }
    }

    fn inputs<'a>(&'a self, source: &'a Source) -> Inputs<'a> {
        Inputs {
            source,
            directories: &self.directories,
            missing: &self.missing,
        }
    }

    fn check(&self, source: &Source, item: &Record) -> io::Result<bool> {
        if source.is_remote() {
            return if self.inputs(source).skipped(item) {
                Ok(false)
            } else {
                source.present(&item.row.path, item.source.as_ref().unwrap())
            };
        }
        let Some(parent) = self.inputs(source).parent(item)? else {
            return Ok(false);
        };
        scan::source_present(
            &parent,
            item.row.path.file_name().unwrap(),
            item.source.as_ref().unwrap(),
        )
    }

    fn present(&mut self, source: &Source, item: &Record) -> io::Result<bool> {
        if self.check(source, item)? {
            return Ok(true);
        }
        source.check_identity()?;
        self.skip(item);
        Ok(false)
    }

    // After the intent is sealed, restaging would change an approved slot.
    fn publishable(&mut self, source: &Source, item: &Record) -> io::Result<bool> {
        if source.is_remote() {
            if self.inputs(source).skipped(item) {
                self.skip(item);
                return Ok(false);
            }
            let stamp = item.source.as_ref().unwrap();
            let status = source.present_batch(&[(&item.row.path, stamp)])?[0];
            if status == Version::Present {
                return Ok(true);
            }
            if status == Version::Edited {
                self.edited.insert(item.row.path.clone());
            }
            self.skip(item);
            return Ok(false);
        }
        match self.present(source, item) {
            Err(e) if scan::edit(&e, item.source.as_ref().unwrap()).is_some() => {
                self.edited.insert(item.row.path.clone());
                self.skip(item);
                Ok(false)
            }
            result => result,
        }
    }
}

impl<'a> Inputs<'a> {
    fn skipped(&self, item: &Record) -> bool {
        !self.missing.is_empty() && item.row.path.ancestors().any(|p| self.missing.contains(p))
    }

    fn parent(&self, item: &Record) -> io::Result<Option<Parent<'a>>> {
        if self.skipped(item) {
            return Ok(None);
        }
        match self
            .directories
            .parent(self.source.local()?, &item.row.path)
        {
            Ok(parent) => Ok(Some(parent)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.source.check_identity()?;
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

struct Staging<'a> {
    inputs: Inputs<'a>,
    dir: &'a std::fs::File,
    branch: Option<&'a tree::Branch>,
    verify: bool,
    cancel: &'a Cancellation,
}

struct Task {
    item: Record,
    original: Option<Stamp>,
    digest: Option<u128>,
    edited: bool,
    missing: bool,
}

// Only multiply linked inputs need a group. Each group has one independent
// payload on the destination volume and one private name per selected alias.
#[derive(Default)]
struct Group {
    slots: Vec<(usize, PathBuf)>,
    staged: Option<Stamp>,
    latest: Option<Stamp>,
    digest: Option<u128>,
}

impl Group {
    fn prepare(
        &mut self,
        stage: &Staging<'_>,
        index: usize,
        task: &mut Task,
        buffer: &mut [u8],
    ) -> io::Result<()> {
        if stage.inputs.skipped(&task.item) && self.staged.is_none() {
            return Ok(());
        }
        if let Some(stamp) = &self.staged {
            task.item.destination = Some(stamp.clone());
            task.digest = self.digest;
            return Ok(());
        }
        require(
            self.slots
                .first()
                .is_some_and(|(i, path)| *i == index && path == &task.item.row.path),
            "invalid hard-link group order",
        )?;
        if self.slots.len() == 1 {
            // The other names are outside the selection. Preserve the peer's
            // leader request order, but stage just one independent file.
            stage.run(index, std::slice::from_mut(task), buffer)?;
            // A missing leader has already consumed its peer request.
            task.missing = task.item.destination.is_none();
            return Ok(());
        }
        stage.run(index, std::slice::from_mut(task), buffer)?;
        let (parent, first) = tree::slot(stage.dir, stage.branch, &task.item.row.path, index)?;
        let mut stamp = task
            .item
            .destination
            .clone()
            .ok_or_else(|| io::Error::other("hard-link group changed"))?;
        for (next, path) in &self.slots[1..] {
            stage.cancel.check()?;
            let (dir, target) = tree::slot(stage.dir, stage.branch, path, *next)?;
            require(
                scan::lookup(&parent, &first)? == stamp,
                "hard-link leader changed",
            )?;
            rustix::fs::linkat(
                &*parent,
                &*first,
                &*dir,
                &*target,
                rustix::fs::AtFlags::empty(),
            )?;
            let alias = scan::lookup(&dir, &target)?;
            stamp.links += 1;
            stamp.ctime = alias.ctime;
            require(stamp == alias, "hard-link stage mismatch")?;
            // A cancellation can precede the review row of a later alias.
            self.staged = Some(stamp.clone());
        }
        self.digest = task.digest;
        task.item.destination = Some(stamp);
        Ok(())
    }

    // Link creation can run ahead of the journal. Remove only the exact
    // private names created so far, checking the pinned inode after each
    // unlink. A partial source withdrawal cannot change a sealed link count.
    fn remove_links(
        &self,
        dir: &std::fs::File,
        branch: Option<&tree::Branch>,
        missing: Option<&HashSet<PathBuf>>,
        withdrawn: &mut HashSet<PathBuf>,
    ) -> io::Result<()> {
        let Some(mut expected) = self.staged.clone() else {
            return Ok(());
        };
        let paths = &self.slots[..expected.links as usize];
        let (index, first) = &paths[0];
        if withdrawn.contains(first) {
            return Ok(());
        }
        if let Some(missing) = missing {
            let count = paths
                .iter()
                .filter(|(_, path)| missing.contains(path))
                .count();
            if count == 0 {
                return Ok(());
            }
            require(count == paths.len(), "partial hard-link withdrawal")?;
        }
        let (parent, name) = tree::slot(dir, branch, first, *index)?;
        let file = scan::open_regular(&parent, &name, &expected)?;
        for (index, path) in paths.iter().rev() {
            let (parent, name) = tree::slot(dir, branch, path, *index)?;
            scan::check_regular(&parent, &name, &file, &expected)?;
            rustix::fs::unlinkat(&*parent, &*name, rustix::fs::AtFlags::empty())?;
            withdrawn.insert(path.clone());
            expected.links -= 1;
            if expected.links > 0 {
                let live = scan::metadata(rustix::fs::fstat(&file)?)?;
                expected.ctime = live.ctime;
                require(live == expected, "private hard link changed")?;
            }
        }
        Ok(())
    }
}

impl Staging<'_> {
    fn remote_batch(&self, start: usize, tasks: &mut [Task]) -> io::Result<()> {
        let queued = |task: &Task| {
            !task.missing && task.item.destination.is_none() && !self.inputs.skipped(&task.item)
        };
        let requests: Vec<_> = tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| queued(t))
            .map(|(i, t)| {
                (
                    t.item.row.path.as_path(),
                    t.item.source.as_ref().unwrap(),
                    start + i,
                )
            })
            .collect();
        // Preserve every completed slot for checked cleanup even when a later
        // reply fails or the caller cancels inside this batch.
        let mut results = Vec::with_capacity(requests.len());
        let status = self.inputs.source.stage_batch(
            &requests,
            (self.dir, self.branch),
            self.verify,
            self.cancel,
            &mut results,
        );
        let complete = results.len() == requests.len();
        for (task, result) in tasks.iter_mut().filter(|t| queued(t)).zip(results) {
            task.item.destination = result.destination;
            task.digest = result.digest;
            task.edited = result.edited;
            if result.revision.is_some() {
                task.item.source = result.revision;
            }
        }
        status?;
        require(complete, "incomplete remote stage")
    }

    fn run(&self, start: usize, tasks: &mut [Task], buffer: &mut [u8]) -> io::Result<()> {
        for (
            offset,
            Task {
                item,
                digest,
                edited,
                missing,
                ..
            },
        ) in tasks.iter_mut().enumerate()
        {
            self.cancel.check()?;
            if *missing || item.destination.is_some() || self.inputs.skipped(item) {
                continue;
            }
            let (output, slot) = tree::slot(self.dir, self.branch, &item.row.path, start + offset)?;
            let slot = slot.as_ref();
            if self.inputs.source.is_remote() {
                let result = self.inputs.source.stage(
                    &item.row.path,
                    item.source.as_ref().unwrap(),
                    &output,
                    slot,
                    self.verify,
                    self.cancel,
                )?;
                item.destination = result.destination;
                *digest = result.digest;
                *edited = result.edited;
                if result.revision.is_some() {
                    item.source = result.revision;
                }
                continue;
            }
            let Some(parent) = self.inputs.parent(item)? else {
                continue;
            };
            let expected = item.source.as_mut().unwrap();
            let name = item.row.path.file_name().unwrap();
            item.destination = match expected.kind {
                Kind::Dir => tree::stage_directory(&parent, name, expected, &output, slot)?,
                Kind::Link => stage::link(&parent, name, expected, &output, slot)?,
                Kind::File => {
                    let mut retried = false;
                    loop {
                        match stage::regular(
                            &parent,
                            name,
                            expected,
                            &output,
                            slot,
                            buffer,
                            self.cancel,
                        ) {
                            Ok(result) => break result,
                            Err(e) => {
                                let Some(live) = scan::edit(&e, expected) else {
                                    return Err(e);
                                };
                                // Never expand the reviewed byte budget or replay a
                                // write to an occupied slot, even for the same inode.
                                journal::absent(&output, slot)?;
                                if retried || live.size != expected.size {
                                    *edited = true;
                                    break None;
                                }
                                retried = true;
                                *expected = live.clone();
                            }
                        }
                    }
                }
                _ => unreachable!(),
            };
            if self.verify && expected.kind == Kind::File {
                if let Some(actual) = &item.destination {
                    let result = super::verify::content(
                        (&parent, name, expected),
                        (&output, slot, actual),
                        self.cancel,
                        buffer,
                    );
                    *digest = match result {
                        Err(e) if scan::edit(&e, expected).is_some() => {
                            *edited = true;
                            None
                        }
                        result => result?,
                    };
                    if digest.is_none() {
                        stage::remove_slot(&output, slot, actual)?;
                        item.destination = None;
                    }
                }
            }
        }
        Ok(())
    }

    fn parallel(
        &self,
        start: usize,
        tasks: &mut [Task],
        buffers: &mut [Vec<u8>],
    ) -> io::Result<()> {
        let width = tasks.len().div_ceil(buffers.len());
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for (i, (chunk, buffer)) in tasks.chunks_mut(width).zip(buffers).enumerate() {
                handles.push(std::thread::Builder::new().spawn_scoped(scope, move || {
                    #[cfg(target_os = "macos")]
                    let _policy = scan::inhibit_hydration()?;
                    self.run(start + i * width, chunk, buffer)
                })?);
            }
            for handle in handles {
                handle
                    .join()
                    .map_err(|_| io::Error::other("staging worker panicked"))??;
            }
            Ok(())
        })
    }
}

#[derive(Debug)]
pub struct ApprovedCopy {
    review: Review,
    id: String,
    count: usize,
    directories: usize,
}

fn require(ok: bool, message: &str) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::other(message.to_owned()))
    }
}

impl Review {
    fn current(&self, current: &Request) -> io::Result<()> {
        self.cancel.check()?;
        require(
            &self.request == current
                && self.request.source.as_os_str() == current.source.as_os_str()
                && self.request.destination.as_os_str() == current.destination.as_os_str(),
            "request changed after comparison",
        )
    }

    /// Call only after the user has approved this exact review. A mixed or
    /// unsupported request is refused in full, never filtered to a subset.
    pub fn approve_copy(self, current: &Request) -> io::Result<ApprovedCopy> {
        self.current(current)?;
        require(
            current.mode == Mode::Copy && !self.blocked(),
            "requires an unblocked Copy review",
        )?;
        self.authorize(None)
    }

    /// Update keeps extras. Mirror authorizes only the reviewed deletion set.
    pub fn approve_sync(
        self,
        current: &Request,
        authorization: SyncAuthorization,
    ) -> io::Result<ApprovedCopy> {
        self.current(current)?;
        require(
            current.mode != Mode::Copy && self.summary.conflicts == 0,
            "requires an unblocked sync review",
        )?;
        require(
            authorization.deletions == self.summary.deletions
                && (authorization.deletions == 0
                    || (current.mode == Mode::Mirror
                        && (!self.summary.empty_source || authorization.confirm_empty))),
            "deletion consent does not match the review",
        )?;
        self.authorize(Some(authorization))
    }

    fn authorize(self, consent: Option<SyncAuthorization>) -> io::Result<ApprovedCopy> {
        let mut count = 0;
        let mut directories = 0;
        let mut aliases = HashMap::new();
        for record in records(&self.records) {
            self.cancel.check()?;
            let record = record?;
            match record.row.action {
                Action::Keep | Action::Protect | Action::Skip => continue,
                Action::Replace | Action::Metadata | Action::Delete
                    if consent.is_some_and(|a| a.quiescent) =>
                {
                    tree::validate(&record.row.path)?;
                    mutation::validate(&record)?;
                    let old = record.destination.as_ref().unwrap();
                    if old.kind == Kind::File && old.links > 1 {
                        let remaining = aliases.entry((old.dev, old.ino)).or_insert(old.links);
                        *remaining = remaining
                            .checked_sub(1)
                            .ok_or_else(|| io::Error::other("duplicate hard-link alias"))?;
                    }
                    count += 1;
                }
                Action::Add
                    if record.destination.is_none()
                        && record.source.as_ref().is_some_and(|s| {
                            s.kind == Kind::Dir
                                || (s.kind == Kind::File && s.links > 0)
                                || (s.kind == Kind::Link && s.links == 1)
                        }) =>
                {
                    tree::validate(&record.row.path)?;
                    directories += usize::from(record.source.unwrap().kind == Kind::Dir);
                    count += 1
                }
                _ => {
                    return Err(io::Error::other(
                        "Copy supports new directories, regular files, and symbolic links",
                    ))
                }
            }
        }
        require(
            aliases.values().all(|&n| n == 0),
            "unreviewed destination aliases",
        )?;
        require(
            count != 0 || self.summary.skipped != 0 || consent.is_some(),
            "nothing to publish",
        )?;
        let mut nonce = [0; 16];
        aws_lc_rs::rand::fill(&mut nonce)
            .map_err(|_| io::Error::other("cannot allocate job ID"))?;
        Ok(ApprovedCopy {
            review: self,
            id: format!("{:032x}", u128::from_be_bytes(nonce)),
            count,
            directories,
        })
    }
}

impl ApprovedCopy {
    pub(super) fn prepare_recovery(&self) -> io::Result<PathBuf> {
        self.review.cancel.check()?;
        journal::peer_storage(
            &self.review.request.destination,
            &self.review.destination,
            Some(&self.review.source),
        )
    }

    /// Save this before execution so an interrupted caller can query the job.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Requires a private, pre-existing recovery folder on the destination
    /// volume, disjoint from both roots. Errors after publication starts may
    /// leave a subset visible. Inspect the job before any further writes.
    pub fn execute(self, current: &Request, recovery: &Path) -> io::Result<CopyOutcome> {
        self.execute_with_totals(current, recovery, |_| {})
    }

    /// Reports the initial totals and each adjustment on the calling thread.
    pub fn execute_with_totals(
        self,
        current: &Request,
        recovery: &Path,
        report: impl FnMut(CopyTotals),
    ) -> io::Result<CopyOutcome> {
        self.copy(current, recovery, report, |_, _| Ok(()), || Ok(()))
    }

    #[cfg(test)]
    fn run(
        self,
        current: &Request,
        recovery: &Path,
        observe: impl FnMut(usize, &Transaction) -> io::Result<()>,
    ) -> io::Result<CopyOutcome> {
        self.copy(current, recovery, |_| {}, observe, || Ok(()))
    }

    // The observer is private; tests inject races at the actual commit boundary.
    fn copy(
        self,
        current: &Request,
        recovery: &Path,
        mut report: impl FnMut(CopyTotals),
        mut observe: impl FnMut(usize, &Transaction) -> io::Result<()>,
        before_tree_rename: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<CopyOutcome> {
        self.review.current(current).map_err(super::unpublished)?;
        #[cfg(target_os = "macos")]
        let _policy = scan::inhibit_hydration().map_err(super::unpublished)?;
        let source = &self.review.source;
        let destination = &self.review.destination;
        let private = (|| {
            source.check_identity()?;
            destination.check_identity()?;
            source.check_pair(destination)?;
            let private = journal::lock(recovery, destination)?;
            source.check_pair(&private)?;
            Ok(private)
        })()
        .map_err(super::unpublished)?;
        let totals = CopyTotals {
            entries: self.count,
            bytes: self.review.summary.bytes_to_copy,
        };
        report(totals);
        let mut work = Work {
            totals,
            missing: HashSet::new(),
            edited: HashSet::new(),
            directories: Tree::default(),
            report,
        };
        let cancel = &self.review.cancel;
        // Partial writes update the controller inside long files. At batch
        // boundaries replace the estimate with exact logical work, including
        // sparse holes, clones, aliases, retries, and omitted entries.
        let mut last = None;
        let mut progress = |phase, totals: CopyTotals, processed: u64, published| {
            let p = Progress {
                phase,
                entries: totals.entries,
                bytes: totals.bytes,
                processed: processed.min(totals.bytes),
                published,
            };
            cancel.report(p);
            let now = std::time::Instant::now();
            if last.map_or(true, |(previous, time)| {
                previous != phase || now.duration_since(time).as_millis() >= 100
            }) {
                source.report(p)?;
                last = Some((phase, now));
            }
            Ok::<_, io::Error>(())
        };
        let mut processed = 0;
        let mut published = 0;
        // Empty-source consent belongs only to a review that was empty. Keep
        // one live reviewed root child as evidence; if it disappears advance
        // the cursor, never counting a name added after the review.
        let mut roots = records(&self.review.records);
        let mut witness: Option<Record> = None;
        let mut check_nonempty = || -> io::Result<()> {
            if self.review.summary.empty_source || self.review.summary.deletions == 0 {
                return Ok(());
            }
            loop {
                cancel.check()?;
                let item = match witness.take() {
                    Some(item) => item,
                    None => roots.next().ok_or_else(|| {
                        io::Error::other("source became empty; review deletions again")
                    })??,
                };
                require(
                    item.row.path.components().count() == 1,
                    "no reviewed source names remain; review deletions again",
                )?;
                let Some(s) = &item.source else { continue };
                let present = if source.is_remote() {
                    source.present(&item.row.path, s)?
                } else {
                    scan::source_present(&source.local()?.fd, item.row.path.as_os_str(), s)?
                };
                if present {
                    witness = Some(item);
                    return Ok(());
                }
            }
        };
        let mut targets = Targets::default();
        let mut groups: HashMap<(u64, u64), Group> = HashMap::new();
        let mut metadata_names: HashMap<(u64, u64), Vec<PathBuf>> = HashMap::new();
        let mut file_index = self.directories;
        let mut writable_root = false;
        let mut deferred = Store::new();
        let mut removals = Store::new();
        let mut preflight = || -> io::Result<()> {
            let mut checked = CopyTotals {
                entries: 0,
                bytes: work.totals.bytes,
            };
            progress(Phase::Preparing, checked, 0, 0)?;
            check_nonempty()?;
            for item in checked_rows(&self.review.records, source, cancel, false) {
                cancel.check()?;
                let (item, present) = item?;
                let present = present.map(Version::strict).transpose()?;
                targets.remember(&item)?;
                if let Some(s) = item.source.as_ref().filter(|s| s.kind == Kind::Dir) {
                    work.directories.remember(&item.row.path, s)?;
                    // Moving a directory across parents can require write access
                    // to that directory. Never relax its final mode for a rename.
                    if item.row.path.parent() == Some(Path::new("")) {
                        writable_root = item.row.action == Action::Add && s.mode & 0o200 != 0;
                    }
                }
                if item.row.action == Action::Delete {
                    targets.check_extra(source, &work.directories, &item.row.path)?;
                    targets.check(destination, &item)?;
                    removals.push(item, || source.scratch(destination))?;
                } else if mutation::private_slot(&item) || mutation::in_place(&item) {
                    if let Some(s) = item
                        .source
                        .as_ref()
                        .filter(|s| s.kind == Kind::File && mutation::private_slot(&item))
                    {
                        if s.links > 1 {
                            groups
                                .entry((s.dev, s.ino))
                                .or_default()
                                .slots
                                .push((file_index, item.row.path.clone()));
                        }
                        file_index += 1;
                    }
                    if present == Some(false) || work.inputs(source).skipped(&item) {
                        work.skip(&item);
                    } else if present.is_some() || work.present(source, &item)? {
                        targets.check(destination, &item)?;
                    }
                    if mutation::in_place(&item) {
                        let old = item.destination.as_ref().unwrap();
                        if old.kind == Kind::File && old.links > 1 {
                            metadata_names
                                .entry((old.dev, old.ino))
                                .or_default()
                                .push(item.row.path.clone());
                        }
                        deferred.push(item, || source.scratch(destination))?;
                    }
                } else if present.is_none()
                    && item.row.reason == super::Reason::Special
                    && item.source.is_some()
                {
                    work.check(source, &item)?;
                }
                checked.entries += 1;
                if checked.entries % 128 == 0 {
                    progress(Phase::Preparing, checked, 0, 0)?;
                }
            }
            deferred.finish()?;
            removals.finish()?;
            source.check_identity()?;
            destination.check_identity()?;
            cancel.check()
        };
        preflight().map_err(super::unpublished)?;
        let mut tx = Transaction::begin(
            &private,
            destination,
            &self.id,
            self.count,
            &self.review,
            targets.anchors,
        )?;
        let mut staged = Store::new();
        let mut originals = Store::new();
        let mut buffers = vec![vec![0; 1024 * 1024]];
        let mut tasks = Vec::with_capacity(128);
        let mut branch = None;
        let mut sealed = None;
        let mut readonly = Vec::new();
        let mut withdrawn = HashSet::new();
        let prepared = (|| -> io::Result<()> {
            progress(Phase::Staging, work.totals, 0, 0)?;
            if let super::Scope::Selected(names) = &current.scope {
                if names.len() == 1
                    && self.directories != 0
                    && writable_root
                    && targets.anchors == 0
                    && deferred.len() == 0
                    && removals.len() == 0
                {
                    branch = Some(tree::Branch::new(&tx.dir, &names[0])?);
                }
            }
            // Parents precede children. Keep deferred entries in the spillable review.
            for kind in [Kind::Dir, Kind::File, Kind::Link] {
                if kind == Kind::Dir && self.directories == 0 {
                    continue;
                }
                if staged.len() == self.count {
                    break;
                }
                let mut rows = records(&self.review.records);
                loop {
                    // Commit a directory's skip before examining its descendants.
                    let limit = if kind == Kind::Dir { 1 } else { 128 };
                    for item in rows.by_ref() {
                        cancel.check()?;
                        let mut item = item?;
                        if mutation::private_slot(&item)
                            && item.source.as_ref().unwrap().kind == kind
                        {
                            let original = item.destination.take();
                            tasks.push(Task {
                                item,
                                original,
                                digest: None,
                                edited: false,
                                missing: false,
                            });
                            if tasks.len() == limit {
                                break;
                            }
                        }
                    }
                    if tasks.is_empty() {
                        break;
                    }
                    let batch = Staging {
                        inputs: work.inputs(source),
                        dir: &tx.dir,
                        branch: branch.as_ref(),
                        verify: current.verify_content,
                        cancel,
                    };
                    if kind == Kind::File && !groups.is_empty() {
                        for (offset, task) in tasks.iter_mut().enumerate() {
                            let s = task.item.source.as_ref().unwrap();
                            if s.links > 1 {
                                groups.get_mut(&(s.dev, s.ino)).unwrap().prepare(
                                    &batch,
                                    staged.len() + offset,
                                    task,
                                    &mut buffers[0],
                                )?;
                            }
                        }
                    }
                    if source.is_remote() && tasks.len() > 1 {
                        batch.remote_batch(staged.len(), &mut tasks)?;
                    } else if cfg!(target_os = "macos")
                        && !source.is_remote()
                        && self.review.summary.quick_mode_available
                        && kind == Kind::File
                        && tasks.len() >= 32
                        && tasks
                            .iter()
                            .all(|task| task.item.row.bytes_to_copy <= 1024 * 1024)
                    {
                        buffers.resize_with(4, || vec![0; 1024 * 1024]);
                        batch.parallel(staged.len(), &mut tasks, &mut buffers)?;
                    } else {
                        batch.run(staged.len(), &mut tasks, &mut buffers[0])?;
                    }
                    for Task {
                        item,
                        original,
                        digest,
                        edited,
                        ..
                    } in tasks.drain(..)
                    {
                        if let (Some(tree), Some(s)) = (&mut branch, &item.destination) {
                            if s.kind == Kind::Dir {
                                tree.parents.remember(&item.row.path, s)?;
                            }
                        }
                        tx.record(&item, digest, edited, original.as_ref(), branch.is_some())?;
                        if let Some(original) = original {
                            originals.push(
                                Record {
                                    destination: Some(original),
                                    ..item.clone()
                                },
                                || source.scratch(destination),
                            )?;
                        }
                        if edited {
                            work.edited.insert(item.row.path.clone());
                        }
                        if item.destination.is_none() {
                            work.skip(&item);
                        } else {
                            processed += item.row.bytes_to_copy;
                        }
                        staged.push(item, || source.scratch(destination))?;
                    }
                    progress(Phase::Staging, work.totals, processed, 0)?;
                }
            }
            originals.finish()?;
            // Remove children before parents, then restore directory metadata.
            for item in reverse(&removals).chain(reverse(&deferred)) {
                cancel.check()?;
                let item = item?;
                let mut digest = None;
                if source.is_remote()
                    && mutation::in_place(&item)
                    && !work.inputs(source).skipped(&item)
                {
                    let src = item.source.as_ref().unwrap();
                    if current.verify_content && src.kind == Kind::File {
                        let hash = source.digest(&item.row.path, src)?;
                        let out = targets.output.parent(destination, &item.row.path)?;
                        super::verify::published(
                            &out,
                            item.row.path.file_name().unwrap(),
                            item.destination.as_ref().unwrap(),
                            hash,
                            cancel,
                            &mut buffers[0],
                        )?;
                        digest = Some(hash);
                    }
                } else if !source.is_remote()
                    && current.verify_content
                    && item.source.as_ref().is_some_and(|s| s.kind == Kind::File)
                {
                    if let Some(parent) = work.inputs(source).parent(&item)? {
                        let out = targets.output.parent(destination, &item.row.path)?;
                        let name = item.row.path.file_name().unwrap();
                        digest = super::verify::content(
                            (&parent, name, item.source.as_ref().unwrap()),
                            (&out, name, item.destination.as_ref().unwrap()),
                            cancel,
                            &mut buffers[0],
                        )?;
                        if digest.is_none() {
                            work.skip(&item);
                        }
                    }
                }
                tx.record(&item, digest, false, None, false)?;
                staged.push(item, || source.scratch(destination))?;
            }
            staged.finish()?;
            require(staged.len() == self.count, "incomplete stage")?;
            tx.prepare(&private, branch.is_some())?;
            observe(0, &tx)?;
            let mut before = records(&originals);
            // Validate the complete batch before the first visible change.
            for (index, item) in checked_rows(&staged, source, cancel, true).enumerate() {
                cancel.check()?;
                let (item, present) = item?;
                let original = if mutation::swaps(&item) {
                    let old = before.next().ok_or(io::ErrorKind::UnexpectedEof)??;
                    require(old.row.path == item.row.path, "replacement order changed")?;
                    Some(old)
                } else {
                    None
                };
                if item.row.action == Action::Delete {
                    targets.check_extra(source, &work.directories, &item.row.path)?;
                    targets.check(destination, &item)?;
                } else if present == Some(Version::Edited) {
                    work.edited.insert(item.row.path.clone());
                    work.skip(&item);
                } else if present == Some(Version::Missing) || work.inputs(source).skipped(&item) {
                    work.skip(&item);
                } else if present.is_some() || work.publishable(source, &item)? {
                    targets.check(destination, original.as_ref().unwrap_or(&item))?;
                }
                if mutation::private_slot(&item) {
                    if let Some(expected) = &item.destination {
                        if let Some(tree) = &mut branch {
                            if !work.missing.contains(&item.row.path) {
                                tree.validate_child(&item.row.path, expected)?;
                            }
                        } else {
                            tx.check_slot(index, expected)?;
                        }
                    }
                }
            }
            if let Some(tree) = &branch {
                // Children have no public names yet. Remove only exact
                // withdrawn slots, then check every directory's inventory
                // and restore its metadata from the leaves up.
                if !work.missing.is_empty() {
                    for group in groups.values() {
                        group.remove_links(
                            &tx.dir,
                            Some(tree),
                            Some(&work.missing),
                            &mut withdrawn,
                        )?;
                    }
                    for item in reverse(&staged) {
                        cancel.check()?;
                        let item = item?;
                        if let Some(s) = item.destination.filter(|_| {
                            work.missing.contains(&item.row.path)
                                && !withdrawn.contains(&item.row.path)
                        }) {
                            tree.remove(&item.row.path, &s)?;
                            withdrawn.insert(item.row.path);
                        }
                    }
                }
                let mut end = self.directories;
                while end > 0 {
                    let start = end.saturating_sub(256);
                    for item in staged.page(start, end - start)?.into_iter().rev() {
                        cancel.check()?;
                        if !work.missing.contains(&item.row.path) {
                            let live = tree.seal(
                                &item.row.path,
                                item.destination.as_ref().unwrap(),
                                item.source.as_ref().unwrap(),
                            )?;
                            if live.mode & 0o200 == 0 {
                                readonly.push((item.row.path.clone(), live.clone()));
                            }
                            if item.row.path == Path::new(&tree.name) {
                                sealed = Some(live);
                            }
                        }
                    }
                    end = start;
                }
                tree.check(&tx.dir, usize::from(sealed.is_some()))?;
                rustix::fs::fsync(&tree.base)?;
                tx.seal_tree(&withdrawn, &work.edited)?;
            }
            check_nonempty()?;
            source.check_identity()?;
            destination.check_identity()?;
            progress(Phase::Publishing, work.totals, work.totals.bytes, 0)?;
            cancel.check()
        })();
        if let Err(stop) = prepared {
            // Workers have joined. Only remove names whose exact versions we
            // recorded, even when a worker failed partway through its batch.
            let cleanup = (|| {
                tx.check_location(&private)?;
                if let Some(tree) = &branch {
                    tree.unseal(&readonly)?;
                }
                for group in groups.values() {
                    group.remove_links(&tx.dir, branch.as_ref(), None, &mut withdrawn)?;
                }
                let indices = (0..staged.len() + tasks.len()).rev();
                let rest = tasks.into_iter().rev().map(|t| Ok(t.item));
                for (index, item) in indices.zip(rest.chain(reverse(&staged))) {
                    let item = item?;
                    if !mutation::private_slot(&item) || withdrawn.contains(&item.row.path) {
                        continue;
                    }
                    if let Some(s) = item.destination {
                        if let Some(tree) = &branch {
                            tree.remove(&item.row.path, &s)?;
                        } else {
                            stage::remove_new_slot(&tx.dir, OsStr::new(&index.to_string()), &s)?;
                        }
                    }
                }
                if let Some(tree) = &branch {
                    tree.remove_empty(&tx.dir)?;
                }
                tx.discard(&private)
            })();
            if let Err(cleanup) = cleanup {
                return Err(io::Error::new(
                    stop.kind(),
                    format!(
                        "{stop}; preserve private preparation {}: {cleanup}",
                        tx.name
                    ),
                ));
            }
            return Err(super::unpublished(stop));
        }
        tx.activate(&private)?;
        if let Some(mut tree) = branch {
            tree.check(&tx.dir, usize::from(sealed.is_some()))?;
            if let Some(expected) = &sealed {
                let root = staged
                    .page(0, 1)?
                    .pop()
                    .ok_or(io::ErrorKind::UnexpectedEof)?;
                require(
                    root.row.path == Path::new(&tree.name),
                    "unexpected tree root",
                )?;
                before_tree_rename()?;
                if work.publishable(source, &root)? {
                    destination.check_identity()?;
                    require(
                        scan::lookup(&tree.base, &tree.name)? == *expected,
                        "private root changed",
                    )?;
                    cancel.check()?;
                    stage::publish_new(
                        &tx.dir,
                        &tree.base,
                        &tree.name,
                        expected,
                        &destination.fd,
                        &tree.name,
                    )?;
                    published = work.totals.entries;
                    observe(published, &tx)?;
                    let live = scan::lookup(&destination.fd, &tree.name)?;
                    require(
                        live == Stamp {
                            ctime: live.ctime,
                            ..expected.clone()
                        },
                        "published tree changed",
                    )?;
                    targets.output = std::mem::take(&mut tree.parents);
                } else {
                    tree.check(&tx.dir, 1)?;
                    require(
                        scan::lookup(&tree.base, &tree.name)? == *expected,
                        "private root changed",
                    )?;
                    tx.withdraw_tree(&private, &self.id)?;
                    tree.unseal(&readonly)?;
                    for group in groups.values() {
                        group.remove_links(&tx.dir, Some(&tree), None, &mut withdrawn)?;
                    }
                    for item in reverse(&staged) {
                        let item = item?;
                        if let Some(s) = &item.destination {
                            if !withdrawn.contains(&item.row.path) {
                                tree.remove(&item.row.path, s)?;
                            }
                        }
                        work.skip(&item);
                    }
                }
            }
            for (index, item) in records(&staged).enumerate() {
                let item = item?;
                let live = item
                    .destination
                    .as_ref()
                    .filter(|_| !work.missing.contains(&item.row.path));
                tx.installed(index, live, work.edited.contains(&item.row.path), None)?;
            }
            if sealed.is_some() && published == 0 {
                tree.check(&tx.dir, 0)?;
                tx.flush_tree()?;
                tx.activate(&private)?;
            }
            tree.remove_empty(&tx.dir)?;
        } else {
            let mut before = records(&originals);
            let mut applied_metadata = HashMap::new();
            for (index, item) in records(&staged).enumerate() {
                let item = item?;
                let name = item.row.path.file_name().unwrap();
                progress(Phase::Publishing, work.totals, work.totals.bytes, published)?;
                cancel.check()?;
                // Every remote source request checks the pinned root itself.
                if !source.is_remote() {
                    source.check_identity()?;
                }
                destination.check_identity()?;
                let original = if mutation::swaps(&item) {
                    let old = before.next().ok_or(io::ErrorKind::UnexpectedEof)??;
                    require(old.row.path == item.row.path, "replacement order changed")?;
                    Some(old)
                } else {
                    None
                };
                if item.row.action == Action::Delete {
                    targets.check_extra(source, &work.directories, &item.row.path)?;
                    check_nonempty()?;
                    let parent = targets.output.parent(destination, &item.row.path)?;
                    let old = mutation::displace(
                        &parent,
                        name,
                        item.destination.as_ref().unwrap(),
                        &tx.dir,
                        &index.to_string(),
                        true,
                        cancel,
                    )?;
                    observe(index + 1, &tx)?;
                    journal::absent(&parent, name)?;
                    tx.installed(index, Some(&old), false, Some(&parent))?;
                    published += 1;
                    tx.retire(index, &item, old, || source.scratch(destination))?;
                    continue;
                }
                if mutation::in_place(&item) {
                    let old = item.destination.as_ref().unwrap();
                    let key = (old.dev, old.ino);
                    if let Some(live) = applied_metadata.get(&key) {
                        // The first write has already changed this name too.
                        let parent = targets.output.parent(destination, &item.row.path)?;
                        require(
                            scan::lookup(&parent, name)? == *live,
                            "metadata alias changed",
                        )?;
                        observe(index + 1, &tx)?;
                        tx.installed(index, Some(live), false, None)?;
                        published += 1;
                        continue;
                    }
                    if let Some(paths) = metadata_names.remove(&key) {
                        // A rename out of scope need not change the link count.
                        // Recheck every reviewed name immediately before writing.
                        require(paths.len() as u64 == old.links, "incomplete metadata group")?;
                        let mut alias = item.clone();
                        for path in paths {
                            cancel.check()?;
                            alias.row.path = path;
                            require(work.check(source, &alias)?, "metadata source alias changed")?;
                            targets.check(destination, &alias)?;
                        }
                    }
                }
                if !work.publishable(source, &item)? {
                    require(
                        !item
                            .destination
                            .as_ref()
                            .is_some_and(|s| s.kind == Kind::File && s.links > 1),
                        "hard-link group changed during publication",
                    )?;
                    if mutation::private_slot(&item) {
                        if let Some(expected) = &item.destination {
                            stage::remove_new_slot(
                                &tx.dir,
                                OsStr::new(&index.to_string()),
                                expected,
                            )?;
                        }
                    }
                    tx.installed(index, None, work.edited.contains(&item.row.path), None)?;
                    continue;
                }
                let expected = item.destination.as_ref().unwrap();
                let parent = targets.output.parent(destination, &item.row.path)?;
                if mutation::in_place(&item) {
                    cancel.check()?;
                    let input = if source.is_remote() {
                        None
                    } else {
                        Some(work.directories.parent(source.local()?, &item.row.path)?)
                    };
                    let live = mutation::metadata(
                        input.as_deref(),
                        &parent,
                        name,
                        item.source.as_ref().unwrap(),
                        expected,
                        |file| {
                            source.apply_metadata(
                                &item.row.path,
                                item.source.as_ref().unwrap(),
                                file,
                                expected.links,
                                cancel,
                            )
                        },
                    )?;
                    if live.kind == Kind::File && live.links > 1 {
                        applied_metadata.insert((live.dev, live.ino), live.clone());
                    }
                    observe(index + 1, &tx)?;
                    tx.installed(index, Some(&live), false, None)?;
                    published += 1;
                    continue;
                }
                let source_version = item.source.as_ref().unwrap();
                let group = groups.get_mut(&(source_version.dev, source_version.ino));
                let checked = group
                    .as_ref()
                    .and_then(|g| g.latest.as_ref())
                    .unwrap_or(expected);
                let slot = tx.check_slot(index, checked)?;
                cancel.check()?;
                if let Some(original) = original {
                    let old = mutation::displace(
                        &parent,
                        name,
                        tx.previous(original.destination.as_ref().unwrap()),
                        &tx.dir,
                        &slot,
                        false,
                        cancel,
                    )?;
                    tx.retire(index, &item, old, || source.scratch(destination))?;
                } else {
                    stage::publish_new(
                        &tx.dir,
                        &tx.dir,
                        OsStr::new(&slot),
                        expected,
                        &parent,
                        name,
                    )?;
                }
                observe(index + 1, &tx)?;
                let live = scan::lookup(&parent, name)?;
                let mut installed = expected.clone();
                installed.ctime = live.ctime; // rename changes ctime
                require(live == installed, "published object changed")?;
                if let Some(group) = group {
                    group.latest = Some(live.clone());
                }
                if expected.kind == Kind::Dir {
                    targets.output.remember(&item.row.path, expected)?;
                }
                tx.installed(index, Some(&live), false, Some(&parent))?;
                published += 1;
            }
            // Apply restrictive modes and restore reviewed directory mtimes last.
            // Read the directory prefix in reverse pages so descendants finish first.
            let mut end = self.directories;
            while end > 0 {
                let start = end.saturating_sub(256);
                for item in staged.page(start, end - start)?.into_iter().rev() {
                    cancel.check()?;
                    let path = &item.row.path;
                    if !work.missing.contains(path) {
                        destination.check_identity()?;
                        let parent = targets.output.parent(destination, path)?;
                        tree::finalize(
                            &parent,
                            path.file_name().unwrap(),
                            item.destination.as_ref().unwrap(),
                            item.source.as_ref().unwrap(),
                        )?;
                    }
                }
                end = start;
            }
        }
        source.check_identity()?;
        destination.check_identity()?;
        cancel.check()?;
        let mut remaining = self.count;
        let mut rereads = Vec::new();
        progress(Phase::Verifying, work.totals, work.totals.bytes, published)?;
        with_final_rows(&staged, source, cancel, current.mode, |reviewed| {
            tx.finish(
                &private,
                destination,
                &self.id,
                work.totals,
                |name, expected, skipped, digest| {
                    cancel.check()?;
                    let (item, present) = reviewed.next().ok_or(io::ErrorKind::UnexpectedEof)??;
                    remaining = remaining.checked_sub(1).ok_or(io::ErrorKind::InvalidData)?;
                    require(
                        item.row.path.as_os_str() == name
                            && item.destination.as_ref() == expected
                            && skipped == work.missing.contains(&item.row.path),
                        "journal no longer matches the approved copy",
                    )?;
                    if item.row.action == Action::Delete {
                        targets.check_extra(source, &work.directories, &item.row.path)?;
                    } else if !skipped {
                        if current.verify_content
                            && item.source.as_ref().unwrap().kind == Kind::File
                        {
                            let (hash, ctime) = digest
                                .ok_or_else(|| io::Error::other("missing verification evidence"))?;
                            let mut installed = expected.unwrap().clone();
                            if mutation::in_place(&item) {
                                let s = item.source.as_ref().unwrap();
                                installed.mode = s.mode;
                                installed.mtime = s.mtime;
                            }
                            installed.ctime = ctime;
                            let initial = item.source.as_ref().unwrap();
                            if let Some(live) = groups
                                .get(&(initial.dev, initial.ino))
                                .and_then(|g| g.latest.as_ref())
                            {
                                installed.ctime = live.ctime;
                            }
                            if installed.size <= 65_536 {
                                rereads.push(super::verify::Reread {
                                    path: item.row.path.clone(),
                                    expected: installed,
                                    digest: hash,
                                });
                            } else {
                                let parent = targets.output.parent(destination, &item.row.path)?;
                                super::verify::published(
                                    &parent,
                                    item.row.path.file_name().unwrap(),
                                    &installed,
                                    hash,
                                    cancel,
                                    &mut buffers[0],
                                )?;
                            }
                        }
                        // A verified publication still counts if its source was later removed.
                        if let Some(version) = present {
                            version.strict()?;
                        } else {
                            work.check(source, &item)?;
                        }
                    }
                    if rereads.len() == 128 || (remaining == 0 && !rereads.is_empty()) {
                        super::verify::reread(
                            &mut rereads,
                            &targets.output,
                            destination,
                            cancel,
                            &mut buffers,
                        )?;
                    }
                    Ok(())
                },
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::Cancellation;
    use crate::sync::{inspect_copy, is_unpublished, Scope};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    fn fixture(base: &Path) -> io::Result<(Request, PathBuf)> {
        let mut request = Request::new(base.join("in"), base.join("out"), Scope::All);
        request.mode = Mode::Copy;
        let recovery = base.join("private");
        for path in [&request.source, &request.destination, &recovery] {
            fs::create_dir(path)?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
        for name in ["a", "b"] {
            fs::write(request.source.join(name), name)?;
        }
        Ok((request, recovery))
    }

    fn selected_tree(base: &Path) -> io::Result<(Request, PathBuf)> {
        let (mut req, recovery) = fixture(base)?;
        req.scope = Scope::Selected(vec!["tree".into()]);
        req.verify_content = true;
        let dir = req.source.join("tree/sub");
        fs::create_dir_all(&dir)?;
        for i in 0..140 {
            fs::write(dir.join(i.to_string()), i.to_string())?;
        }
        std::os::unix::fs::symlink("../missing//target", dir.join("link"))?;
        Ok((req, recovery))
    }

    #[test]
    fn final_checks_preserve_order_bound_prefetch_and_stop_on_error() -> io::Result<()> {
        use std::io::{Cursor, Read};
        use std::sync::{Arc, Mutex};
        struct Input(Arc<Mutex<Cursor<Vec<u8>>>>);
        impl Read for Input {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.0.lock().unwrap().read(buf)
            }
        }

        let temp = tempfile::tempdir()?;
        let (req, _) = fixture(&temp.path().canonicalize()?)?;
        let review = req.compare(&Cancellation::default())?;
        let mut item = review.records.page(0, 1)?.pop().unwrap();
        item.destination = item.source.clone();
        let mut staged = Store::new();
        let mut data = Vec::new();
        for i in 0..267 {
            item.row.path = i.to_string().into();
            staged.push(item.clone(), tempfile::tempfile)?;
            if i % 128 == 0 {
                data.extend_from_slice(b"STAT");
                data.push((267 - i).min(128) as u8);
            }
            data.push((i % 3) as u8);
        }
        staged.finish()?;
        for case in ["complete", "stop", "cancel", "truncated", "invalid"] {
            let mut replies = data.clone();
            match case {
                "truncated" => replies.truncate(203),
                "invalid" => replies[203] = 3,
                _ => {}
            }
            let input = Arc::new(Mutex::new(Cursor::new(replies)));
            let source = Source::fixture(review.source.initial().clone(), Input(input.clone()));
            let cancel = Cancellation::default();
            if case == "cancel" {
                cancel.cancel();
            }
            let mut count = 0;
            let result = with_final_rows(&staged, &source, &cancel, Mode::Copy, |rows| {
                for row in rows {
                    let (item, version) = row?;
                    assert_eq!(item.row.path, PathBuf::from(count.to_string()));
                    assert_eq!(version.unwrap() as usize, count % 3);
                    count += 1;
                    if case == "stop" {
                        return Err(io::ErrorKind::BrokenPipe.into());
                    }
                }
                Ok(())
            });
            let consumed = input.lock().unwrap().position();
            let (expected, error) = match case {
                "complete" => {
                    assert_eq!(consumed, data.len() as u64);
                    (267, None)
                }
                "stop" => {
                    assert!((133..=266).contains(&consumed));
                    (1, Some(io::ErrorKind::BrokenPipe))
                }
                "cancel" => {
                    assert_eq!(consumed, 0);
                    (0, Some(io::ErrorKind::Interrupted))
                }
                "truncated" => (128, Some(io::ErrorKind::UnexpectedEof)),
                "invalid" => (128, Some(io::ErrorKind::InvalidData)),
                _ => unreachable!(),
            };
            assert_eq!(result.err().map(|e| e.kind()), error);
            assert_eq!(count, expected);
        }
        Ok(())
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn protected_directory_publication_and_cancel() -> io::Result<()> {
        use std::process::Command;
        struct ClearAcl(PathBuf);
        impl Drop for ClearAcl {
            fn drop(&mut self) {
                for path in ["in/tree", "out/tree"] {
                    if let Ok(file) = fs::File::open(self.0.join(path)) {
                        let _ = stage::metadata::darwin::Acl::install(None, &file);
                    }
                }
            }
        }
        for selected in [true, false] {
            for stop in [true, false] {
                let temp = tempfile::tempdir()?;
                let base = temp.path().canonicalize()?;
                let _cleanup = ClearAcl(base.clone());
                let (mut req, recovery) = selected_tree(&base)?;
                if !selected {
                    req.scope = Scope::All;
                }
                let src = req.source.join("tree");
                let dst = req.destination.join("tree");
                assert!(Command::new("/bin/chmod")
                    .args(["+a", "everyone deny delete"])
                    .arg(&src)
                    .status()?
                    .success());
                let cancel = Cancellation::default();
                let copy = req.compare(&cancel)?.approve_copy(&req)?;
                let id = copy.id().to_owned();
                let result = copy.run(&req, &recovery, |at, _| {
                    if at == 0 && stop {
                        cancel.cancel();
                    }
                    Ok(())
                });
                let acl = |path: &Path| -> io::Result<_> {
                    stage::metadata::darwin::Acl::read(&fs::File::open(path)?)?
                        .ok_or_else(|| io::Error::other("missing directory ACL"))?
                        .bytes()
                };
                assert!(acl(&src).is_ok());
                if stop {
                    let error = result.unwrap_err();
                    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
                    assert_eq!(fs::read_dir(&recovery)?.count(), 0, "{error}");
                    assert!(!dst.try_exists()?);
                } else {
                    let receipt = result?;
                    assert!(receipt.complete());
                    assert_eq!(inspect_copy(&req.destination, &recovery, &id)?, receipt);
                    assert_eq!(acl(&src)?, acl(&dst)?);
                    assert_eq!(fs::read(dst.join("sub/99"))?, b"99");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn multi_root_cancel_before_next_hard_link_batch() -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        for substitute in [None, Some("alias"), Some("intent")] {
            let temp = tempfile::tempdir()?;
            let (mut req, recovery) = fixture(&temp.path().canonicalize()?)?;
            req.scope = Scope::Selected(vec!["left".into(), "right".into()]);
            let left = req.source.join("left");
            fs::create_dir(&left)?;
            fs::create_dir(req.source.join("right"))?;
            for i in 0..126 {
                fs::write(left.join(i.to_string()), b"data")?;
            }
            fs::hard_link(left.join("0"), req.source.join("right/alias"))?;
            for name in ["a", "b"] {
                fs::rename(req.source.join(name), left.join(name))?;
            }
            let cancel = Cancellation::default();
            let job = req.compare(&cancel)?.approve_copy(&req)?;
            let count = job.count;
            let dir = recovery.join(format!(".whisk-preparing-{}", job.id()));
            let alias = dir.join((count - 1).to_string());
            let replacement = substitute.map(|name| {
                if name == "alias" {
                    alias.clone()
                } else {
                    dir.join(name)
                }
            });
            // Missing b triggers a totals callback after a passed preflight.
            // Missing a then triggers one inside the first 128-file batch,
            // with right/alias already linked but its row still unread.
            fs::remove_file(left.join("b"))?;
            let error = job
                .execute_with_totals(&req, &recovery, |totals| match count - totals.entries {
                    1 => {
                        let p = cancel.progress();
                        assert_eq!(p.phase, Phase::Preparing);
                        assert_eq!((p.entries, p.published), (128, 0));
                        fs::remove_file(left.join("a")).unwrap();
                    }
                    2 => {
                        assert_eq!(cancel.progress().phase, Phase::Staging);
                        assert_eq!(fs::metadata(&alias).unwrap().nlink(), 2);
                        if let Some(path) = &replacement {
                            fs::remove_file(path).unwrap();
                            fs::write(path, b"preserve").unwrap();
                        }
                        cancel.cancel();
                    }
                    _ => {}
                })
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted);
            assert_eq!(fs::read_dir(&req.destination)?.count(), 0);
            if let Some(path) = &replacement {
                assert_eq!(fs::read(path)?, b"preserve");
                assert!(dir.join("intent").is_file());
                assert!(dir.join("installed").is_file());
            } else {
                assert_eq!(fs::read_dir(&recovery)?.count(), 0, "{error}");
            }
            assert_eq!(is_unpublished(&error), replacement.is_none());
            let retry = req.compare(&Cancellation::default())?.approve_copy(&req)?;
            assert!(retry.execute(&req, &recovery)?.complete());
            let leader = fs::metadata(req.destination.join("left/0"))?;
            let other = req.destination.join("right/alias");
            assert_eq!(fs::read(&other)?, b"data");
            assert_eq!(
                (leader.ino(), leader.nlink()),
                (fs::metadata(other)?.ino(), 2)
            );
            assert_ne!(leader.ino(), fs::metadata(left.join("0"))?.ino());
            if let Some(path) = replacement {
                assert_eq!(fs::read(path)?, b"preserve");
            }
        }
        Ok(())
    }

    #[test]
    fn selected_tree_linked_across_batches_publishes_once() -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        for mode in [Mode::Copy, Mode::Update, Mode::Mirror] {
            let temp = tempfile::tempdir()?;
            let (mut req, recovery) = selected_tree(&temp.path().canonicalize()?)?;
            req.mode = mode;
            let file = req.source.join("tree/sub/99");
            fs::hard_link(&file, req.source.join("tree/first"))?;
            fs::hard_link(&file, req.source.join("outside"))?;
            let review = req.compare(&Cancellation::default())?;
            let job = if mode == Mode::Copy {
                review.approve_copy(&req)?
            } else {
                review.approve_sync(&req, SyncAuthorization::default())?
            };
            let id = job.id().to_owned();
            let receipt = job.run(&req, &recovery, |at, _| {
                if at > 0 {
                    assert_eq!(at, 144);
                    let first = fs::metadata(req.destination.join("tree/first"))?;
                    let other = fs::metadata(req.destination.join("tree/sub/99"))?;
                    assert_eq!((first.ino(), first.nlink()), (other.ino(), 2));
                    assert_ne!(first.ino(), fs::metadata(&file)?.ino());
                }
                Ok(())
            })?;
            assert!(receipt.complete());
            assert_eq!(inspect_copy(&req.destination, &recovery, &id)?, receipt);
        }
        Ok(())
    }

    #[test]
    fn selected_tree_linked_cleanup_and_interruption() -> io::Result<()> {
        for case in ["cancel", "withdraw", "partial", "substitute", "interrupt"] {
            let temp = tempfile::tempdir()?;
            let (req, recovery) = selected_tree(&temp.path().canonicalize()?)?;
            fs::hard_link(
                req.source.join("tree/sub/99"),
                req.source.join("tree/first"),
            )?;
            let cancel = Cancellation::default();
            let job = req.compare(&cancel)?.approve_copy(&req)?;
            let id = job.id().to_owned();
            let private = recovery.join(format!(".whisk-preparing-{id}/tree/tree/first"));
            let result = job.run(&req, &recovery, |at, _| {
                if at == 0 {
                    match case {
                        "cancel" => cancel.cancel(),
                        "withdraw" => {
                            fs::rename(req.source.join("tree"), temp.path().join("aside"))?
                        }
                        "partial" => {
                            fs::rename(req.source.join("tree/sub"), temp.path().join("aside"))?
                        }
                        "substitute" => {
                            fs::remove_file(&private)?;
                            fs::write(&private, b"preserve")?;
                        }
                        _ => {}
                    }
                } else if case == "interrupt" {
                    return Err(io::Error::other("interrupted"));
                }
                Ok(())
            });
            if case == "interrupt" {
                assert!(result.is_err());
                let inspect = || inspect_copy(&req.destination, &recovery, &id);
                let receipt = inspect()?;
                assert!(receipt.pending);
                assert_eq!((receipt.published, receipt.uncertain), (144, 0));
                let path = req.destination.join("tree/first");
                let time = filetime::FileTime::from_last_modification_time(&fs::metadata(&path)?);
                fs::write(&path, b"00")?;
                filetime::set_file_mtime(path, time)?;
                assert!(inspect()?.uncertain > 0);
                continue;
            }
            assert!(!req.destination.join("tree").exists());
            if case == "withdraw" {
                let receipt = result?;
                assert!(receipt.complete());
                assert_eq!((receipt.published, receipt.skipped.len()), (0, 144));
                assert_eq!(inspect_copy(&req.destination, &recovery, &id)?, receipt);
            } else {
                assert!(result.is_err());
                if case == "substitute" {
                    assert_eq!(fs::read(private)?, b"preserve");
                } else {
                    assert_eq!(fs::read_dir(&recovery)?.count(), 0);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn selected_tree_first_visible_name_is_complete() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let (req, recovery) = selected_tree(&temp.path().canonicalize()?)?;
        let copy = req.compare(&Cancellation::default())?.approve_copy(&req)?;
        let id = copy.id().to_owned();
        let dst = req.destination.join("tree/sub");
        let mut observed = false;
        let receipt = copy.run(&req, &recovery, |at, _| {
            if at == 0 {
                assert!(!req.destination.join("tree").try_exists()?);
                fs::remove_file(req.source.join("tree/sub/5"))?;
            } else {
                assert!(!observed);
                observed = true;
                assert!(dst.is_dir(), "published an incomplete tree");
                assert_eq!(fs::read_dir(&dst)?.count(), 140);
                assert!(!dst.join("5").try_exists()?);
                assert_eq!(fs::read(dst.join("139"))?, b"139");
                assert_eq!(
                    fs::read_link(dst.join("link"))?,
                    Path::new("../missing//target")
                );
            }
            Ok(())
        })?;
        assert!(observed && receipt.complete());
        assert_eq!(receipt.published, 142);
        assert_eq!(receipt.skipped.len(), 1);
        assert_eq!(receipt.skipped[0].path, Path::new("tree/sub/5"));
        assert_eq!(inspect_copy(&req.destination, &recovery, &id)?, receipt);
        Ok(())
    }

    #[test]
    fn selected_tree_rejects_unreviewed_private_names_and_substitutions() -> io::Result<()> {
        for replace in [false, true] {
            let temp = tempfile::tempdir()?;
            let (req, recovery) = selected_tree(&temp.path().canonicalize()?)?;
            let copy = req.compare(&Cancellation::default())?.approve_copy(&req)?;
            let folder = recovery.join(format!(".whisk-preparing-{}/tree/tree/sub", copy.id()));
            let child = folder.join(if replace { "9" } else { "unexpected" });
            let result = copy.run(&req, &recovery, |at, _| {
                assert_eq!(at, 0);
                if replace {
                    fs::remove_file(&child)?;
                }
                fs::write(&child, b"preserve")
            });
            assert!(result.is_err());
            assert!(!req.destination.join("tree").try_exists()?);
            assert!(!recovery.join(".whisk-transaction").try_exists()?);
            assert_eq!(fs::read(child)?, b"preserve");
        }
        Ok(())
    }

    #[test]
    fn selected_tree_cancel_and_vanished_subtree_are_accounted() -> io::Result<()> {
        for target in ["cancel", "tree/sub", "tree"] {
            let temp = tempfile::tempdir()?;
            let (req, recovery) = selected_tree(&temp.path().canonicalize()?)?;
            let cancel = Cancellation::default();
            let copy = req.compare(&cancel)?.approve_copy(&req)?;
            let id = copy.id().to_owned();
            let result = copy.run(&req, &recovery, |at, _| {
                if at == 0 {
                    if target == "cancel" {
                        cancel.cancel();
                    } else {
                        fs::rename(req.source.join(target), temp.path().join("aside"))?;
                    }
                }
                Ok(())
            });
            if target == "cancel" {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
                assert_eq!(fs::read_dir(&recovery)?.count(), 0);
            } else {
                let receipt = result?;
                let kept = usize::from(target == "tree/sub");
                assert_eq!(
                    (receipt.published, receipt.skipped.len()),
                    (kept, 143 - kept)
                );
                assert_eq!(receipt.published_bytes, 0);
                assert_eq!(inspect_copy(&req.destination, &recovery, &id)?, receipt);
            }
            assert_eq!(
                req.destination.join("tree").try_exists()?,
                target == "tree/sub"
            );
            assert!(!req.destination.join("tree/sub").try_exists()?);
        }
        Ok(())
    }

    #[test]
    fn read_only_selected_root_publishes_with_exact_permissions() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let (req, recovery) = selected_tree(&temp.path().canonicalize()?)?;
        let source = req.source.join("tree");
        fs::set_permissions(&source, fs::Permissions::from_mode(0o555))?;
        let copy = req.compare(&Cancellation::default())?.approve_copy(&req)?;
        let id = copy.id().to_owned();
        let result = copy.execute(&req, &recovery);
        fs::set_permissions(&source, fs::Permissions::from_mode(0o755))?;
        let receipt = result?;
        let target = req.destination.join("tree");
        assert_eq!(fs::metadata(&target)?.permissions().mode() & 0o7777, 0o555);
        assert!(receipt.complete());
        assert_eq!(receipt.published, 143);
        assert_eq!(fs::read(target.join("sub/139"))?, b"139");
        assert_eq!(inspect_copy(&req.destination, &recovery, &id)?, receipt);
        fs::set_permissions(target, fs::Permissions::from_mode(0o755))?;
        Ok(())
    }

    #[test]
    fn selected_tree_lost_after_sealing_read_only_directories() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let (req, recovery) = selected_tree(&temp.path().canonicalize()?)?;
        let source = req.source.join("tree");
        let aside = req.source.join("aside");
        fs::set_permissions(source.join("sub"), fs::Permissions::from_mode(0o555))?;
        let copy = req.compare(&Cancellation::default())?.approve_copy(&req)?;
        let id = copy.id().to_owned();
        let receipt = copy.copy(
            &req,
            &recovery,
            |_| {},
            |_, _| Ok(()),
            || {
                fs::rename(&source, &aside)?;
                fs::set_permissions(aside.join("sub"), fs::Permissions::from_mode(0o755))?;
                Ok(())
            },
        )?;
        assert!(receipt.complete());
        assert_eq!(
            (
                receipt.published,
                receipt.published_bytes,
                receipt.skipped.len()
            ),
            (0, 0, 143)
        );
        assert!(!req.destination.join("tree").try_exists()?);
        assert_eq!(inspect_copy(&req.destination, &recovery, &id)?, receipt);
        Ok(())
    }

    #[test]
    fn selected_tree_withdrawal_preserves_preparation_and_reactivates_only_with_skips(
    ) -> io::Result<()> {
        for tamper in [true, false] {
            let temp = tempfile::tempdir()?;
            let (req, recovery) = selected_tree(&temp.path().canonicalize()?)?;
            let source = req.source.join("tree");
            let aside = req.source.join("aside");
            fs::set_permissions(source.join("sub"), fs::Permissions::from_mode(0o555))?;
            let cancel = Cancellation::default();
            let copy = req.compare(&cancel)?.approve_copy(&req)?;
            let id = copy.id().to_owned();
            let active = recovery.join(".whisk-transaction");
            let preparing = recovery.join(format!(".whisk-preparing-{id}"));
            let err = copy
                .copy(
                    &req,
                    &recovery,
                    |totals| {
                        if totals.entries == 0 {
                            cancel.cancel();
                        }
                    },
                    |_, _| Ok(()),
                    || {
                        fs::rename(&source, &aside)?;
                        fs::set_permissions(aside.join("sub"), fs::Permissions::from_mode(0o755))?;
                        if tamper {
                            fs::set_permissions(
                                active.join("tree/tree/sub"),
                                fs::Permissions::from_mode(0o750),
                            )?;
                        }
                        Ok(())
                    },
                )
                .unwrap_err();
            assert!(!req.destination.join("tree").try_exists()?);
            if tamper {
                assert!(err.to_string().contains("directory changed"));
                assert!(!active.try_exists()?);
                let kept = preparing.join("tree/tree/sub");
                assert_eq!(fs::metadata(&kept)?.permissions().mode() & 0o777, 0o750);
                assert_eq!(fs::read(kept.join("7"))?, b"7");
                assert!(inspect_copy(&req.destination, &recovery, &id).is_err());
            } else {
                assert_eq!(err.kind(), io::ErrorKind::Interrupted);
                assert!(!preparing.try_exists()?);
                let out = inspect_copy(&req.destination, &recovery, &id)?;
                assert!(out.pending && !out.complete());
                assert_eq!((out.planned, out.published, out.uncertain), (0, 0, 0));
                assert_eq!(out.skipped.len(), 143);
                crate::sync::acknowledge_interrupted_copy(&req.destination, &recovery, &id, &out)?;
            }
        }
        Ok(())
    }

    #[test]
    fn interrupted_selected_tree_requires_sealed_directory_metadata() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let (req, recovery) = selected_tree(&temp.path().canonicalize()?)?;
        fs::set_permissions(
            req.source.join("tree/sub"),
            fs::Permissions::from_mode(0o755),
        )?;
        let copy = req.compare(&Cancellation::default())?.approve_copy(&req)?;
        let id = copy.id().to_owned();
        let result = copy.run(&req, &recovery, |at, _| {
            if at > 0 {
                fs::set_permissions(
                    req.destination.join("tree/sub"),
                    fs::Permissions::from_mode(0o700),
                )?;
                return Err(io::Error::other("interrupted"));
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err().to_string(), "interrupted");
        let outcome = inspect_copy(&req.destination, &recovery, &id)?;
        assert_eq!(outcome.uncertain, 1);
        assert!(crate::sync::acknowledge_interrupted_copy(
            &req.destination,
            &recovery,
            &id,
            &outcome
        )
        .is_err());
        Ok(())
    }

    #[test]
    fn selected_tree_interrupted_with_late_skip() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let (req, recovery) = selected_tree(&temp.path().canonicalize()?)?;
        let copy = req.compare(&Cancellation::default())?.approve_copy(&req)?;
        let id = copy.id().to_owned();
        let error = copy
            .run(&req, &recovery, |at, _| {
                if at == 0 {
                    fs::remove_file(req.source.join("tree/sub/5"))
                } else {
                    Err(io::Error::other("lost acknowledgment"))
                }
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "lost acknowledgment");
        let visible = inspect_copy(&req.destination, &recovery, &id)?;
        assert_eq!(
            (visible.published, visible.uncertain, visible.skipped.len()),
            (142, 0, 1)
        );
        // Recreate the state directly before the exclusive rename.
        let staged = recovery.join(".whisk-transaction/tree/tree");
        fs::rename(req.destination.join("tree"), &staged)?;
        let private = inspect_copy(&req.destination, &recovery, &id)?;
        assert_eq!(
            (private.staged, private.uncertain, private.skipped.len()),
            (142, 0, 1)
        );
        assert!(crate::sync::acknowledge_interrupted_copy(
            &req.destination,
            &recovery,
            &id,
            &visible
        )
        .is_err());
        fs::write(staged.join("sub/unexpected"), b"keep")?;
        assert!(crate::sync::acknowledge_interrupted_copy(
            &req.destination,
            &recovery,
            &id,
            &private
        )
        .is_err());
        assert_eq!(fs::read(staged.join("sub/unexpected"))?, b"keep");
        Ok(())
    }

    #[test]
    fn selected_tree_interruption_on_either_side_of_rename() -> io::Result<()> {
        for visible in [false, true] {
            let temp = tempfile::tempdir()?;
            let (req, recovery) = selected_tree(&temp.path().canonicalize()?)?;
            let copy = req.compare(&Cancellation::default())?.approve_copy(&req)?;
            let id = copy.id().to_owned();
            let err = copy
                .run(&req, &recovery, |at, _| {
                    if at == 0 && !visible {
                        // A late occupant must survive even if it arrives after preflight.
                        fs::write(req.destination.join("tree"), b"late")?;
                    }
                    if at > 0 {
                        return Err(io::Error::other("lost acknowledgment"));
                    }
                    Ok(())
                })
                .unwrap_err();
            if visible {
                assert_eq!(err.to_string(), "lost acknowledgment");
                let outcome = inspect_copy(&req.destination, &recovery, &id)?;
                assert!(outcome.pending && !outcome.complete());
                assert_eq!((outcome.published, outcome.uncertain), (143, 0));
                crate::sync::acknowledge_interrupted_copy(
                    &req.destination,
                    &recovery,
                    &id,
                    &outcome,
                )?;
            } else {
                assert_eq!(fs::read(req.destination.join("tree"))?, b"late");
                assert_eq!(fs::read_dir(&recovery)?.count(), 0);
            }
        }
        Ok(())
    }

    #[test]
    fn mirror_never_infers_empty_source_consent() -> io::Result<()> {
        for at in [0, 1] {
            let root = tempfile::tempdir()?;
            let (mut request, recovery) = fixture(&root.path().canonicalize()?)?;
            request.mode = Mode::Mirror;
            fs::remove_file(request.source.join("b"))?;
            let extra = request.destination.join("extra");
            fs::write(&extra, b"old")?;
            let job = request.compare(&Cancellation::default())?.approve_sync(
                &request,
                SyncAuthorization {
                    quiescent: true,
                    deletions: 1,
                    confirm_empty: false,
                },
            )?;
            let result = job.run(&request, &recovery, |n, _| {
                if n == at {
                    fs::remove_file(request.source.join("a"))?;
                }
                Ok(())
            });
            assert!(result.is_err());
            assert_eq!(fs::read(&extra)?, b"old");
        }
        Ok(())
    }

    #[test]
    fn stale_inspection_after_visible_swap_is_refused() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let (mut request, recovery) = fixture(&root.path().canonicalize()?)?;
        request.mode = Mode::Update;
        let dst = &request.destination;
        let file = dst.join("a");
        fs::write(&file, b"old")?;
        let job = request.compare(&Cancellation::default())?.approve_sync(
            &request,
            SyncAuthorization {
                quiescent: true,
                ..Default::default()
            },
        )?;
        let id = job.id().to_owned();
        let result = job.run(&request, &recovery, |n, _| {
            if n == 1 {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                Ok(())
            }
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        let state = inspect_copy(dst, &recovery, &id)?;
        assert_eq!((state.published, state.uncertain), (1, 0));
        let time = filetime::FileTime::from_last_modification_time(&fs::metadata(&file)?);
        fs::write(&file, b"x")?;
        filetime::set_file_mtime(&file, time)?;
        assert!(super::super::acknowledge_interrupted_copy(dst, &recovery, &id, &state).is_err());
        Ok(())
    }

    #[test]
    fn cancelled_after_child_accounts_for_pending_parent_restoration() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let (mut request, recovery) = fixture(&root.path().canonicalize()?)?;
        request.mode = Mode::Update;
        let dst = &request.destination;
        for name in ["a", "b"] {
            fs::remove_file(request.source.join(name))?;
        }
        for tree in [&request.source, dst] {
            fs::create_dir(tree.join("tree"))?;
        }
        fs::write(request.source.join("tree/new"), b"new")?;
        for tree in [&request.source, dst] {
            filetime::set_file_mtime(
                tree.join("tree"),
                filetime::FileTime::from_unix_time(1234, 0),
            )?;
        }
        let cancel = Cancellation::default();
        let job = request.compare(&cancel)?.approve_sync(
            &request,
            SyncAuthorization {
                quiescent: true,
                ..Default::default()
            },
        )?;
        let id = job.id().to_owned();
        let result = job.run(&request, &recovery, |n, _| {
            if n == 1 {
                cancel.cancel();
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        let state = inspect_copy(dst, &recovery, &id)?;
        assert_eq!((state.published, state.staged, state.uncertain), (1, 1, 0));
        fs::write(dst.join("tree/unrelated"), b"unrelated")?;
        assert!(inspect_copy(dst, &recovery, &id)?.uncertain > 0);
        Ok(())
    }

    #[test]
    fn interrupted_swap_and_delete_preserve_displaced_objects() -> io::Result<()> {
        for at in [1, 2, 3] {
            let root = tempfile::tempdir()?;
            let (mut request, recovery) = fixture(&root.path().canonicalize()?)?;
            request.mode = Mode::Mirror;
            let dst = &request.destination;
            for name in ["a", "b", "extra"] {
                fs::write(dst.join(name), b"previous data")?;
            }
            let job = request.compare(&Cancellation::default())?.approve_sync(
                &request,
                SyncAuthorization {
                    quiescent: true,
                    deletions: 1,
                    confirm_empty: false,
                },
            )?;
            let id = job.id().to_owned();
            let stop = job.run(&request, &recovery, |n, _| {
                if n == at {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                Ok(())
            });
            assert_eq!(stop.unwrap_err().kind(), io::ErrorKind::Interrupted);
            let state = inspect_copy(dst, &recovery, &id)?;
            assert_eq!(
                (state.published, state.staged, state.uncertain),
                (at, 3 - at, 0)
            );
            assert!(!state.complete());
            let original = recovery.join(".whisk-transaction/0");
            assert_eq!(fs::read(&original)?, b"previous data");
            if at == 2 {
                fs::write(&original, b"unexpected")?;
                assert!(
                    super::super::acknowledge_interrupted_copy(dst, &recovery, &id, &state)
                        .is_err()
                );
                assert!(inspect_copy(dst, &recovery, &id)?.uncertain > 0);
            } else {
                super::super::acknowledge_interrupted_copy(dst, &recovery, &id, &state)?;
                assert_eq!(
                    fs::read(recovery.join(format!(".whisk-interrupted-{id}/0")))?,
                    b"previous data"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn missing_source_during_publication_never_removes_a_destination() -> io::Result<()> {
        for at in [0, 1, 2] {
            let root = tempfile::tempdir()?;
            let (request, recovery) = fixture(&root.path().canonicalize()?)?;
            fs::write(request.source.join("c"), b"still here")?;
            let approved = request
                .compare(&Cancellation::default())?
                .approve_copy(&request)?;
            let id = approved.id().to_owned();
            let result = approved.run(&request, &recovery, |count, _| {
                if count == at {
                    fs::remove_file(request.source.join("b"))?;
                    if at < 2 {
                        fs::write(request.destination.join("b"), b"external")?;
                    }
                }
                Ok(())
            })?;
            assert!(result.complete());
            assert_eq!(result.published, if at < 2 { 2 } else { 3 });
            assert_eq!(result.published_bytes, if at < 2 { 11 } else { 12 });
            assert_eq!(result.bytes_to_copy, result.published_bytes);
            assert_eq!(result.skipped.len(), usize::from(at < 2));
            assert_eq!(
                fs::read(request.destination.join("b"))?,
                if at < 2 { &b"external"[..] } else { b"b" }
            );
            assert_eq!(fs::read(request.destination.join("c"))?, b"still here");
            assert_eq!(inspect_copy(&request.destination, &recovery, &id)?, result);
        }
        Ok(())
    }

    #[test]
    fn in_place_change_after_staging_is_a_reported_skip() -> io::Result<()> {
        for at in [0, 1] {
            let root = tempfile::tempdir()?;
            let (request, recovery) = fixture(&root.path().canonicalize()?)?;
            let approved = request
                .compare(&Cancellation::default())?
                .approve_copy(&request)?;
            let id = approved.id().to_owned();
            let outcome = approved.run(&request, &recovery, |count, _| {
                if count == at {
                    fs::write(request.source.join("b"), b"still being written")?;
                }
                Ok(())
            })?;
            assert!(outcome.complete());
            assert_eq!((outcome.planned, outcome.published_bytes), (1, 1));
            assert_eq!(outcome.skipped[0].kind, "changed source");
            assert_eq!(outcome.skipped[0].path, PathBuf::from("b"));
            assert!(!request.destination.join("b").try_exists()?);
            assert_eq!(inspect_copy(&request.destination, &recovery, &id)?, outcome);
        }
        Ok(())
    }

    #[test]
    fn verified_copy_detects_same_size_edit_at_rename() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let (mut request, recovery) = fixture(&root.path().canonicalize()?)?;
        request.verify_content = true;
        let approved = request
            .compare(&Cancellation::default())?
            .approve_copy(&request)?;
        let id = approved.id().to_owned();
        let result = approved.run(&request, &recovery, |count, _| {
            if count == 1 {
                let path = request.destination.join("a");
                let mtime = filetime::FileTime::from_last_modification_time(&fs::metadata(&path)?);
                fs::write(&path, b"x")?;
                filetime::set_file_mtime(&path, mtime)?;
            }
            Ok(())
        });
        assert!(result.is_err());
        assert!(!inspect_copy(&request.destination, &recovery, &id)?.complete());
        Ok(())
    }

    #[test]
    fn interrupted_after_skipped_directory_reconciles_private_children() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let (request, recovery) = fixture(&root.path().canonicalize()?)?;
        fs::create_dir(request.source.join("x"))?;
        fs::create_dir(request.source.join("y"))?;
        fs::write(request.source.join("x/leaf"), b"child")?;
        let cancel = Cancellation::default();
        let approved = request.compare(&cancel)?.approve_copy(&request)?;
        let id = approved.id().to_owned();
        let result = approved.run(&request, &recovery, |count, _| {
            if count == 0 {
                fs::remove_dir_all(request.source.join("x"))?;
            } else if count == 2 {
                cancel.cancel();
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        let state = inspect_copy(&request.destination, &recovery, &id)?;
        assert_eq!((state.published, state.staged, state.uncertain), (1, 3, 0));
        assert_eq!(state.skipped.len(), 1);
        assert!(!state.complete());
        Ok(())
    }

    #[test]
    fn switched_parent_cannot_redirect_publication() -> io::Result<()> {
        for link in [false, true] {
            let root = tempfile::tempdir()?;
            let base = root.path().canonicalize()?;
            let (request, recovery) = fixture(&base)?;
            fs::create_dir(request.source.join("tree"))?;
            fs::write(request.source.join("tree/leaf"), b"selected")?;
            let approved = request
                .compare(&Cancellation::default())?
                .approve_copy(&request)?;
            let target = request.destination.join("tree");
            let aside = base.join("moved");
            let result = approved.run(&request, &recovery, |count, _| {
                if count == 1 {
                    fs::rename(&target, &aside)?;
                    if link {
                        std::os::unix::fs::symlink(&aside, &target)?;
                    } else {
                        fs::create_dir(&target)?;
                    }
                }
                Ok(())
            });
            assert!(result.is_err());
            assert!(!target.join("leaf").exists());
            assert!(!aside.join("leaf").exists());
        }
        Ok(())
    }

    #[test]
    fn recovery_lock_ends_with_job_even_if_a_descriptor_is_duplicated() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let (request, recovery) = fixture(&temp.path().canonicalize()?)?;
        let destination = scan::Root::open(&request.destination)?;
        let first = journal::lock(&recovery, &destination)?;
        // A concurrent process launch can retain the open file description
        // until exec closes its copy. Simulate that window deterministically.
        let duplicate = first.fd.try_clone()?;
        let busy = || {
            assert!(matches!(journal::lock(&recovery, &destination),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock));
        };
        busy();
        drop(first);
        let second = journal::lock(&recovery, &destination)?;
        drop(duplicate);
        busy();
        drop(second);
        Ok(())
    }

    #[test]
    fn vanish_after_staging_discards_only_matching_empty_slots() -> io::Result<()> {
        for at in [0, 1] {
            let root = tempfile::tempdir()?;
            let (request, recovery) = fixture(&root.path().canonicalize()?)?;
            let tree = request.source.join("tree");
            fs::create_dir_all(tree.join("sub"))?;
            fs::write(tree.join("sub/child"), b"missing")?;
            let approved = request
                .compare(&Cancellation::default())?
                .approve_copy(&request)?;
            let id = approved.id().to_owned();
            let outcome = approved.run(&request, &recovery, |count, _| {
                if count == at {
                    fs::remove_dir_all(&tree)?;
                }
                Ok(())
            })?;
            assert!(outcome.complete());
            assert_eq!(outcome.published, 2 + at);
            assert_eq!(outcome.published_bytes, 2);
            assert_eq!(outcome.skipped.len(), 3 - at);
            assert_eq!(inspect_copy(&request.destination, &recovery, &id)?, outcome);
        }
        Ok(())
    }

    #[test]
    fn interrupted_nested_publication_reports_the_remaining_slots() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let (request, recovery) = fixture(&root.path().canonicalize()?)?;
        fs::create_dir_all(request.source.join("x/sub"))?;
        fs::write(request.source.join("x/sub/file"), b"child")?;
        std::os::unix::fs::symlink("file", request.source.join("x/sub/link"))?;
        let cancel = Cancellation::default();
        let approved = request.compare(&cancel)?.approve_copy(&request)?;
        let id = approved.id().to_owned();
        let result = approved.run(&request, &recovery, |count, _| {
            if count == 5 {
                cancel.cancel();
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        let state = inspect_copy(&request.destination, &recovery, &id)?;
        assert_eq!((state.published, state.staged, state.uncertain), (5, 1, 0));
        assert!(!state.complete());
        assert_eq!(fs::read(request.destination.join("x/sub/file"))?, b"child");
        assert!(fs::symlink_metadata(request.destination.join("x/sub/link")).is_err());
        Ok(())
    }

    #[test]
    fn vanished_input_does_not_authorize_removing_a_substituted_slot() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let (request, recovery) = fixture(&root.path().canonicalize()?)?;
        let approved = request
            .compare(&Cancellation::default())?
            .approve_copy(&request)?;
        let id = approved.id().to_owned();
        let result = approved.run(&request, &recovery, |count, tx| {
            if count == 1 {
                fs::remove_file(request.source.join("b"))?;
                let slot = recovery.join(&tx.name).join("1");
                fs::remove_file(&slot)?;
                fs::write(slot, b"unrelated")?;
            }
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(
            fs::read(recovery.join(".whisk-transaction/1"))?,
            b"unrelated"
        );
        let outcome = inspect_copy(&request.destination, &recovery, &id)?;
        assert_eq!((outcome.published, outcome.uncertain), (1, 1));
        assert!(!outcome.complete());
        Ok(())
    }

    #[test]
    fn tampered_stage_or_journal_stops_the_whole_batch() -> io::Result<()> {
        for target in ["1", "intent"] {
            let root = tempfile::tempdir()?;
            let (request, recovery) = fixture(&root.path().canonicalize()?)?;
            let approved = request
                .compare(&Cancellation::default())?
                .approve_copy(&request)?;
            let result = approved.run(&request, &recovery, |count, tx| {
                if count == 0 {
                    fs::write(recovery.join(&tx.name).join(target), b"unexpected")?;
                }
                Ok(())
            });
            assert!(result.is_err());
            assert_eq!(fs::read_dir(&request.destination)?.count(), 0);
        }
        Ok(())
    }

    #[test]
    fn stale_prepublication_target_reclaims_verified_staging_only() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let (request, recovery) = fixture(&root.path().canonicalize()?)?;
        let job = request
            .compare(&Cancellation::default())?
            .approve_copy(&request)?;
        let result = job.run(&request, &recovery, |n, _| {
            assert_eq!(n, 0);
            fs::write(request.destination.join("a"), b"other writer")
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(request.destination.join("a"))?, b"other writer");
        assert_eq!(fs::read_dir(&recovery)?.count(), 0);
        Ok(())
    }

    #[test]
    fn unpublished_requires_a_clean_stop_before_activation() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let (req, recovery) = fixture(&root.path().canonicalize()?)?;
        let cancel = Cancellation::default();
        let job = req.compare(&cancel)?.approve_copy(&req)?;
        cancel.cancel();
        let error = job.execute(&req, &recovery).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(is_unpublished(&error));
        assert_eq!(fs::read_dir(&recovery)?.count(), 0);

        let cancel = Cancellation::default();
        let job = req.compare(&cancel)?.approve_copy(&req)?;
        let error = job
            .execute_with_totals(&req, &recovery, |_| cancel.cancel())
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(is_unpublished(&error));
        assert_eq!(fs::read_dir(&recovery)?.count(), 0);

        let approve = || req.compare(&Cancellation::default())?.approve_copy(&req);
        let job = approve()?;
        let dir = recovery.join(format!(".whisk-preparing-{}", job.id()));
        fs::create_dir(&dir)?;
        assert!(!is_unpublished(&job.execute(&req, &recovery).unwrap_err()));
        assert!(dir.is_dir());

        let job = approve()?;
        let id = job.id().to_owned();
        let error = job
            .run(&req, &recovery, |at, _| {
                assert_eq!(at, 0);
                fs::create_dir(recovery.join(".whisk-transaction"))
            })
            .unwrap_err();
        assert!(!is_unpublished(&error));
        assert!(recovery
            .join(format!(".whisk-preparing-{id}/intent"))
            .is_file());
        assert_eq!(fs::read_dir(&req.destination)?.count(), 0);
        Ok(())
    }

    #[test]
    fn cancelled_private_stage_does_not_block_the_next_review() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let (request, recovery) = fixture(&root.path().canonicalize()?)?;
        let cancel = Cancellation::default();
        let approved = request.compare(&cancel)?.approve_copy(&request)?;
        let result = approved.run(&request, &recovery, |_, _| {
            cancel.cancel();
            Ok(())
        });
        let error = result.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(is_unpublished(&error));
        assert_eq!(fs::read_dir(&request.destination)?.count(), 0);
        assert_eq!(fs::read_dir(&recovery)?.count(), 0);
        let next = request
            .compare(&Cancellation::default())?
            .approve_copy(&request)?;
        assert!(next.execute(&request, &recovery)?.complete());
        Ok(())
    }

    #[test]
    fn cancellation_after_regular_files_leaves_links_private() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let (request, recovery) = fixture(&root.path().canonicalize()?)?;
        std::os::unix::fs::symlink("b", request.source.join("0-link"))?;
        let cancel = Cancellation::default();
        let approved = request.compare(&cancel)?.approve_copy(&request)?;
        let id = approved.id().to_owned();
        let result = approved.run(&request, &recovery, |count, _| {
            if count == 2 {
                cancel.cancel();
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(
            fs::symlink_metadata(request.destination.join("0-link"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        for name in ["a", "b"] {
            assert_eq!(fs::read(request.destination.join(name))?, name.as_bytes());
        }
        let state = inspect_copy(&request.destination, &recovery, &id)?;
        assert_eq!((state.published, state.staged, state.uncertain), (2, 1, 0));
        assert!(!state.complete());
        Ok(())
    }

    #[test]
    fn acknowledging_an_interruption_preserves_slots_and_requires_a_fresh_review() -> io::Result<()>
    {
        use crate::sync::acknowledge_interrupted_copy;
        let root = tempfile::tempdir()?;
        let (mut request, recovery) = fixture(&root.path().canonicalize()?)?;
        let cancel = Cancellation::default();
        let approved = request.compare(&cancel)?.approve_copy(&request)?;
        let id = approved.id().to_owned();
        let stop = approved.run(&request, &recovery, |count, _| {
            if count == 1 {
                cancel.cancel();
            }
            Ok(())
        });
        assert_eq!(stop.unwrap_err().kind(), io::ErrorKind::Interrupted);
        let dst = &request.destination;
        let state = inspect_copy(dst, &recovery, &id)?;
        assert_eq!((state.published, state.staged, state.uncertain), (1, 1, 0));
        let mut stale = state.clone();
        stale.staged = 0;
        assert!(acknowledge_interrupted_copy(dst, &recovery, &id, &stale).is_err());
        assert!(acknowledge_interrupted_copy(dst, &recovery, &"0".repeat(32), &state).is_err());
        fs::write(dst.join("b"), b"unexpected")?;
        let ambiguous = inspect_copy(dst, &recovery, &id)?;
        assert_eq!(ambiguous.uncertain, 1);
        assert!(acknowledge_interrupted_copy(dst, &recovery, &id, &ambiguous).is_err());
        assert!(acknowledge_interrupted_copy(dst, &recovery, &id, &state).is_err());
        assert_eq!(fs::read(dst.join("b"))?, b"unexpected");
        fs::remove_file(dst.join("b"))?;
        acknowledge_interrupted_copy(dst, &recovery, &id, &state)?;
        assert!(!recovery.join(".whisk-transaction").exists());
        assert_eq!(
            fs::read(recovery.join(format!(".whisk-interrupted-{id}/1")))?,
            b"b"
        );
        assert!(state.pending);
        let mut archived = state.clone();
        archived.pending = false;
        assert_eq!(inspect_copy(dst, &recovery, &id)?, archived);
        assert!(!state.complete());
        assert!(!dst.join("b").try_exists()?);
        assert!(acknowledge_interrupted_copy(dst, &recovery, &id, &state).is_err());
        request.scope = Scope::Selected(vec!["b".into()]);
        let next = request
            .compare(&Cancellation::default())?
            .approve_copy(&request)?;
        assert!(next.execute(&request, &recovery)?.complete());
        assert_eq!(fs::read(dst.join("b"))?, b"b");
        assert!(!inspect_copy(dst, &recovery, &id)?.complete());
        Ok(())
    }

    #[test]
    fn late_arrival_is_preserved_and_partial_job_is_interlocked() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let (request, recovery) = fixture(&root.path().canonicalize()?)?;
        let approved = request
            .compare(&Cancellation::default())?
            .approve_copy(&request)?;
        let id = approved.id().to_owned();
        let result = approved.run(&request, &recovery, |count, _| {
            if count == 1 {
                fs::write(request.destination.join("b"), b"unexpected")?;
            }
            Ok(())
        });
        let error = result.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert!(!is_unpublished(&error));
        assert_eq!(fs::read(request.destination.join("b"))?, b"unexpected");
        let state = inspect_copy(&request.destination, &recovery, &id)?;
        assert_eq!((state.published, state.uncertain), (1, 1));
        assert!(!state.complete());
        let mut other = request.clone();
        fs::write(other.source.join("c"), b"c")?;
        other.scope = Scope::Selected(vec!["c".into()]);
        let next = other
            .compare(&Cancellation::default())?
            .approve_copy(&other)?;
        let blocked = next.execute(&other, &recovery).unwrap_err();
        assert!(is_unpublished(&blocked));
        assert!(blocked.to_string().contains(&id));
        assert_eq!(inspect_copy(&request.destination, &recovery, &id)?, state);
        assert!(!other.destination.join("c").exists());
        Ok(())
    }

    #[test]
    fn edit_to_a_published_source_or_destination_invalidates_completion() -> io::Result<()> {
        for source in [true, false] {
            let root = tempfile::tempdir()?;
            let (request, recovery) = fixture(&root.path().canonicalize()?)?;
            let approved = request
                .compare(&Cancellation::default())?
                .approve_copy(&request)?;
            let id = approved.id().to_owned();
            let result = approved.run(&request, &recovery, |count, _| {
                if count == 2 {
                    let folder = if source {
                        &request.source
                    } else {
                        &request.destination
                    };
                    fs::write(folder.join("a"), b"edit during publication")?;
                }
                Ok(())
            });
            assert!(result.is_err());
            assert!(!inspect_copy(&request.destination, &recovery, &id)?.complete());
        }
        Ok(())
    }

    #[test]
    fn process_exit_between_rename_and_receipt() -> io::Result<()> {
        // Use a subprocess to skip all Drop handlers, including buffered writes.
        const CHILD: &str = "WHISK_TEST_CRASH_FIXTURE";
        if let Some(base) = std::env::var_os(CHILD) {
            let base = Path::new(&base);
            let (request, recovery) = fixture(base)?;
            let approved = request
                .compare(&Cancellation::default())?
                .approve_copy(&request)?;
            fs::write(base.join("id"), approved.id())?;
            approved.run(&request, &recovery, |count, _| {
                if count == 1 {
                    std::process::exit(81);
                }
                Ok(())
            })?;
            panic!("did not reach publication");
        }
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let status = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "sync::apply::tests::process_exit_between_rename_and_receipt",
            ])
            .env(CHILD, &base)
            .status()?;
        assert_eq!(status.code(), Some(81));
        let id = fs::read_to_string(base.join("id"))?;
        let state = inspect_copy(&base.join("out"), &base.join("private"), &id)?;
        assert_eq!((state.published, state.staged, state.uncertain), (1, 1, 0));
        assert!(!state.complete());
        assert_eq!(fs::read(base.join("out/a"))?, b"a");
        assert!(!base.join("out/b").exists());
        Ok(())
    }
}
