//! Local publication against quiescent trees. All mutations are descriptor
//! relative. An occupied name is exchanged into a private slot; an unexpected
//! occupant survives there. No recursive removal, fallback overwrite, or replay.
use super::{scan, Action, Kind, Review, Stamp, TRANSACTION};
use crate::check_cancelled;
use filetime::{set_file_handle_times, FileTime};
use rustix::fs::{
    flock, mkdirat, openat, renameat_with, symlinkat, unlinkat, AtFlags, FlockOperation, Mode,
    OFlags, RenameFlags, CWD,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex};

type Identity = (u64, u64);
fn identity(s: &Stamp) -> Identity {
    (s.dev, s.ino)
}
fn opened(f: &File) -> io::Result<Identity> {
    let m = f.metadata()?;
    Ok((m.dev(), m.ino()))
}
fn require(ok: bool, path: &Path) -> io::Result<()> {
    if !ok {
        return Err(io::Error::other(format!(
            "changed or unexpected object: {path:?}"
        )));
    }
    Ok(())
}
fn directory(fd: impl std::os::fd::AsFd, path: &Path) -> io::Result<File> {
    Ok(openat(
        fd,
        path,
        OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::RDONLY,
        Mode::empty(),
    )?
    .into())
}
fn read_file(dir: &File, path: &Path, expected: &Stamp) -> io::Result<File> {
    let file = scan::open_child(dir, path.as_os_str(), OFlags::NOCTTY)?;
    require(
        file.metadata()?.is_file() && opened(&file)? == identity(expected),
        path,
    )?;
    Ok(file)
}
fn attributes(file: &File, s: &Stamp) -> io::Result<()> {
    set_file_handle_times(
        file,
        None,
        Some(FileTime::from_unix_time(s.mtime.0, s.mtime.1 as u32)),
    )?;
    if file.metadata()?.mode() & 0o7777 != s.mode {
        file.set_permissions(Permissions::from_mode(s.mode))?;
    }
    Ok(())
}

fn stage_link(dir: &File, name: &Path, s: &Stamp) -> io::Result<()> {
    use rustix::fs::{utimensat, Timestamps, UTIME_OMIT};
    symlinkat(s.target.as_ref().unwrap(), dir, name)?;
    let mut times = Timestamps {
        last_access: Default::default(),
        last_modification: Default::default(),
    };
    times.last_access.tv_nsec = UTIME_OMIT;
    times.last_modification.tv_sec = s.mtime.0;
    times.last_modification.tv_nsec = s.mtime.1 as _;
    utimensat(dir, name, &times, AtFlags::SYMLINK_NOFOLLOW)?;
    Ok(())
}

struct Tree {
    root: File,
    dirs: BTreeMap<PathBuf, Identity>,
}
impl Tree {
    fn pin(path: &Path, entries: &super::Inventory) -> io::Result<Self> {
        let root = directory(CWD, path)?;
        require(opened(&root)? == identity(&entries[Path::new("")]), path)?;
        let dirs = entries
            .iter()
            .filter(|(_, s)| s.kind == Kind::Dir)
            .map(|(p, s)| (p.clone(), identity(s)))
            .collect();
        Ok(Self { root, dirs })
    }
    fn dir(&self, path: &Path) -> io::Result<File> {
        let mut fd = self.root.try_clone()?;
        let mut part = PathBuf::new();
        for component in path {
            part.push(component);
            fd = scan::open_child(&fd, component, OFlags::DIRECTORY)?;
            require(self.dirs.get(&part) == Some(&opened(&fd)?), &part)?;
        }
        Ok(fd)
    }
}

fn create(dir: &File, path: &Path) -> io::Result<File> {
    Ok(openat(
        dir,
        path,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )?
    .into())
}

fn stage_file(
    mut input: File,
    dir: &File,
    path: &Path,
    s: &Stamp,
    buf: &mut [u8],
) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    if s.dev == dir.metadata()?.dev() {
        // Clone the selected descriptor itself; no inference from clone IDs.
        use rustix::fs::{fclonefileat, CloneFlags};
        match fclonefileat(&input, dir, path, CloneFlags::NOOWNERCOPY) {
            Ok(()) => return Ok(()),
            Err(rustix::io::Errno::NOTSUP | rustix::io::Errno::XDEV) => (),
            Err(e) => return Err(e.into()),
        }
    }
    let mut output = create(dir, path)?;
    let mut remaining = s.size;
    while remaining > 0 {
        if let Err(stop) = check_cancelled() {
            let partial = scan::at(dir, path, false)?;
            require(
                identity(&partial) == opened(&output)? && partial.links == 1,
                path,
            )?;
            unlinkat(dir, path, AtFlags::empty())?;
            return Err(stop);
        }
        let n = remaining.min(buf.len() as u64) as usize;
        input.read_exact(&mut buf[..n])?;
        output.write_all(&buf[..n])?;
        remaining -= n as u64;
    }
    output.flush()?;
    attributes(&output, s)
}

