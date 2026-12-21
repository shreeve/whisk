//! A job records private slot identities before the first rename. Reconciliation
//! only observes names. It never replays a write or removes an uncertain object.
use super::scan::{self, Kind, Root, Stamp};
use super::tree::{self, Tree};
use super::{mutation, store::Store, Action, CopyTotals, Record};
use crate::Skipped;
use rustix::fs::{self, flock, openat, renameat_with, FlockOperation, Mode, OFlags, RenameFlags};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use xxhash_rust::xxh3::{xxh3_64, xxh3_64_with_seed};

const PENDING: &str = ".whisk-transaction";
const TREE_ADD: u8 = 4;
const DIRECTORY: OFlags = OFlags::DIRECTORY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CopyOutcome {
    /// Approved entries and logical bytes remaining in scope after skips.
    pub planned: usize,
    pub bytes_to_copy: u64,
    pub published: usize,
    pub published_bytes: u64,
    pub staged: usize,
    pub uncertain: usize,
    /// Source special files, vanished entries, and unstable files. Display the count
    /// even when zero entries were published, and log every path and type.
    pub skipped: Vec<Skipped>,
    /// Only the active transaction can be acknowledged after inspection.
    pub pending: bool,
    pub(super) committed: bool,
    // Bind acknowledgment to the inspected journal, including both record streams.
    pub(super) evidence: (u64, u64, u64, u64),
}

impl CopyOutcome {
    /// A lost acknowledgment can be resolved only for a committed, verified job.
    pub fn complete(&self) -> bool {
        self.committed
            && self.published == self.planned
            && self.uncertain == 0
            && self.published_bytes == self.bytes_to_copy
    }
}

fn invalid() -> io::Error {
    io::Error::other("unrecognized or incomplete copy journal; preserve the private folder")
}

fn private(file: &File, directory: bool) -> io::Result<()> {
    let m = file.metadata()?;
    // SAFETY: geteuid takes no arguments and has no side effects.
    if m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
        || (directory && !m.is_dir())
        || (!directory && (!m.is_file() || m.nlink() != 1))
    {
        return Err(io::Error::other("expected owner-only recovery storage"));
    }
    Ok(())
}

// Only approved jobs pass a source and may create the private directory.
// Inspection resolves the same path without changing the filesystem.
pub(super) fn peer_storage(
    path: &Path,
    destination: &Root,
    create: Option<&super::remote::Source>,
) -> io::Result<PathBuf> {
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(invalid());
    }
    destination.check_identity()?;
    let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(invalid)?);
    if !home.is_absolute() {
        return Err(invalid());
    }
    // sshd can supply Darwin's /tmp or /var aliases. Only normalize HOME,
    // never a user-selected destination or a recovery directory.
    let home = home.canonicalize()?;
    let account = Root::open(&home)?;
    let (base, parent, name) = if account.initial.dev == destination.initial.dev {
        (home, account, ".pairsync-recovery".to_owned())
    } else {
        let mut mount = path.to_owned();
        let mut current = destination.pin()?;
        while let Some(next) = mount.parent() {
            let ancestor = Root::open(next)?;
            if ancestor.initial.dev != destination.initial.dev {
                break;
            }
            current = ancestor;
            mount = next.to_owned();
        }
        if mount == Path::new("/") || current.initial.ino == destination.initial.ino {
            return Err(io::Error::other(
                "choose a folder inside the destination volume",
            ));
        }
        // SAFETY: geteuid takes no arguments and has no side effects.
        let uid = unsafe { libc::geteuid() };
        (mount, current, format!(".pairsync-recovery-{uid}"))
    };
    parent.require_outside(destination)?;
    if let Some(source) = create {
        source.require_outside(&parent)?;
        destination.check_identity()?;
        parent.check_identity()?;
        match fs::mkdirat(&parent.fd, name.as_str(), Mode::from_raw_mode(0o700)) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => (),
            Err(e) => return Err(e.into()),
        }
    }
    let storage = base.join(&name);
    let root = Root::open(&storage)?;
    private(&root.fd, true)?;
    if root.initial.dev != destination.initial.dev
        || scan::lookup(&parent.fd, OsStr::new(&name))? != root.initial
    {
        return Err(invalid());
    }
    root.check_pair(destination)?;
    if let Some(source) = create {
        source.check_pair(&root)?;
    }
    Ok(storage)
}

pub(super) struct RecoveryLock(Root);

impl std::ops::Deref for RecoveryLock {
    type Target = Root;

    fn deref(&self) -> &Root {
        &self.0
    }
}

impl Drop for RecoveryLock {
    fn drop(&mut self) {
        // A duplicate descriptor can outlive this job, even briefly during
        // process launch. Release the lock before the next inspection.
        while flock(&self.fd, FlockOperation::Unlock) == Err(rustix::io::Errno::INTR) {}
    }
}

pub(super) fn lock(path: &Path, destination: &Root) -> io::Result<RecoveryLock> {
    let root = Root::open(path)?;
    private(&root.fd, true)?;
    root.check_pair(destination)?;
    if root.initial.dev != destination.initial.dev {
        return Err(io::Error::other(
            "recovery storage must be on the destination volume",
        ));
    }
    // One writer or inspector at a time, confined to the private store.
    flock(&root.fd, FlockOperation::NonBlockingLockExclusive)?;
    let root = RecoveryLock(root);
    root.revalidate()?;
    Ok(root)
}

