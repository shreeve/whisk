//! Copy selected items to names that are free at the destination.
//!
//! Count everything first, which takes a moment even for a large tree, then
//! copy with several threads. On one APFS volume, whole folders are cloned at
//! once wherever a clone keeps everything. There is no review: nothing at the
//! destination is replaced or deleted, and anything skipped is listed.
use super::apply::{fatal, folder, parent, retry_unfit, Job, Plan};
use super::place::Renamed;
use super::scan::{self, Kind, Root, Stamp};
use super::{threads, Action, Outcome, Reason, Record, Request, Row, Scope};
use crate::job::Cancellation;
use crate::Skipped;
use std::collections::{BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};

/// Keep single clones short, so progress moves and Cancel responds.
const UNIT: usize = 4096;
/// A folder without subfolders can be cloned at once up to this many items.
#[cfg(target_os = "macos")]
const WIDE: usize = 128 * 1024;
const BATCH: usize = 64;
const BATCH_BYTES: u64 = 8 << 20;

struct Folder {
    path: PathBuf,
    stamp: Stamp,
    parent: Option<usize>,
    children: Vec<usize>,
    items: usize,
    bytes: u64,
    /// A clone would keep every detail of the contents.
    whole: bool,
}

enum Task {
    Folder(usize),
    Files(Option<usize>, Vec<(OsString, Stamp)>),
}

struct Work<T> {
    stack: Vec<T>,
    active: usize,
    result: io::Result<()>,
}

/// Share a growing stack of tasks among several threads until none are left.
fn share<T: Send>(
    tasks: Vec<T>,
    run: impl Fn(T, &mut Vec<T>, &mut [u8]) -> io::Result<()> + Sync,
) -> io::Result<()> {
    let work = Mutex::new(Work {
        stack: tasks,
        active: 0,
        result: Ok(()),
    });
    let ready = Condvar::new();
    let worker = || -> io::Result<()> {
        #[cfg(target_os = "macos")]
        let _policy = scan::inhibit_hydration()?;
        let mut buffer = vec![0; super::apply::BUFFER];
        let mut more = Vec::new();
        let mut state = work.lock().unwrap();
        loop {
            if state.result.is_err() || (state.stack.is_empty() && state.active == 0) {
                ready.notify_all();
                return Ok(());
            }
            let Some(task) = state.stack.pop() else {
                state = ready.wait(state).unwrap();
                continue;
            };
            state.active += 1;
            drop(state);
            let run = std::panic::AssertUnwindSafe(|| run(task, &mut more, &mut buffer));
            let result = std::panic::catch_unwind(run)
                .unwrap_or_else(|_| Err(io::Error::other("copy worker panicked")));
            state = work.lock().unwrap();
            state.active -= 1;
            if state.result.is_ok() {
                state.result = result;
            }
            if !more.is_empty() {
                state.stack.append(&mut more);
                ready.notify_all();
            }
        }
    };
    std::thread::scope(|scope| {
        // This thread works too, so a failed start only costs speed.
        let others: Vec<_> = (1..threads())
            .map_while(|_| std::thread::Builder::new().spawn_scoped(scope, worker).ok())
            .collect();
        others.into_iter().map(|w| w.join()).fold(worker(), |r, w| {
            r.and(w.unwrap_or_else(|_| Err(io::Error::other("copy worker panicked"))))
        })
    })?;
    work.into_inner().unwrap().result
}

fn is_whole(stamp: &Stamp) -> bool {
    match stamp.kind {
        Kind::File => stamp.plain && stamp.links == 1 && stamp.mode & 0o6000 == 0,
        Kind::Link => stamp.links == 1,
        _ => false,
    }
}