fn stage_one(
    job: &Review,
    src: &Tree,
    cached: &mut Option<(PathBuf, File)>,
    fd: &File,
    index: usize,
    buf: &mut [u8],
) -> io::Result<Option<Stamp>> {
    let row = &job.rows[index];
    if !matches!(row.action, Action::Add | Action::Update) {
        return Ok(None);
    }
    let rel = &row.path;
    let s = &job.left[rel];
    // Adjacent siblings can share a pinned source descriptor while staging.
    // Reopen both parent chains for publication after the full revalidation.
    let path = rel.parent().unwrap();
    if !matches!(cached, Some((p, _)) if p == path) {
        *cached = Some((path.to_owned(), src.dir(path)?));
    }
    let parent = &cached.as_ref().unwrap().1;
    let name = Path::new(rel.file_name().unwrap());
    let slot = PathBuf::from(index.to_string());
    require(scan::at(parent, name, false)? == without_digest(s), rel)?;
    match s.kind {
        Kind::Dir => mkdirat(fd, &slot, Mode::from_raw_mode(0o700))?,
        Kind::Link => stage_link(fd, &slot, s)?,
        Kind::File => stage_file(read_file(parent, name, s)?, fd, &slot, s, buf)?,
        Kind::Special => unreachable!(),
    }
    let staged = scan::at(fd, &slot, false)?;
    require(matches_content(&staged, &without_digest(s)), rel)?;
    Ok(Some(staged))
}

fn matches_content(actual: &Stamp, expected: &Stamp) -> bool {
    actual.kind == expected.kind
        && match actual.kind {
            Kind::File => {
                actual.size == expected.size
                    && actual.digest == expected.digest
                    && actual.mtime == expected.mtime
                    && actual.mode == expected.mode
            }
            Kind::Link => {
                actual.link_text() == expected.link_text() && actual.mtime == expected.mtime
            }
            Kind::Dir => true,
            Kind::Special => false,
        }
}

// The private folder is also a restart interlock. A failure after the intent
// record must never run an automatic TempDir destructor over displaced files.
struct Transaction {
    path: PathBuf,
    fd: File,
    log: File,
    slots: BTreeMap<usize, Stamp>,
    publishing: bool,
}
impl Transaction {
    fn begin(job: &Review, dst: &Tree) -> io::Result<Self> {
        mkdirat(&dst.root, TRANSACTION, Mode::from_raw_mode(0o700))?;
        let path = job.destination.join(TRANSACTION);
        let fd = directory(&dst.root, Path::new(TRANSACTION))?;
        let mut log = create(&fd, Path::new("journal"))?;
        writeln!(
            log,
            "plan {} from {:?} to {:?}",
            job.id, job.source, job.destination
        )?;
        Ok(Self {
            path,
            fd,
            log,
            slots: BTreeMap::new(),
            publishing: false,
        })
    }