fn optional(dir: &File, name: &OsStr) -> io::Result<Option<Stamp>> {
    match scan::lookup(dir, name) {
        Ok(stamp) => Ok(Some(stamp)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(super) fn absent(dir: &File, name: &OsStr) -> io::Result<()> {
    if optional(dir, name)?.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("occupied target: {name:?}"),
        ));
    }
    Ok(())
}

fn receipt(id: &str) -> io::Result<String> {
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    Ok(format!(".whisk-complete-{id}"))
}

// Detect accidental edits, truncation, and records from a different job.
// The owner-only directory remains the trust boundary.
const MAX_LINE: usize = 32_768;

struct Log {
    file: BufWriter<File>,
    buf: Vec<u8>,
    checksum: u64,
}

impl Log {
    fn append(
        &mut self,
        encode: impl FnOnce(&mut Vec<u8>) -> serde_json::Result<()>,
    ) -> io::Result<()> {
        self.buf.clear();
        encode(&mut self.buf)?;
        if self.buf.len() + 18 > MAX_LINE {
            return Err(io::Error::other("copy journal record too large"));
        }
        self.checksum = xxh3_64_with_seed(&self.buf, self.checksum);
        self.file.write_all(&self.buf)?;
        writeln!(self.file, " {:016x}", self.checksum)
    }
}

fn create(dir: &File, name: &str, id: &str) -> io::Result<Log> {
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let file = openat(dir, name, flags, Mode::from_raw_mode(0o600))?.into();
    private(&file, false)?;
    Ok(Log {
        file: BufWriter::new(file),
        buf: Vec::new(),
        checksum: xxh3_64(id.as_bytes()),
    })
}

pub(super) struct Transaction {
    pub(super) name: String,
    pub(super) dir: File,
    intent: Log,
    installed: Log,
    intent_stamp: Option<Stamp>,
    tree_seal: Option<Stamp>,
    slots: usize,
    retired: Store,
    displaced_groups: HashMap<(u64, u64), (Stamp, Vec<usize>)>,
}

impl Transaction {
    pub(super) fn begin(
        root: &Root,
        dest: &Root,
        id: &str,
        count: usize,
        review: &super::Review,
        anchors: usize,
    ) -> io::Result<Self> {
        for entry in fs::Dir::read_from(&root.fd)? {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            if name == PENDING.as_bytes() {
                let id = pending_id(root, dest)?;
                return Err(io::Error::other(format!(
                    "Inspect interrupted job {id} before copying."
                )));
            }
            if name.starts_with(b".stage-") {
                return Err(io::Error::other(
                    "inspect outstanding recovery work before copying",
                ));
            }
        }
        absent(&root.fd, OsStr::new(&receipt(id)?))?;
        // A preparatory stage cannot have published anything. Only the
        // transition to PENDING interlocks subsequent writers after a crash.
        let name = format!(".whisk-preparing-{id}");
        fs::mkdirat(&root.fd, name.as_str(), Mode::from_raw_mode(0o700))?;
        let dir = openat(&root.fd, name.as_str(), DIRECTORY, Mode::empty())?.into();
        private(&dir, true)?;
        let mut intent = create(&dir, "intent", id)?;
        let installed = create(&dir, "installed", id)?;
        intent.append(|buf| {
            serde_json::to_writer(
                buf,
                &(
                    id,
                    dest.initial.dev,
                    dest.initial.ino,
                    count,
                    review.summary.skipped,
                    anchors,
                ),
            )
        })?;
        if review.summary.skipped > 0 {
            for item in review.skipped() {
                review.cancel.check()?;
                let item = item?;
                intent.append(|buf| {
                    serde_json::to_writer(buf, &(item.path.as_os_str().as_bytes(), item.kind))
                })?;
            }
        }
        if anchors > 0 {
            for item in super::records(&review.records) {
                review.cancel.check()?;
                let item = item?;
                if let Some(d) = item.destination.filter(|d| d.kind == Kind::Dir) {
                    intent.append(|buf| {
                        serde_json::to_writer(buf, &(item.row.path.as_os_str().as_bytes(), d.ino))
                    })?;
                }
            }
        }
        intent.file.flush()?;
        Ok(Self {
            name,
            dir,
            intent,
            installed,
            intent_stamp: None,
            tree_seal: None,
            slots: 0,
            retired: Store::new(),
            displaced_groups: HashMap::new(),
        })
    }

    pub(super) fn record(
        &mut self,
        item: &Record,
        digest: Option<u128>,
        edited: bool,
        original: Option<&Stamp>,
        tree: bool,
    ) -> io::Result<()> {
        let name = item.row.path.as_os_str();
        let source = item
            .source
            .as_ref()
            .or(item.destination.as_ref())
            .ok_or_else(invalid)?;
        let staged = item.destination.as_ref();
        let operation = if tree {
            if item.row.action != Action::Add || original.is_some() {
                return Err(invalid());
            }
            TREE_ADD
        } else if item.row.action == Action::Delete {
            3u8
        } else if mutation::in_place(item) {
            2
        } else if mutation::swaps(item) {
            1
        } else {
            0
        };
        self.slots += usize::from(mutation::private_slot(item) && staged.is_some());
        self.intent.append(|buf| {
            serde_json::to_writer(
                buf,
                &(
                    name.as_bytes(),
                    operation,
                    original.map(displaced),
                    (operation == 2).then_some((source.mode, source.mtime)),
                    source.kind == Kind::Link,
                    (source.kind == Kind::Dir).then_some((source.mode, source.mtime)),
                    digest,
                    edited,
                    staged.map(|s| {
                        (
                            s.dev,
                            s.ino,
                            s.links,
                            s.size,
                            s.mode,
                            s.mtime,
                            s.ctime,
                            s.target.as_deref().map(OsStr::as_bytes),
                        )
                    }),
                ),
            )
        })
    }

