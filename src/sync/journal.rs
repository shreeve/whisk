//! A job records private slot identities before the first rename. Reconciliation
//! only observes names. It never replays a write or removes an uncertain object.
mod evidence;
use super::scan::{self, Kind, Root, Stamp};
use super::tree::{self, Tree};
use super::{mutation, store::Store, Action, CopyTotals, Record, Scope};
use crate::job::Cancellation;
use crate::Skipped;
pub use evidence::RecoveryEntries;
use rustix::fs::{self, flock, openat, renameat_with, FlockOperation, Mode, OFlags, RenameFlags};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use xxhash_rust::xxh3::{xxh3_64, xxh3_64_with_seed};

const PENDING: &str = ".whisk-transaction";
#[cfg(test)]
thread_local! {
    pub(super) static FAIL_BARRIER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// The test hook affects only the executing thread. The normal path always
// propagates sync errors, including an error after the final receipt rename.
fn barrier(file: &File) -> io::Result<()> {
    #[cfg(test)]
    if FAIL_BARRIER.with(|n| n.replace(n.get().saturating_sub(1)) == 1) {
        return Err(io::Error::from_raw_os_error(libc::EIO));
    }
    file.sync_all()
}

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
    /// Special files, vanished or unstable sources, and approved conflict omissions.
    /// Display the count even when nothing was published, and log every path and type.
    pub skipped: Vec<Skipped>,
    /// Only the active transaction can be acknowledged after inspection.
    pub pending: bool,
    pub(super) committed: bool,
    // Bind acknowledgment to the inspected journal, including both record streams.
    pub(super) evidence: (u64, u64, u64, u64),
}

impl CopyOutcome {
    /// A finished single pass. It keeps no private files and no pending job.
    pub(super) fn direct(published: usize, bytes: u64, skipped: Vec<Skipped>) -> Self {
        Self {
            planned: published,
            bytes_to_copy: bytes,
            published,
            published_bytes: bytes,
            staged: 0,
            uncertain: 0,
            skipped,
            pending: false,
            committed: true,
            evidence: (0, 0, 0, 0),
        }
    }

    /// A lost acknowledgment can be resolved only for a committed, verified job.
    pub fn complete(&self) -> bool {
        self.committed
            && self.published == self.planned
            && self.uncertain == 0
            && self.published_bytes == self.bytes_to_copy
    }
}

/// Display evidence from a single locked inspection. Slot names are relative
/// to the job folder. Byte counts are logical sizes, not reclaimable blocks.
#[derive(Debug, Eq, PartialEq)]
pub struct RecoveryEntry {
    pub path: PathBuf,
    pub action: &'static str,
    pub state: &'static str,
    pub installed: bool,
    pub expected: String,
    pub observed: Option<String>,
    pub private: Option<String>,
    pub live: Option<u64>,
    pub slot: Option<PathBuf>,
    pub retained: Option<u64>,
}

fn description(s: &Stamp, metadata: Option<(u32, Time)>, changed: Option<Time>) -> String {
    let (mode, modified) = metadata.unwrap_or((s.mode, s.mtime));
    let mut text = format!(
        "{:?} · {} bytes · inode {} · {} links · mode {:04o} · modified {}.{:09}",
        s.kind, s.size, s.ino, s.links, mode, modified.0, modified.1
    );
    if let Some((sec, ns)) = changed {
        text.push_str(&format!(" · changed {sec}.{ns:09}"));
    }
    if let Some(target) = &s.target {
        text.push_str(&format!(" → {target:?}"));
    }
    text
}

fn observed_description(s: &Stamp) -> String {
    description(s, None, Some(s.ctime))
}

pub(super) const ACTIONS: [&str; 4] = ["Add", "Replace", "Metadata", "Delete"];
pub(super) const STATES: [&str; 3] = ["Uncertain", "Staged", "Published"];

#[derive(Debug)]
pub struct RecoveryReport {
    pub outcome: CopyOutcome,
    pub folder: String,
    pub archived: bool,
    pub disposable: bool,
    pub journal_bytes: u64,
    pub retained_bytes: u64,
    pub retained_count: usize,
    pub entries: RecoveryEntries,
    pub(super) proof: u64,
}

/// Each action requires its own explicit consent. None resumes a transfer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryAction {
    Acknowledge,
    ArchiveUncertain,
    DisposeComplete,
}

#[derive(Default)]
struct Observations<'a> {
    proof: u64,
    collect_rows: Option<&'a Root>,
    current: Option<RecoveryEntry>,
    entries: RecoveryEntries,
    retained_bytes: u64,
    retained_count: usize,
    linked: std::collections::HashSet<(u64, u64)>,
}

impl Observations<'_> {
    fn finish_row(&mut self, dest: &Root) -> io::Result<()> {
        if let Some(row) = self.current.take() {
            self.entries
                .push(row, &[dest, self.collect_rows.ok_or_else(invalid)?])?;
        }
        Ok(())
    }

    // Include absence, order, and the exact observed version of each name.
    // In particular, equal displayed totals don't authorize a changed slot.
    fn bind(&mut self, stamp: Option<&Stamp>) -> io::Result<()> {
        let bytes = serde_json::to_vec(&stamp.map(|s| (displaced(s), s.ctime, s.kind as u8)))?;
        self.proof = xxh3_64_with_seed(&bytes, self.proof);
        Ok(())
    }

    fn retain(&mut self, stamp: &Stamp) -> io::Result<()> {
        self.retained_count += 1;
        if stamp.kind != Kind::Dir
            && (stamp.links == 1 || self.linked.insert((stamp.dev, stamp.ino)))
        {
            self.retained_bytes = self
                .retained_bytes
                .checked_add(stamp.size)
                .ok_or_else(invalid)?;
        }
        Ok(())
    }
}

fn invalid() -> io::Error {
    io::Error::other("unrecognized or incomplete copy journal; preserve the private folder")
}

fn private(file: &File, directory: bool) -> io::Result<()> {
    private_metadata(&file.metadata()?, directory)
}