    fn stage(
        &mut self,
        job: &Review,
        src: &Tree,
        progress: &mut impl FnMut(&Path, u64, u64),
    ) -> io::Result<()> {
        let mut log = io::BufWriter::new(&mut self.log);
        let writes = job
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.action.writes());
        let mut count = 0;
        for (i, row) in writes.clone() {
            check_cancelled()?;
            write!(log, "{i} {} {:?}", row.action.name(), row.path)?;
            for (label, inventory) in [("source", &job.left), ("destination", &job.right)] {
                if let Some(s) = inventory.get(&row.path) {
                    write!(
                        log,
                        " {label}={}:{} size={} ctime={}.{:09}",
                        s.dev, s.ino, s.size, s.ctime.0, s.ctime.1
                    )?;
                } else {
                    write!(log, " {label}=absent")?;
                }
            }
            writeln!(log)?;
            count += 1;
        }
        log.flush()?;
        // Each job owns a separate numeric slot. Bound both payload buffers
        // and completed work; the coordinator alone reports and publishes.
        let pending = Mutex::new(Some(writes));
        let fd = &self.fd;
        let (tx, rx) = mpsc::sync_channel(32);
        std::thread::scope(|scope| -> io::Result<()> {
            let mut workers = Vec::new();
            for _ in 0..crate::WRITERS.min(count) {
                let send = tx.clone();
                let pending = &pending;
                workers.push(std::thread::Builder::new().spawn_scoped(
                    scope,
                    move || -> io::Result<()> {
                        #[cfg(target_os = "macos")]
                        let _policy = scan::inhibit_hydration()?;
                        let mut buf = vec![0; crate::MIB];
                        let mut cached = None;
                        loop {
                            check_cancelled()?;
                            let Some((i, _)) =
                                pending.lock().unwrap().as_mut().and_then(Iterator::next)
                            else {
                                return Ok(());
                            };
                            let result = stage_one(job, src, &mut cached, fd, i, &mut buf);
                            let failed = result.is_err();
                            if send.send((i, result)).is_err() || failed {
                                return Ok(());
                            }
                        }
                    },
                )?);
            }
            drop(tx);
            let mut bytes = 0u64;
            let mut done = 0;
            let mut error = None;
            for (i, result) in rx {
                let row = &job.rows[i];
                match result {
                    Ok(Some(stamp)) => {
                        writeln!(log, "slot {i} staged={}:{}", stamp.dev, stamp.ino)?;
                        self.slots.insert(i, stamp);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        error.get_or_insert(e);
                        pending.lock().unwrap().take();
                        continue;
                    }
                }
                bytes = bytes
                    .checked_add(row.bytes)
                    .ok_or_else(|| io::Error::other("size overflow"))?;
                done += 1;
                if error.is_none() {
                    progress(&row.path, done as u64, bytes);
                }
            }
            for worker in workers {
                worker
                    .join()
                    .map_err(|_| io::Error::other("staging worker panicked"))??;
            }
            if let Some(e) = error {
                return Err(e);
            }
            log.flush()?;
            require(done == count, &self.path)
        })
    }

    fn check_slots(&self, job: &Review) -> io::Result<()> {
        let checksum = job.checksum && !self.publishing;
        let contents = scan::inventory(&self.path, checksum)?;
        require(
            identity(&contents[Path::new("")]) == opened(&self.fd)?,
            &self.path,
        )?;
        require(
            contents.get(Path::new("journal")).map(identity) == Some(opened(&self.log)?),
            &self.path,
        )?;
        require(contents.len() == self.slots.len() + 2, &self.path)?;
        for (i, s) in &self.slots {
            check_cancelled()?;
            let slot = PathBuf::from(i.to_string());
            let rel = &job.rows[*i].path;
            let mut expected = without_digest(s);
            if checksum {
                expected.digest = job.left[rel].digest;
            }
            require(contents.get(&slot) == Some(&expected), rel)?;
        }
        Ok(())
    }

    fn publish(&mut self, job: &Review, src: &Tree, dst: &mut Tree) -> io::Result<()> {
        self.check_slots(job)?;
        revalidate(job, true)?;
        writeln!(self.log, "publishing")?;
        self.log.sync_data()?;
        check_cancelled()?;
        self.publishing = true;
        let mut finish = BTreeSet::new();
        let writes = job
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.action.writes());
        // Create parents first. Delete only after every non-destructive
        // installation, with children removed before the enclosing directory.
        for (i, r) in writes
            .clone()
            .filter(|(_, r)| r.action != Action::Delete)
            .chain(writes.rev().filter(|(_, r)| r.action == Action::Delete))
        {
            check_cancelled()?;
            let rel = &r.path;
            let parent = rel.parent().unwrap();
            let name = Path::new(rel.file_name().unwrap());
            let slot = PathBuf::from(i.to_string());
            let dir = dst.dir(parent)?;
            let old = job.right.get(rel);
            if let Some(s) = job.left.get(rel) {
                let actual = scan::at(&src.dir(parent)?, name, false)?;
                require(actual == without_digest(s), rel)?;
            } else {
                src.confirm_absence(job, rel)?;
            }
            if let Some(d) = old {
                let actual = scan::at(&dir, name, false)?;
                // Earlier child publications change directory timestamps.
                require(
                    if d.kind == Kind::Dir {
                        actual.kind == Kind::Dir
                            && identity(&actual) == identity(d)
                            && actual.mode == d.mode
                    } else {
                        actual == without_digest(d)
                    },
                    rel,
                )?;
            }
            if !parent.as_os_str().is_empty() && job.left.contains_key(parent) {
                finish.insert(parent);
            }
            writeln!(self.log, "begin {i}")?;
            match r.action {
                Action::Add | Action::Update => {
                    let staged = &self.slots[&i];
                    require(
                        scan::at(&self.fd, &slot, false)? == without_digest(staged),
                        rel,
                    )?;
                    let how = if old.is_some() {
                        RenameFlags::EXCHANGE
                    } else {
                        RenameFlags::NOREPLACE
                    };
                    renameat_with(&self.fd, &slot, &dir, name, how)?;
                    let live = scan::at(&dir, name, false)?;
                    require(
                        identity(&live) == identity(staged)
                            && matches_content(&live, &without_digest(staged)),
                        rel,
                    )?;
                    if live.kind == Kind::Dir {
                        dst.dirs.insert(rel.clone(), identity(&live));
                        finish.insert(rel.as_path());
                    }
                    self.slots.remove(&i);
                }
                Action::Delete => {
                    if old.unwrap().kind == Kind::Dir {
                        let child = dst.dir(rel)?;
                        for item in rustix::fs::Dir::read_from(&child)? {
                            require(matches!(item?.file_name().to_bytes(), b"." | b".."), rel)?;
                        }
                    }
                    renameat_with(&dir, name, &self.fd, &slot, RenameFlags::NOREPLACE)?;
                }
                Action::Metadata => {
                    let s = &job.left[rel];
                    if s.kind == Kind::Dir {
                        finish.insert(rel.as_path());
                    } else {
                        let f = read_file(&dir, name, old.unwrap())?;
                        attributes(&f, s)?;
                        require(
                            matches_content(&scan::at(&dir, name, false)?, &without_digest(s)),
                            rel,
                        )?;
                    }
                }
                _ => unreachable!(),
            }
            if let Some(expected) = old.filter(|_| r.action != Action::Metadata) {
                let moved = scan::at(&self.fd, &slot, job.checksum)?;
                require(
                    identity(&moved) == identity(expected)
                        && matches_content(&moved, expected)
                        && (moved.kind == Kind::Dir || moved.links == 1),
                    rel,
                )?;
                self.slots.insert(i, moved);
            }
            writeln!(self.log, "done {i}")?;
        }
        for rel in finish.into_iter().rev() {
            check_cancelled()?;
            let dir = dst.dir(rel)?;
            let s = &job.left[rel];
            writeln!(self.log, "finalize {rel:?}")?;
            attributes(&dir, s)?;
            let d = dir.metadata()?;
            require(
                d.mode() & 0o7777 == s.mode && (d.mtime(), d.mtime_nsec()) == s.mtime,
                rel,
            )?;
        }
        // An extra child in a displaced directory stops cleanup. Never purge
        // a subtree merely because its parent was on a deletion list.
        self.check_slots(job)?;
        writeln!(self.log, "committed")?;
        self.log.sync_data()?;
        Ok(())
    }
    fn cleanup(&self, dst: &Tree) -> io::Result<()> {
        require(
            opened(&directory(&dst.root, Path::new(TRANSACTION))?)? == opened(&self.fd)?,
            &self.path,
        )?;
        require(
            identity(&scan::at(&self.fd, Path::new("journal"), false)?) == opened(&self.log)?,
            &self.path,
        )?;
        for (i, s) in &self.slots {
            let slot = PathBuf::from(i.to_string());
            require(
                scan::at(&self.fd, &slot, false)? == without_digest(s),
                &slot,
            )?;
            let flags = if s.kind == Kind::Dir {
                AtFlags::REMOVEDIR
            } else {
                AtFlags::empty()
            };
            unlinkat(&self.fd, &slot, flags)?;
        }
        for item in rustix::fs::Dir::read_from(&self.fd)? {
            require(
                matches!(item?.file_name().to_bytes(), b"." | b".." | b"journal"),
                &self.path,
            )?;
        }
        unlinkat(&self.fd, "journal", AtFlags::empty())?;
        unlinkat(&dst.root, TRANSACTION, AtFlags::REMOVEDIR)?;
        Ok(())
    }
}