    // Exchange advances ctime on *all* names for the old inode. Accept only
    // the exact version witnessed after the preceding exchange.
    pub(super) fn previous<'a>(&'a self, original: &'a Stamp) -> &'a Stamp {
        self.displaced_groups
            .get(&(original.dev, original.ino))
            .map_or(original, |(stamp, _)| stamp)
    }

    pub(super) fn retire(
        &mut self,
        index: usize,
        item: &Record,
        stamp: Stamp,
        scratch: impl FnOnce() -> io::Result<File>,
    ) -> io::Result<()> {
        if stamp.kind == Kind::File && stamp.links > 1 {
            let group = self
                .displaced_groups
                .entry((stamp.dev, stamp.ino))
                .or_insert_with(|| (stamp.clone(), Vec::new()));
            group.0 = stamp;
            group.1.push(index);
            return Ok(());
        }
        let mut row = item.row.clone();
        row.path = index.to_string().into();
        self.retired.push(
            Record {
                row,
                source: None,
                destination: Some(stamp),
            },
            scratch,
        )
    }

    pub(super) fn check_location(&self, root: &Root) -> io::Result<()> {
        root.check_identity()?;
        let m = self.dir.metadata()?;
        let named = scan::lookup(&root.fd, OsStr::new(&self.name))?;
        if (named.dev, named.ino) != (m.dev(), m.ino()) {
            return Err(invalid());
        }
        private(&self.dir, true)?;
        if let Some(stamp) = &self.intent_stamp {
            scan::check_regular(
                &self.dir,
                OsStr::new("intent"),
                self.intent.file.get_ref(),
                stamp,
            )?;
        }
        let name = OsStr::new("installed");
        let stamp = scan::lookup(&self.dir, name)?;
        if stamp.links != 1
            || (self.name != PENDING
                && self
                    .tree_seal
                    .as_ref()
                    .map_or(stamp.size != 0, |s| s != &stamp))
        {
            return Err(invalid());
        }
        scan::check_regular(&self.dir, name, self.installed.file.get_ref(), &stamp)
    }

    pub(super) fn prepare(&mut self, root: &Root, tree: bool) -> io::Result<()> {
        if tree {
            self.slots = 1;
        }
        self.intent.file.flush()?;
        self.intent.file.get_ref().sync_all()?;
        let stamp = scan::lookup(&self.dir, OsStr::new("intent"))?;
        if stamp.links != 1 {
            return Err(invalid());
        }
        self.intent_stamp = Some(stamp);
        self.check_location(root)?;
        check_count(&self.dir, self.slots)?;
        self.dir.sync_all()?;
        root.fd.sync_all()
    }

    pub(super) fn activate(&mut self, root: &Root) -> io::Result<()> {
        self.check_location(root)?;
        check_count(&self.dir, self.slots)?;
        renameat_with(
            &root.fd,
            self.name.as_str(),
            &root.fd,
            PENDING,
            RenameFlags::NOREPLACE,
        )?;
        self.name = PENDING.to_owned();
        root.fd.sync_all()?;
        self.check_location(root)
    }

    // The source root vanished on the last check, before any public rename.
    // A crash while dismantling the private tree must leave a preparation,
    // never a pending journal that describes a half-removed sealed tree.
    pub(super) fn withdraw_tree(&mut self, root: &Root, id: &str) -> io::Result<()> {
        if self.name != PENDING || self.tree_seal.is_none() {
            return Err(invalid());
        }
        self.check_location(root)?;
        let name = format!(".whisk-preparing-{id}");
        renameat_with(
            &root.fd,
            PENDING,
            &root.fd,
            name.as_str(),
            RenameFlags::NOREPLACE,
        )?;
        self.name = name;
        root.fd.sync_all()?;
        self.check_location(root)
    }

    // The single root rename can make all children visible before the first
    // installed row. Persist withdrawals before activation so inspection on
    // either side of the rename never has to infer skips from absence.
    pub(super) fn seal_tree(
        &mut self,
        withdrawn: &std::collections::HashSet<PathBuf>,
        edited: &std::collections::HashSet<PathBuf>,
    ) -> io::Result<()> {
        self.installed
            .append(|buf| serde_json::to_writer(buf, &withdrawn.len()))?;
        for path in withdrawn {
            self.installed.append(|buf| {
                serde_json::to_writer(buf, &(path.as_os_str().as_bytes(), edited.contains(path)))
            })?;
        }
        self.flush_tree()
    }

    pub(super) fn flush_tree(&mut self) -> io::Result<()> {
        self.installed.file.flush()?;
        self.installed.file.get_ref().sync_all()?;
        self.tree_seal = Some(scan::lookup(&self.dir, OsStr::new("installed"))?);
        Ok(())
    }