fn count(
    source: &Root,
    top: Vec<(PathBuf, Stamp)>,
    excluded: &HashSet<&OsStr>,
    cancel: &Cancellation,
) -> io::Result<Vec<Folder>> {
    let new = |path, stamp, parent| Folder {
        path,
        stamp,
        parent,
        children: Vec::new(),
        items: 1,
        bytes: 0,
        whole: true,
    };
    let folders: Vec<_> = top.into_iter().map(|(p, s)| new(p, s, None)).collect();
    let tasks = (0..folders.len()).collect();
    let folders = Mutex::new(folders);
    share(tasks, |index, more, _| {
        cancel.check()?;
        let (path, stamp) = {
            let folders = folders.lock().unwrap();
            (folders[index].path.clone(), folders[index].stamp.clone())
        };
        let (mut items, mut bytes, mut whole, mut inner) = (0, 0, true, Vec::new());
        let listed = source.each(&path, &stamp, cancel, &mut |name, item| {
            if excluded.contains(name) {
                whole = false;
            } else if item.kind == Kind::Dir {
                inner.push((path.join(name), item));
            } else {
                items += 1;
                bytes += if item.kind == Kind::File {
                    item.size
                } else {
                    0
                };
                whole &= is_whole(&item);
            }
            Ok(())
        });
        if let Err(e) = listed {
            if e.kind() == io::ErrorKind::Interrupted {
                return Err(e);
            }
            // The copy meets the same problem and reports it by name.
            whole = false;
        }
        let mut folders = folders.lock().unwrap();
        for (path, stamp) in inner {
            let child = folders.len();
            folders[index].children.push(child);
            folders.push(new(path, stamp, Some(index)));
            more.push(child);
        }
        folders[index].items += items;
        folders[index].bytes += bytes;
        folders[index].whole &= whole;
        Ok(())
    })?;
    let mut folders = folders.into_inner().unwrap();
    // A folder always follows its parent, so totals add up from the end.
    for index in (0..folders.len()).rev() {
        let Folder {
            parent,
            items,
            bytes,
            whole,
            ..
        } = folders[index];
        if let Some(parent) = parent {
            folders[parent].items += items;
            folders[parent].bytes += bytes;
            folders[parent].whole &= whole;
        }
    }
    Ok(folders)
}

struct Tree<'a> {
    job: &'a Job<'a>,
    source: &'a Root,
    folders: Vec<Folder>,
    /// Tasks left inside each folder. Its own date is set after the last one.
    left: Vec<AtomicUsize>,
    clone: AtomicBool,
    linked: Mutex<Vec<Record>>,
    /// Folders that must stay open until their linked files have arrived.
    held: Mutex<BTreeSet<PathBuf>>,
    excluded: HashSet<&'a OsStr>,
}