fn without_digest(s: &Stamp) -> Stamp {
    Stamp {
        digest: None,
        ..s.clone()
    }
}

impl Tree {
    // For a missing subtree, prove the very first missing name relative
    // to the nearest reviewed source directory. A vanished root is an error.
    fn confirm_absence(&self, job: &Review, rel: &Path) -> io::Result<()> {
        let root = std::fs::symlink_metadata(&job.source)?;
        require(
            root.is_dir() && (root.dev(), root.ino()) == opened(&self.root)?,
            &job.source,
        )?;
        let missing = rel
            .ancestors()
            .find(|p| p.parent().is_some_and(|dir| self.dirs.contains_key(dir)))
            .ok_or_else(|| io::Error::other("missing source parent"))?;
        let parent = self.dir(missing.parent().unwrap())?;
        match rustix::fs::statat(
            &parent,
            missing.file_name().unwrap(),
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Err(rustix::io::Errno::NOENT) => Ok(()),
            Err(e) => Err(e.into()),
            Ok(_) => Err(io::Error::other(format!("source appeared: {missing:?}"))),
        }
    }
}

// The library caller can retain a Review indefinitely. Check the entire
// scope under lock, and again after staging, before touching live entries.
fn revalidate(job: &Review, staging: bool) -> io::Result<()> {
    // Identical inventories imply the same name and alias checks. Rewalk
    // each endpoint independently, retaining all mount and identity guards.
    let check = |root: &Path, expected: &super::Inventory, staged| {
        let actual = scan::rescan(root, &job.exclusions, staged)?;
        require(actual.len() == expected.len(), root)?;
        for ((path, now), (rel, prior)) in actual.iter().zip(expected) {
            check_cancelled()?;
            let same = if staged && path.as_os_str().is_empty() {
                // Creating the private transaction changes the container's timestamps and link count.
                identity(now) == identity(prior) && now.mode == prior.mode
            } else {
                *now == without_digest(prior) && now.link_text() == prior.link_text()
            };
            require(path == rel && same, rel)?;
        }
        Ok(())
    };
    scan::parallel(
        || check(&job.source, &job.left, false),
        || check(&job.destination, &job.right, staging),
    )?;
    Ok(())
}