    /// Only before activation. Any unaccounted slot keeps the preparation
    /// directory for inspection; never remove a directory recursively.
    pub(super) fn discard(
        &self,
        root: &Root,
        staged: &Store,
        batch: impl Iterator<Item = Record>,
    ) -> io::Result<()> {
        if self.name == PENDING {
            return Err(invalid());
        }
        self.check_location(root)?;
        let mut groups = std::collections::HashMap::new();
        for (i, record) in super::records(staged).chain(batch.map(Ok)).enumerate() {
            let item = record?;
            if mutation::private_slot(&item) {
                if let Some(mut stamp) = item.destination {
                    let slot = i.to_string();
                    let name = OsStr::new(&slot);
                    if stamp.kind == Kind::File && stamp.links > 1 {
                        let removed = groups.entry((stamp.dev, stamp.ino)).or_insert(0u64);
                        let actual = scan::lookup(&self.dir, name)?;
                        if *removed > 0 {
                            stamp.ctime = actual.ctime;
                        }
                        stamp.links = stamp.links.checked_sub(*removed).ok_or_else(invalid)?;
                        if actual != stamp {
                            return Err(invalid());
                        }
                        fs::unlinkat(&self.dir, name, fs::AtFlags::empty())?;
                        *removed += 1;
                    } else {
                        super::stage::remove_new_slot(&self.dir, name, &stamp)?;
                    }
                }
            }
        }
        check_count(&self.dir, 0)?;
        self.check_location(root)?;
        for file in ["installed", "intent"] {
            fs::unlinkat(&self.dir, file, fs::AtFlags::empty())?;
        }
        fs::unlinkat(&root.fd, self.name.as_str(), fs::AtFlags::REMOVEDIR)?;
        Ok(())
    }

    pub(super) fn check_slot(&self, index: usize, expected: &Stamp) -> io::Result<String> {
        let slot = index.to_string();
        if scan::lookup(&self.dir, OsStr::new(&slot))? != *expected
            || !(expected.kind == Kind::Dir
                || (expected.kind == Kind::File && expected.links > 0)
                || (expected.kind == Kind::Link && expected.links == 1))
        {
            return Err(io::Error::other("private stage changed"));
        }
        Ok(slot)
    }

    // A null timestamp explicitly records an omitted source. An absent
    // record after a crash is never enough to infer that a skip occurred.
    pub(super) fn installed(
        &mut self,
        index: usize,
        live: Option<&Stamp>,
        edited: bool,
        parent: Option<&tree::Parent<'_>>,
    ) -> io::Result<()> {
        let touched = match parent {
            None | Some(tree::Parent::Root(_)) => None,
            Some(dir) => Some(scan::metadata(fs::fstat(&**dir)?)?.ctime),
        };
        self.installed.append(|buf| {
            serde_json::to_writer(buf, &(index, live.map(|s| s.ctime), edited, touched))
        })
    }

    pub(super) fn finish(
        mut self,
        root: &Root,
        dest: &Root,
        id: &str,
        totals: CopyTotals,
        verify: impl FnMut(&OsStr, Option<&Stamp>, bool, Option<(u128, Time)>) -> io::Result<()>,
    ) -> io::Result<CopyOutcome> {
        self.installed.file.flush()?;
        self.installed.file.get_ref().sync_all()?;
        self.check_location(root)?;
        self.retired.finish()?;
        let mut count = self.retired.len();
        for (stamp, slots) in self.displaced_groups.values() {
            if slots.len() as u64 != stamp.links {
                return Err(invalid());
            }
            for &index in slots {
                self.check_slot(index, stamp)?;
            }
            count += slots.len();
        }
        check_count(&self.dir, count)?;
        let mut outcome = reconcile(&self.dir, dest, id, true, verify)?;
        if outcome.planned != totals.entries
            || outcome.bytes_to_copy != totals.bytes
            || outcome.published != outcome.planned
            || outcome.uncertain != 0
        {
            return Err(io::Error::other(
                "final verification failed; inspect the journal",
            ));
        }
        self.check_location(root)?;
        dest.check_identity()?;
        for (mut stamp, slots) in std::mem::take(&mut self.displaced_groups).into_values() {
            // All aliases have been checked privately. Hold the inode open so
            // the post-unlink version is independent of the remaining names.
            let fd = scan::open_regular(&self.dir, OsStr::new(&slots[0].to_string()), &stamp)?;
            for index in slots {
                let slot = self.check_slot(index, &stamp)?;
                fs::unlinkat(&self.dir, slot.as_str(), fs::AtFlags::empty())?;
                let after = scan::metadata(fs::fstat(&fd)?)?;
                stamp.links -= 1;
                stamp.ctime = after.ctime;
                if after != stamp {
                    return Err(invalid());
                }
            }
        }
        for item in super::records(&self.retired) {
            let item = item?;
            mutation::discard(
                &self.dir,
                item.row.path.to_str().ok_or_else(invalid)?,
                item.destination.as_ref().ok_or_else(invalid)?,
            )?;
        }
        check_count(&self.dir, 0)?;
        self.check_location(root)?;
        renameat_with(
            &root.fd,
            PENDING,
            &root.fd,
            receipt(id)?.as_str(),
            RenameFlags::NOREPLACE,
        )?;
        root.fd.sync_all()?;
        outcome.committed = true;
        Ok(outcome)
    }
}

fn check_count(dir: &File, expected: usize) -> io::Result<()> {
    let mut slots = 0;
    for entry in fs::Dir::read_from(dir)? {
        let entry = entry?;
        match entry.file_name().to_bytes() {
            b"." | b".." | b"intent" | b"installed" => continue,
            _ => slots += 1,
        }
    }
    if slots != expected {
        return Err(invalid());
    }
    Ok(())
}

fn reader(dir: &File, name: &str) -> io::Result<BufReader<File>> {
    let name = OsStr::new(name);
    let expected = scan::lookup(dir, name)?;
    let file = scan::open_regular(dir, name, &expected)?;
    private(&file, false)?;
    Ok(BufReader::new(file))
}

type Header = (String, u64, u64, usize, usize, usize);