impl Tree<'_> {
    fn finished(&self, mut index: Option<usize>) -> io::Result<()> {
        while let Some(i) = index {
            if self.left[i].fetch_sub(1, Relaxed) != 1 {
                break;
            }
            let path = &self.folders[i].path;
            if !self.held.lock().unwrap().contains(path) {
                self.job.settle(path, self.job.finish_folder(path))?;
            }
            index = self.folders[i].parent;
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn clone_whole(&self, index: usize) -> io::Result<bool> {
        use rustix::fs::CloneFlags;
        let top = &self.folders[index];
        // One folder of files clones quickly at any reasonable size.
        let limit = if top.children.is_empty() { WIDE } else { UNIT };
        if !top.whole || top.items > limit || !self.clone.load(Relaxed) {
            return Ok(false);
        }
        let name = top.path.file_name().ok_or(io::ErrorKind::InvalidData)?;
        let from = folder(&self.source.fd, &top.path)?;
        let into = folder(self.job.destination, parent(&top.path))?;
        match rustix::fs::fclonefileat(&from, &into, name, CloneFlags::NOOWNERCOPY) {
            Ok(()) => {}
            Err(rustix::io::Errno::EXIST) => return Err(io::ErrorKind::AlreadyExists.into()),
            Err(e) => {
                let e = e.into();
                if fatal(&e) {
                    return Err(e);
                }
                self.clone.fetch_and(!retry_unfit(&e), Relaxed);
                return Ok(false);
            }
        }
        // Cloning resets the date and permission list of each folder.
        let mut folders = vec![index];
        while let Some(i) = folders.pop() {
            let folder = &self.folders[i];
            folders.extend(&folder.children);
            let result = self.job.finish_folder(&folder.path);
            if result.is_ok() {
                let inside: usize = folder.children.iter().map(|&c| self.folders[c].items).sum();
                self.job.done.fetch_add(folder.items - 1 - inside, Relaxed);
            }
            self.job.settle(&folder.path, result)?;
        }
        self.job.bytes.fetch_add(top.bytes, Relaxed);
        self.job.moved.fetch_add(top.bytes, Relaxed);
        Ok(true)
    }

    #[cfg(target_os = "linux")]
    fn clone_whole(&self, _: usize) -> io::Result<bool> {
        let _ = (retry_unfit, UNIT);
        Ok(false)
    }

    fn enter(&self, index: usize, more: &mut Vec<Task>) -> io::Result<()> {
        let Folder {
            path,
            stamp,
            parent: above,
            children,
            ..
        } = &self.folders[index];
        let made = (|| {
            if self.clone_whole(index)? {
                return Ok(true);
            }
            let into = folder(self.job.destination, parent(path))?;
            let name = path.file_name().ok_or(io::ErrorKind::InvalidData)?;
            self.job.make_folder(path, &into, name)?;
            Ok(false)
        })();
        match made {
            Ok(false) => {}
            Ok(true) => return self.finished(*above),
            Err(e) if fatal(&e) => return Err(e),
            Err(e) => {
                self.job.skip(path, &e);
                return self.finished(*above);
            }
        }
        let (mut files, mut size, mut batches) = (Vec::new(), 0, Vec::new());
        let listed = self
            .source
            .each(path, stamp, self.job.cancel, &mut |name, item| {
                if item.kind != Kind::Dir && !self.excluded.contains(name) {
                    size += item.size;
                    files.push((name.to_owned(), item));
                    if files.len() == BATCH || size > BATCH_BYTES {
                        batches.push(std::mem::take(&mut files));
                        size = 0;
                    }
                }
                Ok(())
            });
        if let Err(e) = listed {
            if fatal(&e) {
                return Err(e);
            }
            self.job.skip(path, &e);
        }
        if !files.is_empty() {
            batches.push(files);
        }
        self.left[index].store(1 + batches.len() + children.len(), Relaxed);
        more.extend(children.iter().map(|&c| Task::Folder(c)));
        more.extend(batches.into_iter().map(|b| Task::Files(Some(index), b)));
        self.finished(Some(index))
    }

    fn files(
        &self,
        index: Option<usize>,
        files: Vec<(OsString, Stamp)>,
        buffer: &mut [u8],
    ) -> io::Result<()> {
        let path = index.map_or(Path::new(""), |i| &self.folders[i].path);
        let open = |root| folder(root, path);
        let dirs = open(&self.source.fd).and_then(|s| Ok((s, open(self.job.destination)?)));
        for (name, stamp) in files {
            self.job.cancel.check()?;
            let path = path.join(&name);
            if let Some(kind) = stamp.kind.skipped() {
                self.job.leave(&path, kind);
            } else if stamp.kind == Kind::File && stamp.links > 1 {
                self.held.lock().unwrap().insert(parent(&path).to_owned());
                let row = Row {
                    path,
                    action: Action::Add,
                    reason: Reason::SourceOnly,
                    bytes_to_copy: stamp.size,
                    bytes_read_per_side: 0,
                };
                self.linked.lock().unwrap().push(Record {
                    row,
                    source: Some(stamp),
                    destination: None,
                });
            } else {
                match &dirs {
                    Ok((src, dst)) => {
                        let result = self.job.copy((src, dst), &name, None, buffer);
                        self.job.settle(&path, result)?;
                    }
                    Err(e) if fatal(e) => return Err(io::Error::new(e.kind(), e.to_string())),
                    Err(e) => self.job.skip(&path, e),
                }
            }
        }
        self.finished(index)
    }
}

impl Request {
    /// Copy the selection without a review. A name that already exists is left
    /// alone and listed.
    pub fn copy(&self, cancel: &Cancellation) -> io::Result<Outcome> {
        cancel.check()?;
        if let Some((inner, renamed)) = Renamed::begin(self)? {
            return renamed.finish(inner.copy(cancel));
        }
        #[cfg(target_os = "macos")]
        let _policy = scan::inhibit_hydration()?;
        let Scope::Selected(names) = &self.scope else {
            return Err(io::Error::other("Copy needs a selection"));
        };
        super::raise_file_limit();
        let excluded: HashSet<_> = self.excluded.iter().map(OsString::as_os_str).collect();
        let source = Root::open(&self.source)?;
        let destination = Root::open(&self.destination)?;
        source.check_copy(&destination, names)?;
        let mut skipped = Vec::new();
        let (mut top, mut files) = (Vec::new(), Vec::new());
        for name in names.iter().collect::<BTreeSet<_>>() {
            scan::check_name(name)?;
            if excluded.contains(name.as_os_str()) {
                continue;
            }
            let path = PathBuf::from(name);
            let mut skip = |kind| {
                let path = path.clone();
                skipped.push(Skipped { path, kind });
            };
            match scan::lookup(&source.fd, name) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => skip(Skipped::GONE),
                result => {
                    let stamp = result?;
                    if scan::exists(&destination.fd, name)? {
                        skip(Skipped::EXISTS);
                    } else if stamp.kind == Kind::Dir {
                        top.push((path, stamp));
                    } else {
                        files.push((name.clone(), stamp));
                    }
                }
            }
        }
        let folders = count(&source, top, &excluded, cancel)?;
        let roots = || folders.iter().filter(|f| f.parent.is_none());
        let plan = Plan {
            items: files.len() + roots().map(|f| f.items).sum::<usize>(),
            bytes: files.iter().map(|(_, s)| s.size).sum::<u64>()
                + roots().map(|f| f.bytes).sum::<u64>(),
            skipped,
            new: true,
            verify: self.verify_content,
        };
        let job = Job::new(Some(&source.fd), &destination.fd, cancel, plan);
        job.report();
        let tree = Tree {
            job: &job,
            source: &source,
            left: folders.iter().map(|_| AtomicUsize::new(0)).collect(),
            clone: AtomicBool::new(source.initial.dev == destination.initial.dev),
            folders,
            linked: Mutex::default(),
            held: Mutex::default(),
            excluded,
        };
        let mut tasks: Vec<_> = (0..tree.folders.len())
            .filter(|&i| tree.folders[i].parent.is_none())
            .map(Task::Folder)
            .collect();
        while !files.is_empty() {
            let rest = files.split_off(files.len().saturating_sub(BATCH));
            tasks.push(Task::Files(None, rest));
        }
        share(tasks, |task, more, buffer| {
            cancel.check()?;
            let result = match task {
                Task::Folder(index) => tree.enter(index, more),
                Task::Files(index, files) => tree.files(index, files, buffer),
            };
            job.report();
            result
        })?;
        let mut linked = tree.linked.into_inner().unwrap();
        if !linked.is_empty() {
            linked.sort_by(|a, b| a.row.path.cmp(&b.row.path));
            job.linked(
                (linked, Default::default()),
                &mut vec![0; super::apply::BUFFER],
            )?;
            // The deepest folders come first.
            let held = tree.held.into_inner().unwrap();
            for path in held.iter().rev().filter(|p| !p.as_os_str().is_empty()) {
                job.settle(path, job.finish_folder(path))?;
            }
        }
        source.still_there()?;
        super::apply::finish(job, &destination)
    }
}