// Catch inaccessible occupied parents and unreadable metadata targets before
// staging. Never widen permissions temporarily to make a transfer work.
fn preflight(job: &Review, dst: &Tree) -> io::Result<()> {
    use rustix::fs::{accessat, Access};
    let mut checked = BTreeSet::new();
    for row in job.rows.iter().filter(|r| r.action.writes()) {
        check_cancelled()?;
        let parent = row.path.parent().unwrap();
        if !dst.dirs.contains_key(parent) {
            continue;
        }
        if row.action == Action::Metadata {
            let old = &job.right[&row.path];
            if old.kind == Kind::File {
                read_file(
                    &dst.dir(parent)?,
                    Path::new(row.path.file_name().unwrap()),
                    old,
                )?;
            }
        } else if checked.insert(parent) {
            let dir = dst.dir(parent)?;
            require(dir.metadata()?.mode() & 0o222 != 0, parent)?;
            accessat(
                &dir,
                ".",
                Access::WRITE_OK | Access::EXEC_OK,
                AtFlags::EACCESS,
            )
            .map_err(|e| io::Error::other(format!("cannot write destination {parent:?}: {e}")))?;
        }
    }
    Ok(())
}

pub(super) fn execute(job: &Review, mut progress: impl FnMut(&Path, u64, u64)) -> io::Result<()> {
    check_cancelled()?;
    #[cfg(target_os = "macos")]
    let _policy = scan::inhibit_hydration()?;
    let src = Tree::pin(&job.source, &job.left)?;
    let mut dst = Tree::pin(&job.destination, &job.right)?;
    flock(&src.root, FlockOperation::NonBlockingLockShared)?;
    flock(&dst.root, FlockOperation::NonBlockingLockExclusive)?;
    revalidate(job, false)?;
    if !job.rows.iter().any(|r| r.action.writes()) {
        return Ok(());
    }
    preflight(job, &dst)?;
    let mut tx = Transaction::begin(job, &dst)?;
    let result = (|| {
        tx.stage(job, &src, &mut progress)?;
        check_cancelled()?;
        tx.publish(job, &src, &mut dst)?;
        tx.cleanup(&dst)
    })();
    result.map_err(|e: io::Error| {
        if !tx.publishing && check_cancelled().is_err() && tx.cleanup(&dst).is_ok() {
            return io::Error::other("Stopped before publication");
        }
        io::Error::new(
            e.kind(),
            format!(
                "{e}; incomplete job, inspect {:?} and its journal before retrying",
                tx.path
            ),
        )
    })
}