// A client without a saved locator can discover the ID for this destination.
// This is only a hint: inspection still has to reconcile the full journal.
fn pending_id(root: &Root, dest: &Root) -> io::Result<String> {
    let dir = openat(&root.fd, PENDING, DIRECTORY, Mode::empty())?.into();
    private(&dir, true)?;
    let mut intent = reader(&dir, "intent")?;
    let mut buf = Vec::new();
    let stored = read_record(&mut intent, &mut buf)?;
    let (job, dev, ino, ..): Header = serde_json::from_slice(&buf)?;
    receipt(&job)?;
    if xxh3_64_with_seed(&buf, xxh3_64(job.as_bytes())) != stored {
        return Err(invalid());
    }
    if (dev, ino) != (dest.initial.dev, dest.initial.ino) {
        return Err(io::Error::other(format!(
            "Inspect interrupted job {job} in its original destination before copying."
        )));
    }
    Ok(job)
}

fn read_record(input: &mut BufReader<File>, buf: &mut Vec<u8>) -> io::Result<u64> {
    buf.clear();
    input.take(MAX_LINE as u64).read_until(b'\n', buf)?;
    let end = buf.len().checked_sub(18).ok_or_else(invalid)?;
    if buf.last() != Some(&b'\n') || buf[end] != b' ' {
        return Err(invalid());
    }
    let hex = std::str::from_utf8(&buf[end + 1..end + 17]).map_err(|_| invalid())?;
    let stored = u64::from_str_radix(hex, 16).map_err(|_| invalid())?;
    buf.truncate(end);
    Ok(stored)
}

fn line(input: &mut BufReader<File>, buf: &mut Vec<u8>, checksum: &mut u64) -> io::Result<()> {
    let stored = read_record(input, buf)?;
    *checksum = xxh3_64_with_seed(buf, *checksum);
    if stored != *checksum {
        return Err(invalid());
    }
    Ok(())
}

type Time = (i64, i64);
// Exchange changes ctime. Retain all other reviewed fields, including raw
// link text. Bind later acknowledgment to the observed ctime separately.
type Original = (u64, u64, u64, u32, Time, Option<Vec<u8>>, u64);
fn displaced(s: &Stamp) -> Original {
    (
        s.dev,
        s.ino,
        s.size,
        s.mode,
        s.mtime,
        s.target.as_deref().map(|t| t.as_bytes().to_vec()),
        s.links,
    )
}

fn was_displaced(actual: &Stamp, old: &Original) -> bool {
    matches!(actual.kind, Kind::File | Kind::Link) && displaced(actual) == *old
}
type Slot = (u64, u64, u64, u64, u32, Time, Time, Option<Vec<u8>>);
type Entry = (
    Vec<u8>,
    u8,
    Option<Original>,
    Option<(u32, Time)>,
    bool,
    Option<(u32, Time)>,
    Option<u128>,
    bool,
    Option<Slot>,
);

