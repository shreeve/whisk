//! Single-root Copy uses the normal private tree and publication machinery.
//! Keep completed slots in checked stores until the final counts are known.
use super::*;
use crate::sync::{walk, Reason, Row};
use std::sync::Mutex;

fn cleanup_worker<T>(
    queue: &Mutex<Option<impl Iterator<Item = io::Result<Record>>>>,
    policy: io::Result<T>,
    remove: impl Fn(Record) -> io::Result<()>,
) -> io::Result<()> {
    let lock = || {
        queue
            .lock()
            .map_err(|_| io::Error::other("cleanup worker panicked"))
    };
    let stop = |e| {
        *lock()? = None;
        Err(e)
    };
    let _policy = match policy {
        Ok(guard) => guard,
        Err(e) => return stop(e),
    };
    loop {
        let next = lock()?.as_mut().and_then(Iterator::next);
        let Some(item) = next else { return Ok(()) };
        if let Err(e) = item.and_then(&remove) {
            return stop(e);
        }
    }
}

#[test]
fn policy_failure_stops_other_cleanup_workers() {
    let queue = Mutex::new(Some(std::iter::once(Err(io::Error::other(
        "unexpected claim",
    )))));
    let failure = Err::<(), _>(io::Error::from(io::ErrorKind::PermissionDenied));
    let err = cleanup_worker(&queue, failure, |_| unreachable!()).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert!(queue.lock().unwrap().is_none());
    cleanup_worker(&queue, Ok(()), |_| unreachable!()).unwrap();
}

#[derive(Default)]
pub(super) struct Early {
    dirs: Store,
    files: Store,
    links: Store,
    special: Store,
    pending: Vec<Task>,
}

pub(super) struct Stream<'a, F> {
    pub(super) review: &'a Review,
    pub(super) work: &'a mut Work<F>,
    pub(super) targets: &'a mut Targets,
    pub(super) groups: &'a mut HashMap<(u64, u64), Group>,
    pub(super) tree: &'a mut tree::Branch,
    pub(super) tx: &'a mut Transaction,
    pub(super) buffers: &'a mut Vec<Vec<u8>>,
}

impl Early {
    // An error may occur after a worker completed a slot but before it
    // entered its store. Never infer cleanup authority from a filename.
    pub(super) fn discard(&self, cleanup: &Cleanup<'_>) -> io::Result<()> {
        for task in self.pending.iter().rev() {
            if let Some(s) = &task.item.destination {
                cleanup.remove_tree(&task.item.row.path, s)?;
            }
        }
        Self::remove(cleanup, &self.links)?;
        if self.files.len() < 256 {
            Self::remove(cleanup, &self.files)?;
        } else {
            self.remove_files(cleanup)?;
        }
        Self::remove(cleanup, &self.dirs)
    }

    fn remove(cleanup: &Cleanup<'_>, store: &Store) -> io::Result<()> {
        for item in reverse(store) {
            Self::remove_item(cleanup, item?)?;
        }
        Ok(())
    }

    fn remove_item(cleanup: &Cleanup<'_>, item: Record) -> io::Result<()> {
        if let Some(s) = item.destination {
            cleanup.remove_tree(&item.row.path, &s)?;
        }
        Ok(())
    }

    // Groups have already been dismantled. Only independent file slots
    // carry stamps here. Join all workers before touching any directory.
    fn remove_files(&self, cleanup: &Cleanup<'_>) -> io::Result<()> {
        let queue = Mutex::new(Some(reverse(&self.files)));
        let run = || -> io::Result<()> {
            #[cfg(target_os = "macos")]
            let policy = scan::inhibit_hydration();
            #[cfg(target_os = "linux")]
            let policy = Ok(());
            cleanup_worker(&queue, policy, |item| Self::remove_item(cleanup, item))
        };
        std::thread::scope(|scope| {
            let mut workers = Vec::with_capacity(3);
            for _ in 0..3 {
                // The caller drains the same queue if a worker cannot start.
                if let Ok(worker) = std::thread::Builder::new().spawn_scoped(scope, run) {
                    workers.push(worker);
                }
            }
            let mut status = run();
            for worker in workers {
                let result = worker
                    .join()
                    .unwrap_or_else(|_| Err(io::Error::other("cleanup worker panicked")));
                status = status.and(result);
            }
            status
        })
    }
}

fn task(item: Record) -> Task {
    Task {
        item,
        original: None,
        digest: None,
        edited: false,
        missing: false,
    }
}