fn private_metadata(m: &std::fs::Metadata, directory: bool) -> io::Result<()> {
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

fn check_container(root: &Root, dir: &File, name: &str) -> io::Result<()> {
    root.check_identity()?;
    private(&root.fd, true)?;
    let m = dir.metadata()?;
    private_metadata(&m, true)?;
    let named = scan::lookup(&root.fd, OsStr::new(name))?;
    if (named.dev, named.ino) != (m.dev(), m.ino()) {
        return Err(invalid());
    }
    Ok(())
}

// Only approved jobs pass a source and may create the private directory.
// Inspection resolves the same path without changing the filesystem.
pub(super) fn peer_storage(
    path: &Path,
    destination: &Root,
    create: Option<(&super::remote::Source, &Scope)>,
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
        if mount == Path::new("/") {
            return Err(io::Error::other(
                "choose a folder inside the destination volume",
            ));
        }
        // SAFETY: geteuid takes no arguments and has no side effects.
        let uid = unsafe { libc::geteuid() };
        (mount, current, format!(".pairsync-recovery-{uid}"))
    };
    if create.is_some() {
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
    match create {
        Some((source, scope)) => {
            destination.check_storage(&root, scope)?;
            source.check_storage(&root, scope)?;
        }
        None => destination.require_outside(&root)?,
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

/// Writers also use `check_storage` with their scope.
pub(super) fn lock(path: &Path, destination: &Root) -> io::Result<RecoveryLock> {
    let root = Root::open(path)?;
    private(&root.fd, true)?;
    destination.require_outside(&root)?;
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
        // Let BufWriter flush only between records. A process exit must not
        // strand JSON on disk while its checksum is still in user space.
        let checksum = xxh3_64_with_seed(&self.buf, self.checksum);
        writeln!(self.buf, " {checksum:016x}")?;
        self.file.write_all(&self.buf)?;
        self.checksum = checksum;
        Ok(())
    }
}

#[test]
fn buffered_journal_prefix_ends_at_a_checked_record() -> io::Result<()> {
    let seed = xxh3_64(b"job");
    for capacity in [1, 24, 54, 55, 56, 82, 128, 8192] {
        let mut log = Log {
            file: BufWriter::with_capacity(capacity, tempfile::tempfile()?),
            buf: Vec::new(),
            checksum: seed,
        };
        let record = |i: usize| {
            (
                i,
                Some((1_700_000_000_i64, 123_456_789_i64)),
                false,
                None::<Time>,
            )
        };
        for i in 0..300 {
            log.append(|buf| serde_json::to_writer(buf, &record(i)))?;
        }
        // Simulate process exit without flushing the user-space tail.
        let (mut file, pending) = log.file.into_parts();
        assert!(pending.unwrap().len() <= capacity);
        file.rewind()?;
        let mut input = BufReader::new(file);
        let mut buf = Vec::new();
        let mut sum = seed;
        let mut i = 0;
        while !input.fill_buf()?.is_empty() {
            line(&mut input, &mut buf, &mut sum)?;
            assert_eq!(buf, serde_json::to_vec(&record(i))?);
            i += 1;
        }
        assert!((1..=300).contains(&i));
    }
    Ok(())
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

// Open descriptors survive a move. Check each live attachment again for
// every destructive cleanup step, including each worker's next private file.
pub(super) struct Cleanup<'a> {
    pub(super) root: &'a Root,
    pub(super) tx: &'a Transaction,
    pub(super) branch: Option<&'a tree::Branch>,
}

impl Cleanup<'_> {
    pub(super) fn check(&self) -> io::Result<()> {
        check_container(self.root, &self.tx.dir, &self.tx.name)?;
        if let Some(tree) = self.branch {
            tree.check_location(&self.tx.dir)?;
        }
        Ok(())
    }

    pub(super) fn remove_tree(&self, path: &Path, stamp: &Stamp) -> io::Result<()> {
        self.check()?;
        self.branch.ok_or_else(invalid)?.remove(path, stamp)
    }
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
        // Never dismiss evidence for the same ID, even if another job
        // interlocks this store before we can create a preparation.
        let name = format!(".whisk-preparing-{id}");
        absent(&root.fd, OsStr::new(&receipt(id)?))?;
        absent(&root.fd, OsStr::new(&name))?;
        absent(&root.fd, OsStr::new(&format!(".whisk-interrupted-{id}")))?;
        let mut outstanding = false;
        for entry in fs::Dir::read_from(&root.fd)? {
            let entry = entry?;
            let bytes = entry.file_name().to_bytes();
            if bytes == PENDING.as_bytes() {
                let (job, same_destination) = pending_id(root, dest)?;
                let location = if same_destination {
                    ""
                } else {
                    " in its original destination"
                };
                let error = io::Error::other(format!(
                    "Inspect interrupted job {job}{location} before copying."
                ));
                return Err(if job != id && root.revalidate().is_ok() {
                    super::unpublished(error)
                } else {
                    error
                });
            }
            outstanding |= bytes.starts_with(b".stage-");
        }
        root.revalidate()?;
        if outstanding {
            return Err(super::unpublished(io::Error::other(
                "The recovery folder contains .stage- entries. Preserve them and check their origin before copying. Whisk cannot inspect them by job ID.",
            )));
        }
        // A preparatory stage cannot have published anything. Only the
        // transition to PENDING interlocks subsequent writers after a crash.
        if let Err(error) = fs::mkdirat(&root.fd, name.as_str(), Mode::from_raw_mode(0o700)) {
            if root.revalidate().is_ok() && absent(&root.fd, OsStr::new(&name)).is_ok() {
                return Err(super::unpublished(error.into()));
            }
            return Err(error.into());
        }
        let dir = openat(&root.fd, name.as_str(), DIRECTORY, Mode::empty())?.into();
        private(&dir, true)?;
        let intent = create(&dir, "intent", id)?;
        let installed = create(&dir, "installed", id)?;
        let mut tx = Self {
            name,
            dir,
            intent,
            installed,
            intent_stamp: None,
            tree_seal: None,
            slots: 0,
            retired: Store::new(),
            displaced_groups: HashMap::new(),
        };
        // A streaming preparation has an identity but no final counts yet.
        // It cannot activate until the ordinary complete intent is sealed.
        if review.summary.streaming {
            let name = review.request.stream_name()?.ok_or_else(invalid)?;
            tx.intent.append(|buf| {
                serde_json::to_writer(
                    buf,
                    &(id, dest.initial.dev, dest.initial.ino, name.as_bytes()),
                )
            })?;
            tx.intent.file.flush()?;
            tx.intent_stamp = Some(scan::metadata(fs::fstat(tx.intent.file.get_ref())?)?);
            tx.check_location(root)?;
        } else {
            tx.header(dest, id, count, review.summary.skipped, anchors)?;
            if review.summary.skipped > 0 {
                for item in review.skipped() {
                    review.cancel.check()?;
                    let item = item?;
                    tx.skipped(&item.path, item.kind)?;
                }
            }
        }
        if anchors > 0 {
            for item in super::records(&review.records) {
                review.cancel.check()?;
                let item = item?;
                if let Some(d) = item.destination.filter(|d| d.kind == Kind::Dir) {
                    tx.intent.append(|buf| {
                        serde_json::to_writer(buf, &(item.row.path.as_os_str().as_bytes(), d.ino))
                    })?;
                }
            }
        }
        tx.intent.file.flush()?;
        Ok(tx)
    }

    // The final intent uses the same format as any reviewed tree. A torn
    // rewrite remains an incomplete preparation with no cleanup authority.
    // prepare() syncs the complete intent and both directories before any
    // activation. The provisional record only supports process interruption.
    pub(super) fn finish_discovery(
        &mut self,
        dest: &Root,
        id: &str,
        count: usize,
        skipped: usize,
    ) -> io::Result<()> {
        let stamp = self.intent_stamp.as_ref().ok_or_else(invalid)?;
        scan::check_regular(
            &self.dir,
            OsStr::new("intent"),
            self.intent.file.get_ref(),
            stamp,
        )?;
        self.intent.file.rewind()?;
        self.intent_stamp = None;
        self.intent.checksum = xxh3_64(id.as_bytes());
        // The first tree row includes the same root name. Together with
        // the header it always overwrites the entire provisional record.
        self.header(dest, id, count, skipped, 0)
    }

    fn header(
        &mut self,
        dest: &Root,
        id: &str,
        count: usize,
        skipped: usize,
        anchors: usize,
    ) -> io::Result<()> {
        self.intent.append(|buf| {
            serde_json::to_writer(
                buf,
                &(
                    id,
                    dest.initial.dev,
                    dest.initial.ino,
                    count,
                    skipped,
                    anchors,
                ),
            )
        })
    }

    pub(super) fn skipped(&mut self, path: &Path, kind: &str) -> io::Result<()> {
        self.intent
            .append(|buf| serde_json::to_writer(buf, &(path.as_os_str().as_bytes(), kind)))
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
                digest: None,
                source: None,
                destination: Some(stamp),
            },
            scratch,
        )
    }

    pub(super) fn check_location(&self, root: &Root) -> io::Result<()> {
        check_container(root, &self.dir, &self.name)?;
        if let Some(stamp) = &self.intent_stamp {
            scan::check_regular(
                &self.dir,
                OsStr::new("intent"),
                self.intent.file.get_ref(),
                stamp,
            )?;
        } else {
            // A cancelled batch can precede the seal. The name must still
            // refer to our open journal before discard may unlink it.
            let intent = self.intent.file.get_ref();
            private(intent, false)?;
            let stamp = scan::metadata(fs::fstat(intent)?)?;
            scan::check_regular(&self.dir, OsStr::new("intent"), intent, &stamp)?;
        }
        let name = OsStr::new("installed");
        let stamp = scan::lookup(&self.dir, name)?;
        if stamp.links != 1
            || self
                .tree_seal
                .as_ref()
                .map_or(self.name != PENDING && stamp.size != 0, |s| s != &stamp)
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
        barrier(self.intent.file.get_ref())?;
        let stamp = scan::lookup(&self.dir, OsStr::new("intent"))?;
        if stamp.links != 1 {
            return Err(invalid());
        }
        self.intent_stamp = Some(stamp);
        self.check_location(root)?;
        check_count(&self.dir, self.slots)?;
        barrier(&self.dir)?;
        barrier(&root.fd)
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
        barrier(&root.fd)?;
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
        barrier(&root.fd)?;
        self.check_location(root)
    }

    // A root rename can make all its children visible before the first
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
        barrier(self.installed.file.get_ref())?;
        self.tree_seal = Some(scan::lookup(&self.dir, OsStr::new("installed"))?);
        Ok(())
    }

    /// Only before activation. Any unaccounted slot keeps the preparation
    /// directory for inspection; never remove a directory recursively.
    pub(super) fn discard(&self, root: &Root) -> io::Result<()> {
        if self.name == PENDING {
            return Err(invalid());
        }
        let logs = [
            scan::metadata(fs::fstat(self.installed.file.get_ref())?)?,
            scan::metadata(fs::fstat(self.intent.file.get_ref())?)?,
        ];
        self.check_location(root)?;
        remove_logs(root, &self.dir, &self.name, &logs, |_| Ok(()))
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
        // Publication checks the seal through the last root rename. The
        // first installation record starts a new version of this log.
        self.tree_seal = None;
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
        cancel: &Cancellation,
        verify: impl FnMut(&OsStr, Option<&Stamp>, bool, Option<(u128, Time)>) -> io::Result<()>,
    ) -> io::Result<CopyOutcome> {
        self.installed.file.flush()?;
        barrier(self.installed.file.get_ref())?;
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
        let mut outcome = reconcile(&self.dir, dest, id, true, None, cancel, verify)?;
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
        barrier(&root.fd)?;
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
            name if name.starts_with(b"restore-delete-acl-") => {
                return Err(io::Error::other(format!(
                    "Restore and verify directory delete protection before releasing this job. Preserve {} and all recovery files.",
                    String::from_utf8_lossy(name)
                )));
            }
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
fn pending_id(root: &Root, dest: &Root) -> io::Result<(String, bool)> {
    let dir = openat(&root.fd, PENDING, DIRECTORY, Mode::empty())?.into();
    let (job, dev, ino, ..) = pending_header(&dir)?;
    Ok((job, (dev, ino) == (dest.initial.dev, dest.initial.ino)))
}

fn pending_header(dir: &File) -> io::Result<Header> {
    private(dir, true)?;
    let mut intent = reader(dir, "intent")?;
    let mut buf = Vec::new();
    let stored = read_record(&mut intent, &mut buf)?;
    let header: Header = serde_json::from_slice(&buf)?;
    let job = &header.0;
    receipt(job)?;
    if xxh3_64_with_seed(&buf, xxh3_64(job.as_bytes())) != stored {
        return Err(invalid());
    }
    Ok(header)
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

// A rename changes the version of every name for the same inode. Defer
// counting published aliases until we know the last installed version.
#[derive(Default)]
struct LinkGroup {
    links: u64,
    seen: u64,
    observed: Option<Time>,
    recorded: Option<Time>,
    drift: bool,
    published: usize,
    bytes: u64,
    rows: Vec<usize>,
}

fn reconcile(
    dir: &File,
    dest: &Root,
    id: &str,
    require_installed: bool,
    mut observations: Option<&mut Observations>,
    cancel: &Cancellation,
    mut verify: impl FnMut(&OsStr, Option<&Stamp>, bool, Option<(u128, Time)>) -> io::Result<()>,
) -> io::Result<CopyOutcome> {
    let mut intent = reader(dir, "intent")?;
    let mut installed = reader(dir, "installed")?;
    let mut buf = Vec::new();
    let mut intent_sum = xxh3_64(id.as_bytes());
    let mut installed_sum = intent_sum;
    let mut private_slots = 0;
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
        cancel.check()?;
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
            Skipped::CONFLICT,
            Skipped::CONFLICT_ALIAS,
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
        cancel.check()?;
        line(&mut intent, &mut buf, &mut intent_sum)?;
        let (bytes, ino): (Vec<u8>, u64) = serde_json::from_slice(&buf)?;
        let path = Path::new(OsStr::from_bytes(&bytes));
        tree::validate(path)?;
        let mut stamp = dest.initial.clone();
        stamp.ino = ino;
        directories.remember(path, &stamp)?;
    }
    let mut unavailable = std::collections::HashSet::new();
    let mut nested_job = false;
    let mut roots = std::collections::HashSet::new();
    let mut private_roots = std::collections::HashSet::new();
    let mut retiring = std::collections::HashSet::new();
    let mut retired_dirs = std::collections::HashSet::new();
    let mut container = None;
    let mut private_dirs = Tree::default();
    let mut private_entries = 0usize;
    let mut accounted = 0usize;
    let mut withdrawals = HashMap::new();
    let mut groups = std::collections::HashMap::new();
    let mut touched = HashMap::new();
    for i in 0..count {
        cancel.check()?;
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
            nested_job = true;
            line(&mut installed, &mut buf, &mut installed_sum)?;
            let removed: usize = serde_json::from_slice(&buf)?;
            if removed > count {
                return Err(invalid());
            }
            for _ in 0..removed {
                cancel.check()?;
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
                    if let Some(o) = observations.as_deref_mut() {
                        o.bind(Some(&s))?;
                    }
                    let base = scan::open_directory(dir, OsStr::new("tree"), (s.dev, s.ino))?;
                    private(&base, true)?;
                    private_slots = 1;
                    private_entries = tree::count_children(&base)?;
                    if private_entries > 128 {
                        return Err(invalid());
                    }
                    container = Some(base);
                }
            }
        }
        if nested != nested_job {
            return Err(invalid());
        }
        if nested {
            let root = path.iter().next().ok_or_else(invalid)?;
            if path == Path::new(root) {
                if directory.is_none() || roots.len() >= 128 || !roots.insert(root.to_owned()) {
                    return Err(invalid());
                }
                if let Some(base) = &container {
                    if optional(base, root)?.is_some() {
                        private_roots.insert(root.to_owned());
                    }
                }
            } else if !roots.contains(root) {
                return Err(invalid());
            }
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
        let mut stamp = if let Some(changed) = withdrawals.remove(name) {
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
            // Each exclusive rename moves one whole tree. Never infer that
            // sibling roots moved together, or follow an unrelated live tree.
            if let Some(base) = container
                .as_ref()
                .filter(|_| private_roots.contains(path.iter().next().unwrap()))
            {
                let root = path.iter().next().unwrap();
                if path == Path::new(root) && stamp == Some(None) && expected.is_some() {
                    retiring.insert(root.to_owned());
                }
                if stamp == Some(None) && retiring.contains(root) {
                    // A late withdrawal can race a crash during reverse-order
                    // cleanup. Account for every surviving private name. Never
                    // let a partial removal certify successful publication.
                    let retained = if retired_dirs.contains(path.parent().ok_or_else(invalid)?) {
                        None
                    } else {
                        let parent = private_dirs.relative(base, path)?;
                        optional(&parent, leaf)?
                    };
                    if let Some(s) = &retained {
                        let e = expected.as_ref().ok_or_else(invalid)?;
                        if (s.kind, s.dev, s.ino) != (kind, e.dev, e.ino) || edited {
                            return Err(invalid());
                        }
                        if kind == Kind::Dir {
                            let (mode, _) = directory.ok_or_else(invalid)?;
                            if s.mode != mode && !(mode & 0o200 == 0 && s.mode == 0o700) {
                                return Err(invalid());
                            }
                            let parent = private_dirs.relative(base, path)?;
                            let child = scan::open_directory(&parent, leaf, (s.dev, s.ino))?;
                            private_entries += tree::count_children(&child)?;
                            private_dirs.remember(path, s)?;
                        } else if s != e {
                            return Err(invalid());
                        }
                        accounted += 1;
                        stamp = None;
                    } else if kind == Kind::Dir {
                        retired_dirs.insert(path.to_owned());
                    }
                    retained
                } else if let Some(e) = expected.as_ref().filter(|_| stamp != Some(None)) {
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
        if slot.is_some() {
            private_slots += usize::from(!nested);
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
        if let Some(o) = observations.as_deref_mut() {
            o.bind(slot.as_ref())?;
            if let Some(s) = &slot {
                if !nested && s.kind == Kind::Dir {
                    let name = i.to_string();
                    let child = scan::open_directory(dir, OsStr::new(&name), (s.dev, s.ino))?;
                    if tree::count_children(&child)? != 0 {
                        return Err(invalid());
                    }
                }
                o.retain(s)?;
            }
        }
        let detail = observations
            .as_deref_mut()
            .filter(|o| o.collect_rows.is_some());
        if let Some(o) = detail {
            o.finish_row(dest)?;
            o.current = Some(RecoveryEntry {
                path: path.to_owned(),
                action: ACTIONS[operation as usize],
                state: "Uncertain",
                installed: stamp.is_some(),
                expected: if operation == 3 {
                    format!("Absent after removing inode {}", expected.ino)
                } else {
                    description(&expected, desired.or(directory), stamp)
                },
                observed: None,
                private: slot.as_ref().map(observed_description),
                live: None,
                slot: slot.as_ref().map(|_| {
                    if nested {
                        Path::new("tree").join(path)
                    } else {
                        i.to_string().into()
                    }
                }),
                retained: slot.as_ref().map(|s| s.size),
            });
        }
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
                    if observations.is_some() {
                        return Err(io::Error::other(format!(
                            "Cannot verify parent of {path:?}; preserve recovery files."
                        )));
                    }
                    continue;
                }
                Err(e) => return Err(e),
            }
        };
        if let Some(o) = observations.as_deref_mut() {
            o.bind(live.as_ref())?;
        }
        let mut detail = observations.as_deref_mut().and_then(|o| o.current.as_mut());
        if let Some(row) = detail.as_deref_mut() {
            row.live = live.as_ref().map(|s| s.size);
            row.observed = live.as_ref().map(observed_description);
        }
        let mut mark = |state| {
            if let Some(row) = detail.as_deref_mut() {
                row.state = state;
            }
        };
        // Count every planned alias, including a replacement with ambiguous
        // evidence. The exchange can change ctime on still-private aliases.
        let group = (operation < 2 && kind == Kind::File && expected.links > 1).then(|| {
            let group = groups
                .entry((expected.dev, expected.ino))
                .or_insert_with(|| LinkGroup {
                    links: expected.links,
                    recorded: Some(expected.ctime),
                    ..LinkGroup::default()
                });
            group.seen += 1;
            group
        });
        // Only the replacement belongs to the staged group. Account for
        // the old inode on either side of the exchange before classifying
        // the new inode with the same version checks as an addition.
        let mut slot = slot;
        let mut live = live;
        if let (Some(old), Some(private)) = (&original, &slot) {
            if was_displaced(private, old) {
                slot = None;
            } else if stamp.is_none() && live.as_ref().is_some_and(|s| was_displaced(s, old)) {
                live = None;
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
                mark("Published");
                outcome.published += 1;
            } else if stamp.is_none()
                && slot.is_none()
                && live.as_ref().is_some_and(|s| {
                    *s == expected
                        || (kind == Kind::Dir && matches(s) && touched.get(path) == Some(&s.ctime))
                })
            {
                mark("Staged");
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
                mark("Staged");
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
                mark("Published");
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
        if let Some(group) = group {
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
                    group.drift |= group.observed.is_some_and(|time| time != s.ctime);
                    group.observed = Some(s.ctime);
                    // A per-entry rename without a flushed record leaves
                    // the new common ctime unverified, even for earlier names.
                    if !nested {
                        group.recorded = stamp;
                    }
                    group.published += 1;
                    group.bytes += size;
                    mark("Published");
                    if detail.is_some() {
                        group.rows.push(outcome.planned - (count - i));
                    }
                }
                (Some(s), None)
                    if stamp.is_none()
                        && !group.drift
                        && group.recorded == Some(s.ctime)
                        && s == (Stamp {
                            ctime: s.ctime,
                            ..expected
                        }) =>
                {
                    mark("Staged");
                    outcome.staged += 1
                }
                _ => outcome.uncertain += 1,
            }
            continue;
        }
        match (slot, live) {
            (Some(_), None) if nested && directory.is_some() && stamp.is_none() => {
                mark("Staged");
                outcome.staged += 1
            }
            (Some(s), None) if stamp.is_none() && s == expected => {
                mark("Staged");
                outcome.staged += 1
            }
            (None, Some(s)) if kind == Kind::Dir => {
                // Per-entry publication can stop before restoring a parent's
                // mode and mtime. A root rename always exposes sealed metadata.
                if s.kind == Kind::Dir
                    && (s.dev, s.ino) == (expected.dev, expected.ino)
                    && (Some((s.mode, s.mtime)) == directory
                        || (!nested && !require_installed && s.mode == expected.mode))
                {
                    mark("Published");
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
                mark("Published");
                outcome.published += 1;
                outcome.published_bytes += size;
            }
            _ => outcome.uncertain += 1,
        }
    }
    if let Some(o) = observations.as_deref_mut() {
        o.finish_row(dest)?;
        o.entries.flush()?;
    }
    for group in groups.into_values() {
        cancel.check()?;
        if group.links != group.seen {
            return Err(invalid());
        }
        if group.drift || (group.published > 0 && group.observed != group.recorded) {
            outcome.uncertain += group.published;
            if let Some(o) = observations.as_deref_mut() {
                for index in group.rows {
                    o.entries.uncertain(index)?;
                }
            }
        } else {
            outcome.published += group.published;
            outcome.published_bytes += group.bytes;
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
    outcome.evidence = (m.dev(), m.ino(), intent_sum, installed_sum);
    Ok(outcome)
}

fn job_folder(root: &Root, id: &str) -> io::Result<String> {
    let name = receipt(id)?;
    let preparing = format!(".whisk-preparing-{id}");
    let interrupted = format!(".whisk-interrupted-{id}");
    let mut found = None;
    for candidate in [name, preparing, interrupted] {
        if optional(&root.fd, OsStr::new(&candidate))?.is_some()
            && found.replace(candidate).is_some()
        {
            return Err(invalid());
        }
    }
    let Some(folder) = found else {
        return Ok(PENDING.to_owned());
    };
    if optional(&root.fd, OsStr::new(PENDING))?.is_some() {
        let dir = openat(&root.fd, PENDING, DIRECTORY, Mode::empty())?.into();
        // An empty interlock still prevents disposal, but has no job ID.
        // Any populated transaction must identify a different job.
        if folder == receipt(id)?
            && optional(&dir, OsStr::new("intent"))?.is_none()
            && tree::count_children(&dir)? == 0
        {
            return Ok(folder);
        }
        if pending_header(&dir)?.0 == id {
            return Err(invalid());
        }
    }
    Ok(folder)
}

/// Inspect a committed or interrupted local Copy without modifying either tree.
/// A pending job never reports success, even when every slot is visible.
pub fn inspect_copy(destination: &Path, recovery: &Path, id: &str) -> io::Result<CopyOutcome> {
    inspect_copy_with_cancel(destination, recovery, id, &Cancellation::default())
}

pub(crate) fn inspect_copy_with_cancel(
    destination: &Path,
    recovery: &Path,
    id: &str,
    cancel: &Cancellation,
) -> io::Result<CopyOutcome> {
    cancel.check()?;
    #[cfg(target_os = "macos")]
    let _policy = scan::inhibit_hydration()?;
    let dest = Root::open(destination)?;
    let root = lock(recovery, &dest)?;
    let name = job_folder(&root, id)?;
    let journal = Journal::open(&root, &name)?;
    if name != receipt(id)? {
        return Ok(journal
            .inspect(&root, &dest, id, name, false, cancel)?
            .outcome);
    }
    check_count(&journal.dir, 0)?;
    let mut outcome = reconcile(&journal.dir, &dest, id, true, None, cancel, |_, _, _, _| {
        Ok(())
    })?;
    journal.revalidate(&root, &dest, &name)?;
    cancel.check()?;
    outcome.committed = true;
    Ok(outcome)
}

struct Journal {
    dir: File,
    stamp: Stamp,
    logs: [Stamp; 2],
}

const LOGS: [&str; 2] = ["installed", "intent"];

// Only for a checked preparation or an explicitly retired receipt. Removing
// a log changes directory timestamps, so check the live attachment by identity.
fn remove_logs(
    root: &Root,
    dir: &File,
    name: &str,
    logs: &[Stamp; 2],
    mut after: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    for (log, expected) in LOGS.into_iter().zip(logs) {
        // A late arrival must not cost the preparation its last log.
        check_count(dir, 0)?;
        if log == "intent" {
            absent(dir, OsStr::new("installed"))?;
        }
        let file = reader(dir, log)?;
        check_container(root, dir, name)?;
        scan::check_regular(dir, OsStr::new(log), file.get_ref(), expected)?;
        fs::unlinkat(dir, log, fs::AtFlags::empty())?;
        after(log)?;
    }
    check_container(root, dir, name)?;
    fs::unlinkat(&root.fd, name, fs::AtFlags::REMOVEDIR)?;
    Ok(())
}

#[test]
fn journal_removal_stops_on_relocation_or_replaced_intent() -> io::Result<()> {
    use std::fs as disk;
    for change in ["installed", "intent", "replace", "recreate", "stray"] {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().canonicalize()?;
        let name = "preparation";
        let prep = path.join(name);
        let moved = path.join("aside");
        disk::create_dir(&prep)?;
        let root = Root::open(&path)?;
        let dir = File::open(&prep)?;
        fs::fchmod(&root.fd, Mode::from_raw_mode(0o700))?;
        fs::fchmod(&dir, Mode::from_raw_mode(0o700))?;
        let stamp = |log: &str| {
            let file = create(&dir, log, &"a".repeat(32))?;
            scan::metadata(fs::fstat(file.file.get_ref())?)
        };
        let logs = [stamp("installed")?, stamp("intent")?];
        let result = remove_logs(&root, &dir, name, &logs, |log| {
            if change == log {
                disk::rename(&prep, &moved)?;
                disk::create_dir(&prep)?;
            } else if change == "replace" && log == "installed" {
                disk::rename(prep.join("intent"), &moved)?;
                disk::write(prep.join("intent"), b"preserve")?;
                fs::fchmod(File::open(prep.join("intent"))?, Mode::from_raw_mode(0o600))?;
            } else if log == "installed" {
                match change {
                    "recreate" => disk::write(prep.join("installed"), b"late")?,
                    "stray" => disk::write(prep.join("stray"), b"late")?,
                    _ => (),
                }
            }
            Ok(())
        });
        assert!(result.is_err());
        assert!(prep.is_dir());
        match change {
            "installed" => assert!(moved.join("intent").is_file()),
            "intent" => assert!(moved.is_dir()),
            "replace" => assert_eq!(disk::read(prep.join("intent"))?, b"preserve"),
            _ => {
                let late = if change == "stray" {
                    "stray"
                } else {
                    "installed"
                };
                assert_eq!(disk::read(prep.join(late))?, b"late");
                assert!(prep.join("intent").is_file());
            }
        }
    }
    Ok(())
}

impl Journal {
    // Describe what is physically present at inspection. These observations
    // cannot supply the missing intent or authorize any recovery operation.
    fn count_reservation(
        &self,
        dest: &Root,
        path: PathBuf,
        slot: &Stamp,
        o: &mut Observations<'_>,
        cancel: &Cancellation,
    ) -> io::Result<()> {
        let Some(root) = o.collect_rows else {
            return Ok(());
        };
        let mut pending = vec![(path, slot.clone())];
        let scratch = || evidence::scratch(&[dest, root]);
        while let Some((path, expected)) = pending.pop() {
            cancel.check()?;
            let listing = root.list_sorted(&path, &expected, cancel, &scratch)?;
            listing.entries.chunks(128, |rows| {
                cancel.check()?;
                for (name, item) in rows {
                    o.retain(item)?;
                    if item.kind == Kind::Dir {
                        pending.push((path.join(name), item.clone()));
                    }
                }
                Ok(())
            })?;
            scan::check_dir(&listing.dir, &expected)?;
        }
        Ok(())
    }

    // A reservation is valid only in the never-activated namespace. Show
    // the one approved root as uncertain; never infer totals or authorize
    // disposal, archival, or acknowledgment from an unfinished walk.
    fn reservation(
        &self,
        dest: &Root,
        id: &str,
        o: &mut Observations<'_>,
        cancel: &Cancellation,
    ) -> io::Result<Option<CopyOutcome>> {
        if self.logs[0].size != 0 || self.logs[1].size > MAX_LINE as u64 {
            return Ok(None);
        }
        let mut input = reader(&self.dir, "intent")?;
        let mut buf = Vec::new();
        let mut sum = xxh3_64(id.as_bytes());
        line(&mut input, &mut buf, &mut sum)?;
        if !input.fill_buf()?.is_empty() {
            return Ok(None);
        }
        let Ok((job, dev, ino, raw)) = serde_json::from_slice::<(String, u64, u64, Vec<u8>)>(&buf)
        else {
            return Ok(None);
        };
        if job != id || (dev, ino) != (dest.initial.dev, dest.initial.ino) {
            return Err(invalid());
        }
        // Both logs must still be private, single-link regular files.
        reader(&self.dir, "installed")?;
        let name = OsStr::from_bytes(&raw);
        scan::check_name(name)?;
        let live = optional(&dest.fd, name)?;
        let tree = optional(&self.dir, OsStr::new("tree"))?;
        check_count(&self.dir, usize::from(tree.is_some()))?;
        let slot = if let Some(s) = &tree {
            let base = scan::open_directory(&self.dir, OsStr::new("tree"), (s.dev, s.ino))?;
            private(&base, true)?;
            let slot = optional(&base, name)?;
            if tree::count_children(&base)? != usize::from(slot.is_some()) {
                return Err(invalid());
            }
            if let Some(child) = &slot {
                if child.kind != Kind::Dir || child.dev != dev || s.dev != dev {
                    return Err(invalid());
                }
                o.retain(child)?;
                let path = Path::new(&format!(".whisk-preparing-{id}/tree")).join(name);
                self.count_reservation(dest, path, child, o, cancel)?;
                if scan::lookup(&base, name)? != *child {
                    return Err(invalid());
                }
            }
            scan::check_dir(&base, s)?;
            slot
        } else {
            None
        };
        o.bind(live.as_ref())?;
        o.bind(tree.as_ref())?;
        o.bind(slot.as_ref())?;
        if o.collect_rows.is_some() {
            o.current = Some(RecoveryEntry {
                path: name.into(),
                action: "Add",
                state: "Uncertain",
                installed: false,
                expected:
                    "Folder scan interrupted. Preserve the private folder. The source total is unknown."
                        .into(),
                observed: live.as_ref().map(|s| description(s, None, None)),
                private: slot.as_ref().map(|s| description(s, None, None)),
                live: live.map(|s| s.size),
                slot: slot.as_ref().map(|_| Path::new("tree").join(name)),
                retained: slot.map(|_| o.retained_bytes),
            });
            o.finish_row(dest)?;
        }
        Ok(Some(CopyOutcome {
            planned: 1,
            bytes_to_copy: 0,
            published: 0,
            published_bytes: 0,
            staged: 0,
            uncertain: 1,
            skipped: Vec::new(),
            pending: false,
            committed: false,
            evidence: (self.stamp.dev, self.stamp.ino, sum, xxh3_64(id.as_bytes())),
        }))
    }

    fn open(root: &Root, name: &str) -> io::Result<Self> {
        let stamp = scan::lookup(&root.fd, OsStr::new(name))?;
        let dir = openat(&root.fd, name, DIRECTORY, Mode::empty())?.into();
        private(&dir, true)?;
        scan::check_dir(&dir, &stamp)?;
        if stamp.dev != root.initial.dev {
            return Err(invalid());
        }
        let logs = [
            scan::lookup(&dir, OsStr::new(LOGS[0]))?,
            scan::lookup(&dir, OsStr::new(LOGS[1]))?,
        ];
        Ok(Self { dir, stamp, logs })
    }

    fn revalidate(&self, root: &Root, dest: &Root, folder: &str) -> io::Result<()> {
        for (name, stamp) in LOGS.into_iter().zip(&self.logs) {
            if stamp.dev != self.stamp.dev || scan::lookup(&self.dir, OsStr::new(name))? != *stamp {
                return Err(invalid());
            }
        }
        dest.check_identity()?;
        root.revalidate()?;
        scan::check_dir(&self.dir, &self.stamp)?;
        if scan::lookup(&root.fd, OsStr::new(folder))? != self.stamp {
            return Err(invalid());
        }
        Ok(())
    }

    fn inspect(
        &self,
        root: &Root,
        dest: &Root,
        id: &str,
        folder: String,
        collect_rows: bool,
        cancel: &Cancellation,
    ) -> io::Result<RecoveryReport> {
        let committed = folder == receipt(id)?;
        if committed {
            check_count(&self.dir, 0)?;
        }
        let mut o = Observations {
            collect_rows: collect_rows.then_some(root),
            ..Observations::default()
        };
        for s in &self.logs {
            o.bind(Some(s))?;
        }
        let reservation = if folder == format!(".whisk-preparing-{id}") {
            self.reservation(dest, id, &mut o, cancel)?
        } else {
            None
        };
        let mut outcome = if let Some(reservation) = reservation {
            reservation
        } else {
            reconcile(
                &self.dir,
                dest,
                id,
                committed,
                Some(&mut o),
                cancel,
                |_, _, _, _| Ok(()),
            )?
        };
        outcome.committed = committed;
        outcome.pending = folder == PENDING;
        if !committed {
            // INFO/ACK carry only CopyOutcome. Bind the log versions and every
            // live and private observation, including absent names. Archival
            // changes directory timestamps but preserves identity and mode.
            let dirs = (
                root.initial.dev,
                root.initial.ino,
                root.initial.mode,
                self.stamp.mode,
            );
            let evidence = serde_json::to_vec(&(dirs, o.proof))?;
            outcome.evidence.3 = xxh3_64_with_seed(&evidence, outcome.evidence.3);
        }
        o.bind(Some(&root.initial))?;
        o.bind(Some(&self.stamp))?;
        o.entries.finish()?;
        let active = !outcome.pending && optional(&root.fd, OsStr::new(PENDING))?.is_some();
        let archived = folder == format!(".whisk-interrupted-{id}");
        self.revalidate(root, dest, &folder)?;
        cancel.check()?;
        Ok(RecoveryReport {
            disposable: outcome.complete() && !active && outcome.staged == 0,
            archived,
            outcome,
            folder,
            journal_bytes: self.logs[0]
                .size
                .checked_add(self.logs[1].size)
                .ok_or_else(invalid)?,
            retained_bytes: o.retained_bytes,
            retained_count: o.retained_count,
            entries: o.entries,
            proof: o.proof,
        })
    }

    // The only disposable data is a completed receipt's two private,
    // single-link logs. Never descend into a directory or remove a slot.
    fn dispose(&self, root: &Root, id: &str) -> io::Result<()> {
        let name = receipt(id)?;
        let retired = format!(".whisk-disposing-{id}");
        absent(&root.fd, OsStr::new(PENDING))?;
        check_count(&self.dir, 0)?;
        // Fail before changing either name if even the second log has
        // acquired an immutable flag or an ACL that could prevent disposal.
        for (log, expected) in LOGS.into_iter().zip(&self.logs) {
            let file = reader(&self.dir, log)?;
            scan::check_regular(&self.dir, OsStr::new(log), file.get_ref(), expected)?;
            #[cfg(target_os = "macos")]
            {
                use super::stage::metadata::darwin::{safe_flags, Acl};
                safe_flags(file.get_ref())?;
                if Acl::read(file.get_ref())?.is_some() {
                    return Err(io::Error::other(
                        "preserve receipt with protected log permissions",
                    ));
                }
            }
        }
        root.revalidate()?;
        if scan::lookup(&root.fd, OsStr::new(&name))? != self.stamp {
            return Err(invalid());
        }
        // Retire the complete receipt atomically. Even an interruption
        // between unlinks cannot expose half a receipt as a completed job.
        renameat_with(
            &root.fd,
            name.as_str(),
            &root.fd,
            retired.as_str(),
            RenameFlags::NOREPLACE,
        )?;
        self.remove_retired(root, &retired).map_err(|e| {
            io::Error::other(format!(
                "Receipt retired; cleanup unconfirmed. Check {retired} in the recovery folder. {e}"
            ))
        })
    }

    fn remove_retired(&self, root: &Root, name: &str) -> io::Result<()> {
        root.fd.sync_all()?;
        root.check_identity()?;
        let named = scan::lookup(&root.fd, OsStr::new(name))?;
        if (named.dev, named.ino) != (self.stamp.dev, self.stamp.ino) {
            return Err(invalid());
        }
        remove_logs(root, &self.dir, name, &self.logs, |log| {
            if log == "intent" {
                self.dir.sync_all()?;
            }
            Ok(())
        })?;
        root.fd.sync_all()
    }
}

/// Inspect a job for explicit recovery management. No operation is authorized
/// by the display paths, sizes, or totals.
pub fn inspect_recovery(
    destination: &Path,
    recovery: &Path,
    id: &str,
) -> io::Result<RecoveryReport> {
    inspect_recovery_with_cancel(destination, recovery, id, &Cancellation::default())
}

pub(crate) fn inspect_recovery_with_cancel(
    destination: &Path,
    recovery: &Path,
    id: &str,
    cancel: &Cancellation,
) -> io::Result<RecoveryReport> {
    cancel.check()?;
    #[cfg(target_os = "macos")]
    let _policy = scan::inhibit_hydration()?;
    let dest = Root::open(destination)?;
    let root = lock(recovery, &dest)?;
    let name = job_folder(&root, id)?;
    Journal::open(&root, &name)?.inspect(&root, &dest, id, name, true, cancel)
}

/// Consume a fresh inspection after consent to this particular operation.
pub fn manage_recovery(
    destination: &Path,
    recovery: &Path,
    id: &str,
    report: RecoveryReport,
    action: RecoveryAction,
) -> io::Result<()> {
    manage_recovery_with_cancel(
        destination,
        recovery,
        id,
        &report,
        action,
        &Cancellation::default(),
    )
}

pub(crate) fn manage_recovery_with_cancel(
    destination: &Path,
    recovery: &Path,
    id: &str,
    report: &RecoveryReport,
    action: RecoveryAction,
    cancel: &Cancellation,
) -> io::Result<()> {
    report.entries.validate(report.outcome.planned, cancel)?;
    act(
        destination,
        recovery,
        id,
        &report.outcome,
        Some(report.proof),
        action,
        cancel,
    )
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
    act(
        destination,
        recovery,
        id,
        inspected,
        None,
        RecoveryAction::Acknowledge,
        &Cancellation::default(),
    )
}

pub(super) fn act(
    destination: &Path,
    recovery: &Path,
    id: &str,
    inspected: &CopyOutcome,
    proof: Option<u64>,
    action: RecoveryAction,
    cancel: &Cancellation,
) -> io::Result<()> {
    cancel.check()?;
    let eligible = match action {
        RecoveryAction::Acknowledge => inspected.pending && inspected.uncertain == 0,
        RecoveryAction::ArchiveUncertain => {
            proof.is_some() && inspected.pending && inspected.uncertain > 0
        }
        RecoveryAction::DisposeComplete => {
            proof.is_some() && inspected.complete() && inspected.staged == 0 && !inspected.pending
        }
    };
    if !eligible {
        return Err(io::Error::other(
            "job is ineligible for this recovery action",
        ));
    }
    #[cfg(target_os = "macos")]
    let _policy = scan::inhibit_hydration()?;
    let dest = Root::open(destination)?;
    let root = lock(recovery, &dest)?;
    let name = job_folder(&root, id)?;
    let journal = Journal::open(&root, &name)?;
    let live = journal.inspect(&root, &dest, id, name, false, cancel)?;
    if live.outcome != *inspected || proof.is_some_and(|p| p != live.proof) {
        return Err(io::Error::other("job changed since inspection"));
    }
    // Stop before the first rename. Once committed, finish the checked
    // operation so a late cancellation cannot interrupt cleanup.
    cancel.check()?;
    if action == RecoveryAction::DisposeComplete && live.disposable {
        return journal.dispose(&root, id);
    }
    if !live.outcome.pending {
        return Err(invalid());
    }
    let stamp = &journal.stamp;
    let archived = format!(".whisk-interrupted-{id}");
    renameat_with(
        &root.fd,
        PENDING,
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