fn reconcile(
    dir: &File,
    dest: &Root,
    id: &str,
    require_installed: bool,
    mut verify: impl FnMut(&OsStr, Option<&Stamp>, bool, Option<(u128, Time)>) -> io::Result<()>,
) -> io::Result<CopyOutcome> {
    let mut intent = reader(dir, "intent")?;
    let mut installed = reader(dir, "installed")?;
    let mut buf = Vec::new();
    let mut intent_sum = xxh3_64(id.as_bytes());
    let mut installed_sum = intent_sum;
    let mut private_slots = 0;
    let mut observed = 0;
    line(&mut intent, &mut buf, &mut intent_sum)?;
    let (job, dev, ino, count, skipped, anchors): Header = serde_json::from_slice(&buf)?;
    if job != id || (dev, ino) != (dest.initial.dev, dest.initial.ino) {
        return Err(invalid());
    }
    let mut outcome = CopyOutcome {
        planned: count,
        bytes_to_copy: 0,
        published: 0,
        published_bytes: 0,
        staged: 0,
        uncertain: 0,
        skipped: Vec::new(),
        committed: false,
        pending: false,
        evidence: (0, 0, 0, 0),
    };
    for _ in 0..skipped {
        line(&mut intent, &mut buf, &mut intent_sum)?;
        let (bytes, label): (Vec<u8>, String) = serde_json::from_slice(&buf)?;
        let name = OsStr::from_bytes(&bytes);
        tree::validate(Path::new(name))?;
        let kind = [
            Skipped::PIPE,
            Skipped::SOCKET,
            Skipped::BLOCK,
            Skipped::CHARACTER,
            Skipped::OTHER,
        ]
        .into_iter()
        .find(|&kind| kind == label)
        .ok_or_else(invalid)?;
        outcome.skipped.push(Skipped {
            path: name.into(),
            kind,
        });
    }
    // Directory, file, and link passes each list parents in traversal order,
    // with siblings sorted by raw name. Never resolve an unchecked ancestor.
    let mut previous = None;
    let mut directories = Tree::default();
    for _ in 0..anchors {
        line(&mut intent, &mut buf, &mut intent_sum)?;
        let (bytes, ino): (Vec<u8>, u64) = serde_json::from_slice(&buf)?;
        let path = Path::new(OsStr::from_bytes(&bytes));
        tree::validate(path)?;
        let mut stamp = dest.initial.clone();
        stamp.ino = ino;
        directories.remember(path, &stamp)?;
    }
    let mut unavailable = std::collections::HashSet::new();
    let mut branch = None;
    let mut container = None;
    let mut private_dirs = Tree::default();
    let mut private_entries = 0usize;
    let mut accounted = 0usize;
    let mut withdrawals = HashMap::new();
    let mut groups = std::collections::HashMap::new();
    let mut touched = HashMap::new();
    for i in 0..count {
        line(&mut intent, &mut buf, &mut intent_sum)?;
        let (bytes, operation, original, desired, link, directory, digest, mut edited, staged): Entry =
            serde_json::from_slice(&buf)?;
        let nested = operation == TREE_ADD;
        let operation = if nested { 0 } else { operation };
        if operation > 3
            || (operation == 2) != desired.is_some()
            || (operation == 1) != original.is_some()
        {
            return Err(invalid());
        }
        let name = OsStr::from_bytes(&bytes);
        let path = Path::new(name);
        tree::validate(path)?;
        let leaf = path.file_name().ok_or_else(invalid)?;
        if i == 0 && nested {
            if directory.is_none() || path.parent() != Some(Path::new("")) || anchors != 0 {
                return Err(invalid());
            }
            branch = Some(path.to_owned());
            line(&mut installed, &mut buf, &mut installed_sum)?;
            let removed: usize = serde_json::from_slice(&buf)?;
            if removed > count {
                return Err(invalid());
            }
            for _ in 0..removed {
                line(&mut installed, &mut buf, &mut installed_sum)?;
                let (raw, changed): (Vec<u8>, bool) = serde_json::from_slice(&buf)?;
                if withdrawals
                    .insert(OsString::from_vec(raw), changed)
                    .is_some()
                {
                    return Err(invalid());
                }
            }
            if !require_installed {
                if let Some(s) = optional(dir, OsStr::new("tree"))? {
                    let base = scan::open_directory(dir, OsStr::new("tree"), (s.dev, s.ino))?;
                    private(&base, true)?;
                    private_slots = 1;
                    private_entries = tree::count_children(&base)?;
                    if private_entries > 1 {
                        return Err(invalid());
                    }
                    container = Some(base);
                }
            }
        }
        if nested != branch.is_some() || branch.as_ref().is_some_and(|p| !path.starts_with(p)) {
            return Err(invalid());
        }
        let (rank, kind) = match (directory.is_some(), link) {
            (true, false) => (0, Kind::Dir),
            (false, false) => (1, Kind::File),
            (false, true) => (2, Kind::Link),
            _ => return Err(invalid()),
        };
        let order = (
            rank,
            path.parent().ok_or_else(invalid)?.to_owned(),
            leaf.to_owned(),
        );
        if operation < 2 && previous.as_ref().is_some_and(|prev| prev >= &order) {
            return Err(invalid());
        }
        previous = Some(order);
        if staged
            .as_ref()
            .is_some_and(|s| s.7.is_some() != link || s.0 != dev || s.2 == 0 || (link && s.2 != 1))
        {
            return Err(invalid());
        }
        let expected = staged.map(
            |(dev, ino, links, size, mode, mtime, ctime, target)| Stamp {
                kind,
                plain: false,
                dev,
                ino,
                links,
                size,
                mode,
                mtime,
                ctime,
                target: target.map(OsString::from_vec),
            },
        );
        let stamp = if !installed.fill_buf()?.is_empty() {
            line(&mut installed, &mut buf, &mut installed_sum)?;
            let (index, changed, late_edit, parent_time): (
                usize,
                Option<Time>,
                bool,
                Option<Time>,
            ) = serde_json::from_slice(&buf)?;
            if index != i || (edited && !late_edit) || (late_edit && changed.is_some()) {
                return Err(invalid());
            }
            edited = late_edit;
            if let Some(time) = parent_time {
                if operation == 2 || changed.is_none() {
                    return Err(invalid());
                }
                if !require_installed {
                    touched.insert(path.parent().ok_or_else(invalid)?.to_owned(), time);
                }
            }
            Some(changed)
        } else if require_installed {
            return Err(invalid());
        } else {
            None
        };
        let stamp = if let Some(changed) = withdrawals.remove(name) {
            if expected.is_none()
                || matches!(stamp, Some(Some(_)))
                || (stamp.is_some() && changed != edited)
            {
                return Err(invalid());
            }
            edited = changed;
            Some(None)
        } else {
            stamp
        };
        let slot = if nested {
            // One exclusive rename moves the entire tree. A crash can leave
            // its empty container even when every name is already visible.
            if let Some(base) = container.as_ref().filter(|_| private_entries > 0) {
                if let Some(e) = expected.as_ref().filter(|_| stamp != Some(None)) {
                    let parent = private_dirs.relative(base, path)?;
                    let s = scan::lookup(&parent, leaf)?;
                    if let Some((mode, mtime)) = directory {
                        if (s.dev, s.ino, s.mode, s.mtime) != (e.dev, e.ino, mode, mtime) {
                            return Err(invalid());
                        }
                        let child = scan::open_directory(&parent, leaf, (s.dev, s.ino))?;
                        private_entries += tree::count_children(&child)?;
                        private_dirs.remember(path, &s)?;
                    }
                    accounted += 1;
                    Some(s)
                } else {
                    None
                }
            } else {
                None
            }
        } else if require_installed {
            None
        } else {
            optional(dir, OsStr::new(&i.to_string()))?
        };
        if let Some(s) = &slot {
            private_slots += usize::from(!nested);
            observed = xxh3_64_with_seed(&s.ctime.0.to_le_bytes(), observed);
            observed = xxh3_64_with_seed(&s.ctime.1.to_le_bytes(), observed);
        }
        let missing = stamp == Some(None) || expected.is_none();
        if edited && (!missing || kind != Kind::File) {
            return Err(invalid());
        }
        verify(
            name,
            expected.as_ref(),
            missing,
            digest.zip(stamp.flatten()),
        )?;
        if missing {
            if slot.is_some() || matches!(stamp, Some(Some(_))) {
                return Err(invalid());
            }
            outcome.planned -= 1;
            if kind == Kind::Dir {
                unavailable.insert(path.to_owned());
            }
            outcome.skipped.push(Skipped {
                path: name.into(),
                kind: if edited {
                    "changed source"
                } else {
                    "missing source"
                },
            });
            continue;
        }
        let expected = expected.ok_or_else(invalid)?;
        let size = if operation < 2 && kind == Kind::File {
            expected.size
        } else {
            0
        };
        outcome.bytes_to_copy = outcome
            .bytes_to_copy
            .checked_add(size)
            .ok_or_else(invalid)?;
        let stamp = stamp.flatten();
        // A private or skipped ancestor has no authorized live descendants.
        // An unrelated occupant at that name cannot supply a directory.
        let live = if unavailable.contains(path.parent().ok_or_else(invalid)?) {
            None
        } else {
            match directories.parent(dest, path) {
                Ok(parent) => optional(&parent, leaf)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(_) if operation == 3 => {
                    // An unexpected ancestor cannot prove absence of its old
                    // descendants. Never follow it to inspect the subtree.
                    outcome.uncertain += 1;
                    continue;
                }
                Err(e) => return Err(e),
            }
        };
        if !require_installed {
            if let Some(s) = &live {
                // A rename may have reached disk without its installed record.
                // Bind acknowledgment to the exact version actually inspected.
                for value in [s.dev, s.ino, s.links, s.ctime.0 as u64, s.ctime.1 as u64] {
                    observed = xxh3_64_with_seed(&value.to_le_bytes(), observed);
                }
            }
        }
        // An exchange can be visible before its installed record is flushed.
        // In that case require both identities, including the displaced one.
        let mut slot = slot;
        if let (Some(old), Some(private)) = (&original, &slot) {
            if was_displaced(private, old) {
                slot = None;
            } else if stamp.is_none()
                && *private == expected
                && live.as_ref().is_some_and(|s| was_displaced(s, old))
            {
                outcome.staged += 1;
                continue;
            } else {
                outcome.uncertain += 1;
                continue;
            }
        } else if original.is_some() && !require_installed && stamp.is_none() {
            outcome.uncertain += 1;
            continue;
        }
        if operation == 3 {
            let matches = |s: &Stamp| {
                if kind == Kind::Dir {
                    (s.kind, s.dev, s.ino, s.mode)
                        == (kind, expected.dev, expected.ino, expected.mode)
                } else {
                    was_displaced(s, &displaced(&expected))
                }
            };
            if live.is_none()
                && slot.as_ref().map_or(stamp.is_some(), |s| {
                    matches(s) && stamp.map_or(true, |time| time == s.ctime)
                })
            {
                outcome.published += 1;
            } else if stamp.is_none()
                && slot.is_none()
                && live.as_ref().is_some_and(|s| {
                    *s == expected
                        || (kind == Kind::Dir && matches(s) && touched.get(path) == Some(&s.ctime))
                })
            {
                outcome.staged += 1;
            } else {
                outcome.uncertain += 1;
            }
            continue;
        }
        if let Some((mode, mtime)) = desired {
            let pending_directory = kind == Kind::Dir
                && live.as_ref().is_some_and(|s| {
                    (s.kind, s.dev, s.ino, s.mode)
                        == (kind, expected.dev, expected.ino, expected.mode)
                        && touched.get(path) == Some(&s.ctime)
                });
            if stamp.is_none()
                && slot.is_none()
                && (live.as_ref() == Some(&expected) || pending_directory)
            {
                outcome.staged += 1;
            } else if stamp.is_some()
                && slot.is_none()
                && live.is_some_and(|s| {
                    (s.dev, s.ino, s.kind, s.mode, s.mtime)
                        == (expected.dev, expected.ino, expected.kind, mode, mtime)
                        && (kind == Kind::Dir
                            || (s.size == expected.size
                                && s.links == expected.links
                                && Some(s.ctime) == stamp))
                })
            {
                outcome.published += 1;
            } else {
                outcome.uncertain += 1;
            }
            continue;
        }
        if directory.is_some() {
            if slot.is_none()
                && live.as_ref().is_some_and(|s| {
                    s.kind == Kind::Dir && (s.dev, s.ino) == (expected.dev, expected.ino)
                })
            {
                directories.remember(path, &expected)?;
            } else {
                unavailable.insert(path.to_owned());
            }
        }
        if kind == Kind::File && expected.links > 1 {
            // Each successful rename advances ctime on every alias. Check
            // the final recorded ctime against the common inode below.
            let group = groups.entry((expected.dev, expected.ino)).or_insert((
                expected.links,
                0u64,
                None,
                None,
            ));
            group.1 += 1;
            // A root rename never changes the children's ctimes, including
            // when the process stops before recording installed versions.
            if nested
                && (slot
                    .as_ref()
                    .or(live.as_ref())
                    .is_some_and(|s| s != &expected)
                    || stamp.is_some_and(|time| time != expected.ctime))
            {
                outcome.uncertain += 1;
                continue;
            }
            match (slot, live) {
                (None, Some(s))
                    if s == (Stamp {
                        ctime: s.ctime,
                        ..expected.clone()
                    }) =>
                {
                    group.2 = Some(s.ctime);
                    group.3 = stamp;
                    outcome.published += 1;
                    outcome.published_bytes += size;
                }
                (Some(s), None)
                    if stamp.is_none()
                        && s == (Stamp {
                            ctime: s.ctime,
                            ..expected
                        }) =>
                {
                    outcome.staged += 1
                }
                _ => outcome.uncertain += 1,
            }
            continue;
        }
        match (slot, live) {
            (Some(_), None) if nested && directory.is_some() && stamp.is_none() => {
                outcome.staged += 1
            }
            (Some(s), None) if stamp.is_none() && s == expected => outcome.staged += 1,
            (None, Some(s)) if kind == Kind::Dir => {
                // Per-entry publication can stop before restoring a parent's
                // mode and mtime. A root rename always exposes sealed metadata.
                if s.kind == Kind::Dir
                    && (s.dev, s.ino) == (expected.dev, expected.ino)
                    && (Some((s.mode, s.mtime)) == directory
                        || (!nested && !require_installed && s.mode == expected.mode))
                {
                    outcome.published += 1;
                } else {
                    outcome.uncertain += 1;
                }
            }
            (None, Some(s))
                if s == Stamp {
                    ctime: stamp.unwrap_or(if nested { expected.ctime } else { s.ctime }),
                    ..expected
                } =>
            {
                outcome.published += 1;
                outcome.published_bytes += size;
            }
            _ => outcome.uncertain += 1,
        }
    }
    for (links, seen, live, recorded) in groups.into_values() {
        if links != seen {
            return Err(invalid());
        }
        if require_installed && live != recorded {
            outcome.uncertain += 1;
        }
    }
    if !withdrawals.is_empty()
        || accounted != private_entries
        || !intent.fill_buf()?.is_empty()
        || !installed.fill_buf()?.is_empty()
    {
        return Err(invalid());
    }
    let m = dir.metadata()?;
    if !require_installed {
        check_count(dir, private_slots)?;
    }
    outcome.evidence = (m.dev(), m.ino(), intent_sum, installed_sum ^ observed);
    Ok(outcome)
}