impl<F: FnMut(CopyTotals)> Stream<'_, F> {
    fn batch(&mut self, early: &mut Early, kind: Kind, processed: &mut u64) -> io::Result<()> {
        if early.pending.is_empty() {
            return Ok(());
        }
        let source = &self.review.source;
        let cancel = &self.review.cancel;
        let stage = Staging {
            inputs: self.work.inputs(source),
            dir: &self.tx.dir,
            branch: Some(self.tree),
            verify: self.review.request.verify_content,
            cancel,
        };
        let store = match kind {
            Kind::Dir => &mut early.dirs,
            Kind::File => &mut early.files,
            Kind::Link => &mut early.links,
            _ => unreachable!(),
        };
        let tasks = &mut early.pending;
        stage.install(
            store.len(),
            tasks,
            kind,
            self.review.summary.quick_mode_available,
            self.buffers,
        )?;
        for t in tasks.iter_mut() {
            let path = &t.item.row.path;
            if t.edited {
                self.work.edited.insert(path.clone());
            }
            if let Some(s) = &t.item.destination {
                if kind == Kind::Dir {
                    self.tree.parents.remember(path, s)?;
                }
                *processed += t.item.row.bytes_to_copy;
            } else if !t.missing {
                self.work.skip(&t.item);
            }
            t.item.digest = t.digest;
            store.push(t.item.clone(), || source.scratch(&self.review.destination))?;
            t.item.destination = None;
        }
        tasks.clear();
        Ok(())
    }

    fn discover(
        &mut self,
        early: &mut Early,
        progress: &mut impl FnMut(Phase, CopyTotals, u64, usize) -> io::Result<()>,
    ) -> io::Result<(usize, u64)> {
        let review = self.review;
        let source = &review.source;
        let cancel = &review.cancel;
        let scratch = || source.scratch(&review.destination);
        let root = records(&review.records)
            .next()
            .ok_or(io::ErrorKind::UnexpectedEof)??;
        let name = root.row.path.clone();
        let stamp = root.source.clone().ok_or(io::ErrorKind::InvalidData)?;
        require(
            review.len() == 1
                && root.row.action == Action::Add
                && root.destination.is_none()
                && review.request.stream_name()? == Some(name.as_os_str())
                && stamp.kind == Kind::Dir
                && stamp.mode & 0o200 != 0
                && !stamp.privileged_mode(),
            "invalid streaming root",
        )?;
        let mut processed = 0;
        progress(Phase::Streaming, self.work.totals, processed, 0)?;
        early.pending.push(task(root));
        self.batch(early, Kind::Dir, &mut processed)?;
        let mut received = 0;
        let mut previous: Option<(PathBuf, std::ffi::OsString)> = None;
        // A remote source can allow spellings that alias on the receiver.
        // Include skipped special names, which never create a private slot.
        #[cfg(target_os = "macos")]
        let mut siblings = source.is_remote().then(scan::Siblings::default);
        #[cfg(target_os = "macos")]
        let check_names = |mut names: scan::Siblings| -> io::Result<()> {
            names.finish(&scratch, cancel)?;
            names.windows(scan::Siblings::default(), cancel, &scratch, |_, _| Ok(()))
        };
        let mut local = if source.is_remote() || self.work.missing.contains(&name) {
            None
        } else {
            Some(walk::Walk::start(
                source.local()?,
                (name.clone(), stamp),
                Some(review.destination.pin()?),
                cancel,
            )?)
        };
        while !self.work.missing.contains(&name) {
            cancel.check()?;
            let page = match &mut local {
                Some(walk) => walk.next()?,
                None => source.walk_page(received)?,
            };
            if page.is_empty() {
                break;
            }
            received += page.len();
            let mut dirs = Vec::new();
            let mut files = Vec::new();
            let mut links = Vec::new();
            for (path, s) in page {
                cancel.check()?;
                tree::validate(&path)?;
                let parent = path.parent().unwrap();
                let order = (parent.to_owned(), path.file_name().unwrap().to_owned());
                require(
                    parent.starts_with(&name)
                        && s.dev == source.initial().dev
                        && s.links > 0
                        && previous.as_ref().map_or(true, |p| p < &order),
                    "invalid streaming entry",
                )?;
                #[cfg(target_os = "macos")]
                if let Some(names) = &mut siblings {
                    if previous.as_ref().is_some_and(|p| p.0 != parent) {
                        check_names(std::mem::take(names))?;
                    }
                    names.push(order.1.clone(), s.clone(), &scratch, cancel)?;
                }
                previous = Some(order);
                let special = s.kind.skipped().is_some();
                if !special && (s.privileged_mode() || (s.kind == Kind::Link && s.links != 1)) {
                    return Err(io::Error::other(format!("Cannot copy {path:?}: privileged mode or linked symlink. Preview Sync to review conflicts.")));
                }
                let kind = s.kind;
                let bytes = if kind == Kind::File { s.size } else { 0 };
                let record = Record {
                    row: Row {
                        path,
                        action: if special {
                            Action::Protect
                        } else {
                            Action::Add
                        },
                        reason: if special {
                            Reason::Special
                        } else {
                            Reason::SourceOnly
                        },
                        bytes_to_copy: bytes,
                        bytes_read_per_side: 0,
                    },
                    source: Some(s),
                    destination: None,
                    digest: None,
                };
                if special {
                    early.special.push(record, scratch)?;
                    continue;
                }
                self.targets.remember(&record)?;
                self.targets.check(&review.destination, &record)?;
                let mut t = task(record);
                let s = t.item.source.as_ref().unwrap();
                let totals = &mut self.work.totals;
                totals.entries += 1;
                totals.bytes = totals
                    .bytes
                    .checked_add(bytes)
                    .ok_or(io::ErrorKind::InvalidData)?;
                match kind {
                    Kind::Dir => {
                        self.work.directories.remember(&t.item.row.path, s)?;
                        dirs.push(t);
                    }
                    Kind::File => {
                        if s.links > 1 {
                            // Resolve aliases only after every name is known.
                            self.groups
                                .entry((s.dev, s.ino))
                                .or_default()
                                .slots
                                .push((early.files.len() + files.len(), t.item.row.path.clone()));
                            t.missing = true;
                        }
                        files.push(t);
                    }
                    Kind::Link => links.push(t),
                    _ => unreachable!(),
                }
            }
            (self.work.report)(self.work.totals);
            progress(Phase::Streaming, self.work.totals, processed, 0)?;
            // Parent directories must exist and be pinned before their children.
            for dir in dirs {
                if early
                    .pending
                    .last()
                    .is_some_and(|p| p.item.row.path.parent() != dir.item.row.path.parent())
                {
                    self.batch(early, Kind::Dir, &mut processed)?;
                }
                early.pending.push(dir);
            }
            self.batch(early, Kind::Dir, &mut processed)?;
            early.pending = files;
            self.batch(early, Kind::File, &mut processed)?;
            early.pending = links;
            self.batch(early, Kind::Link, &mut processed)?;
            progress(Phase::Streaming, self.work.totals, processed, 0)?;
        }
        #[cfg(target_os = "macos")]
        if let Some(names) = siblings {
            check_names(names)?;
        }
        if let Some(mut walk) = local {
            for path in walk.unlisted.drain() {
                self.work.withdraw(path, 0);
            }
        }
        let count = early.dirs.len() + early.files.len() + early.links.len();
        require(
            count + early.special.len() == received + 1,
            "incomplete source walk",
        )?;
        Ok((count, processed))
    }

    pub(super) fn collect(
        &mut self,
        early: &mut Early,
        private: &scan::Root,
        id: &str,
        staged: &mut Store,
        progress: &mut impl FnMut(Phase, CopyTotals, u64, usize) -> io::Result<()>,
    ) -> io::Result<(usize, usize)> {
        let (count, mut processed) = self.discover(early, progress)?;
        self.tx.check_location(private)?;
        let review = self.review;
        let source = &review.source;
        let cancel = &review.cancel;
        let scratch = || source.scratch(&review.destination);
        cancel.check()?;
        self.tx
            .finish_discovery(&review.destination, id, count, early.special.len())?;
        for item in records(&early.special) {
            cancel.check()?;
            let item = item?;
            self.tx
                .skipped(&item.row.path, item.source.unwrap().kind.skipped().unwrap())?;
        }
        for store in [&early.dirs, &early.files, &early.links] {
            for (index, item) in records(store).enumerate() {
                cancel.check()?;
                let mut item = item?;
                let s = item.source.as_ref().unwrap();
                if s.kind == Kind::File && s.links > 1 {
                    let group = self.groups.get_mut(&(s.dev, s.ino)).unwrap();
                    let stage = Staging {
                        inputs: self.work.inputs(source),
                        dir: &self.tx.dir,
                        branch: Some(self.tree),
                        verify: review.request.verify_content,
                        cancel,
                    };
                    let mut t = task(item);
                    group.prepare(&stage, index, &mut t, &mut self.buffers[0])?;
                    item = t.item;
                    item.digest = t.digest;
                    if item.destination.is_none() {
                        self.work.skip(&item);
                    } else {
                        processed += item.row.bytes_to_copy;
                        progress(Phase::Streaming, self.work.totals, processed, 0)?;
                    }
                }
                let digest = item.digest.take();
                self.tx.record(
                    &item,
                    digest,
                    self.work.edited.contains(&item.row.path),
                    None,
                    true,
                )?;
                staged.push(item, scratch)?;
            }
        }
        require(
            self.work.totals.bytes == processed,
            "incomplete streaming copy",
        )?;
        Ok((count, early.dirs.len()))
    }
}