/// Inspect a committed or interrupted local Copy without modifying either tree.
/// A pending job never reports success, even when every slot is visible.
pub fn inspect_copy(destination: &Path, recovery: &Path, id: &str) -> io::Result<CopyOutcome> {
    let name = receipt(id)?;
    #[cfg(target_os = "macos")]
    let _policy = scan::inhibit_hydration()?;
    let dest = Root::open(destination)?;
    let root = lock(recovery, &dest)?;
    let committed = optional(&root.fd, OsStr::new(&name))?.is_some();
    let preparing = format!(".whisk-preparing-{id}");
    let interrupted = format!(".whisk-interrupted-{id}");
    let name = if committed {
        name.as_str()
    } else if optional(&root.fd, OsStr::new(&preparing))?.is_some() {
        preparing.as_str()
    } else if optional(&root.fd, OsStr::new(&interrupted))?.is_some() {
        interrupted.as_str()
    } else {
        PENDING
    };
    let dir = openat(&root.fd, name, DIRECTORY, Mode::empty())?.into();
    private(&dir, true)?;
    if committed {
        check_count(&dir, 0)?;
    }
    let mut outcome = reconcile(&dir, &dest, id, committed, |_, _, _, _| Ok(()))?;
    dest.check_identity()?;
    outcome.committed = committed;
    outcome.pending = name == PENDING;
    Ok(outcome)
}

/// After explicit review of a pending Copy, release the journal interlock.
/// Preserve all private slots and visible entries. This never marks a job
/// complete or resumes it. A new copy requires its own review and approval.
pub fn acknowledge_interrupted_copy(
    destination: &Path,
    recovery: &Path,
    id: &str,
    inspected: &CopyOutcome,
) -> io::Result<()> {
    if !inspected.pending || inspected.committed || inspected.uncertain != 0 {
        return Err(io::Error::other(
            "expected a fully accounted interrupted copy",
        ));
    }
    let receipt = receipt(id)?;
    #[cfg(target_os = "macos")]
    let _policy = scan::inhibit_hydration()?;
    let dest = Root::open(destination)?;
    let root = lock(recovery, &dest)?;
    absent(&root.fd, OsStr::new(&receipt))?;
    absent(&root.fd, OsStr::new(&format!(".whisk-preparing-{id}")))?;
    let pending = OsStr::new(PENDING);
    let stamp = scan::lookup(&root.fd, pending)?;
    let dir: File = openat(&root.fd, pending, DIRECTORY, Mode::empty())?.into();
    private(&dir, true)?;
    scan::check_dir(&dir, &stamp)?;
    let mut live = reconcile(&dir, &dest, id, false, |_, _, _, _| Ok(()))?;
    live.pending = true;
    if live != *inspected {
        return Err(io::Error::other(
            "interrupted copy changed since inspection",
        ));
    }
    dest.check_identity()?;
    root.revalidate()?;
    scan::check_dir(&dir, &stamp)?;
    if scan::lookup(&root.fd, pending)? != stamp {
        return Err(invalid());
    }
    let archived = format!(".whisk-interrupted-{id}");
    renameat_with(
        &root.fd,
        pending,
        &root.fd,
        archived.as_str(),
        RenameFlags::NOREPLACE,
    )?;
    root.fd.sync_all()?;
    let named = scan::lookup(&root.fd, OsStr::new(&archived))?;
    if (named.dev, named.ino) != (stamp.dev, stamp.ino) {
        return Err(invalid());
    }
    Ok(())
}
