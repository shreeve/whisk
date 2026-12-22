//! Compare two folders, review the differences, and make one match the other.
//!
//! ```
//! use whisk::job::Cancellation;
//! use whisk::sync::{Action, Request, Scope};
//! # fn main() -> std::io::Result<()> {
//! let root = tempfile::tempdir()?;
//! let source = root.path().canonicalize()?.join("source");
//! let destination = source.with_file_name("destination");
//! std::fs::create_dir(&source)?;
//! std::fs::create_dir(&destination)?;
//! std::fs::write(source.join("report"), b"ready")?;
//! let request = Request::new(&source, &destination, Scope::All);
//! let review = request.compare(&Cancellation::default())?;
//! assert_eq!(review.page(0, 1)?[0].action, Action::Add);
//! assert_eq!(review.summary().bytes_to_copy, 5);
//! assert!(!destination.join("report").exists());
//! # Ok(())
//! # }
//! ```
mod ahead;
mod approve;
mod compare;
mod copy;
mod direct;
mod files;
mod place;
mod plan;
pub mod remote;
mod scan;
mod store;

pub use approve::Consent;
pub(crate) use place::Question;
pub use place::{Place, Purpose};

use crate::job::Cancellation;
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

/// What a finished copy or sync did.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Outcome {
    pub items: usize,
    pub bytes: u64,
    /// Everything that was left alone, in path order.
    pub skipped: Vec<crate::Skipped>,
}

/// Workers for one job. More only compete for the same disk.
fn threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8))
}

/// Apps start with room for only 256 open files, which one wide pass can use.
fn raise_file_limit() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        const WANTED: libc::rlim_t = 10_240; // OPEN_MAX, the most macOS accepts
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: both calls only use this initialized structure.
        unsafe {
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 && limit.rlim_cur < WANTED {
                limit.rlim_cur = WANTED.min(limit.rlim_max);
                libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
            }
        }
    });
}

// A worker can fail while another panics. Join every started thread, even
// on a spawn error, so scope teardown cannot replace the first error.
struct Workers<'scope> {
    handles: Vec<std::thread::ScopedJoinHandle<'scope, io::Result<()>>>,
    panic_message: &'static str,
}

impl<'scope> Workers<'scope> {
    fn new(panic_message: &'static str) -> Self {
        Self {
            handles: Vec::with_capacity(4),
            panic_message,
        }
    }

    fn push(
        &mut self,
        worker: io::Result<std::thread::ScopedJoinHandle<'scope, io::Result<()>>>,
    ) -> io::Result<()> {
        match worker {
            Ok(handle) => self.handles.push(handle),
            Err(error) => return self.join().and(Err(error)),
        }
        Ok(())
    }

    fn join(&mut self) -> io::Result<()> {
        let mut status = Ok(());
        for handle in self.handles.drain(..) {
            let result = handle
                .join()
                .unwrap_or_else(|_| Err(io::Error::other(self.panic_message)));
            status = status.and(result);
        }
        status
    }
}

#[test]
fn worker_errors_join_every_started_thread() -> io::Result<()> {
    std::thread::scope(|scope| {
        let mut workers = Workers::new("comparison worker panicked");
        workers.push(Ok(scope.spawn(|| panic!("failed reread"))))?;
        let caller: io::Result<()> = Err(io::ErrorKind::Interrupted.into());
        let error = caller.and(workers.join()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);

        workers.push(Ok(scope.spawn(|| panic!("failed reread"))))?;
        let error = workers
            .push(Err(io::ErrorKind::WouldBlock.into()))
            .unwrap_err();
        assert_eq!(error.to_string(), "comparison worker panicked");
        let error = workers
            .push(Err(io::ErrorKind::WouldBlock.into()))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        Ok(())
    })
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Mode {
    /// Every selected top-level name must be absent at the destination.
    Copy,
    /// Keep destination-only entries without walking their descendants.
    #[default]
    Update,
    /// List candidate removals for explicit review inside the selected scope.
    Mirror,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Scope {
    All,
    /// Exact top-level source names. Empty or stale selections fail.
    Selected(Vec<OsString>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Request {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub scope: Scope,
    pub mode: Mode,
    /// Files of the same size and date count as equal, as with rsync.
    pub quick_mode: bool,
    /// Read each new file back and compare it before it gets its name.
    pub verify_content: bool,
    /// Literal basenames protected at every depth.
    pub excluded: Vec<OsString>,
    /// For a copy of a single item, its name at the destination.
    pub rename: Option<OsString>,
}

impl Request {
    pub fn new(source: impl Into<PathBuf>, destination: impl Into<PathBuf>, scope: Scope) -> Self {
        Self {
            source: source.into(),
            destination: destination.into(),
            scope,
            mode: Mode::Update,
            quick_mode: true,
            verify_content: false,
            excluded: Vec::new(),
            rename: None,
        }
    }

    /// The same request, down to the spelling of both folders.
    fn same(&self, other: &Self) -> bool {
        self == other
            && self.source.as_os_str() == other.source.as_os_str()
            && self.destination.as_os_str() == other.destination.as_os_str()
    }

    /// Run on a worker thread. On cancellation or an incomplete scan, discard
    /// the partial review. Metadata comparisons cover modes and mtimes.
    pub fn compare(&self, cancel: &Cancellation) -> io::Result<Review> {
        plan::build(self, cancel)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Action {
    Add,
    Replace,
    Metadata,
    Skip,
    Keep,
    Delete,
    Protect,
    Conflict,
}

impl Action {
    // Only an in-scope source entry can establish a nonempty Mirror.
    fn source_witness(self) -> bool {
        matches!(
            self,
            Self::Add | Self::Replace | Self::Metadata | Self::Skip
        )
    }
}

/// Evidence behind the data decision. A data match can still require Metadata.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reason {
    SourceOnly,
    DestinationOnly,
    Occupied,
    TypeMismatch,
    Excluded,
    Special,
    ProtectedChild,
    /// Other names in the copy share its file, so this one gets a new file.
    HardLink,
    PrivilegedMode,
    Directory,
    LinkEqual,
    LinkMismatch,
    Size,
    Empty,
    QuickMatch,
    HeadMismatch,
    ContentMismatch,
    ContentEqual,
    SkippedConflict,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Row {
    pub path: PathBuf,
    pub action: Action,
    pub reason: Reason,
    /// Logical regular-file data to copy, excluding metadata.
    pub bytes_to_copy: u64,
    /// Includes repeated ranges in the final whole-file pass.
    pub bytes_read_per_side: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Record {
    row: Row,
    source: Option<scan::Stamp>,
    destination: Option<scan::Stamp>,
}

impl Record {
    /// The kind of an item that is never copied or replaced.
    fn special(&self) -> Option<&'static str> {
        let kind = |s: &Option<scan::Stamp>| s.as_ref().and_then(|s| s.kind.skipped());
        kind(&self.source).or_else(|| kind(&self.destination).filter(|_| self.source.is_some()))
    }
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct Summary {
    pub bytes_to_copy: u64,
    pub bytes_read_per_side: u64,
    pub deletions: usize,
    pub conflicts: usize,
    pub quick_matches: usize,
    /// Special source entries and explicitly omitted conflict paths.
    pub skipped: usize,
    /// The conflicts among them.
    pub skipped_conflicts: usize,
    /// Mirror without an eligible source root entry requires separate confirmation.
    pub empty_source: bool,
}

#[derive(Debug)]
pub struct Review {
    records: store::Store,
    summary: Summary,
    request: Request,
    cancel: Cancellation,
    source: remote::Source,
    destination: scan::Root,
    /// Folders that could not be read. Their contents stay as they are.
    unread: Vec<crate::Skipped>,
}

impl Review {
    pub fn summary(&self) -> &Summary {
        &self.summary
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn spilled(&self) -> bool {
        self.records.spilled()
    }

    /// Return up to 1,024 rows. A failed spill read never looks like an empty review.
    pub fn page(&self, offset: usize, limit: usize) -> io::Result<Vec<Row>> {
        page(&self.records, offset, limit)
    }

    pub fn rows(&self) -> impl Iterator<Item = io::Result<Row>> + '_ {
        records(&self.records).map(|record| record.map(|r| r.row))
    }

    /// Paths and types for the job log, in review order.
    pub fn skipped(&self) -> impl Iterator<Item = io::Result<crate::Skipped>> + '_ {
        skipped(&self.records)
    }

    /// A clear review still needs approval and live version checks.
    pub fn blocked(&self) -> bool {
        self.summary.conflicts != 0 || (self.summary.empty_source && self.summary.deletions != 0)
    }
}

fn page(store: &store::Store, offset: usize, limit: usize) -> io::Result<Vec<Row>> {
    let page = store.page(offset, limit.min(1024))?;
    Ok(page.into_iter().map(|r| r.row).collect())
}

fn skipped(store: &store::Store) -> impl Iterator<Item = io::Result<crate::Skipped>> + '_ {
    records(store).filter_map(|record| match record {
        Err(e) => Some(Err(e)),
        Ok(record) => {
            let kind = match record.row.reason {
                Reason::Special => record.special()?,
                Reason::SkippedConflict => crate::Skipped::CONFLICT,
                _ => return None,
            };
            let path = record.row.path;
            Some(Ok(crate::Skipped { path, kind }))
        }
    })
}

fn records(store: &store::Store) -> impl Iterator<Item = io::Result<Record>> + '_ {
    let mut offset = 0;
    let mut page = Vec::new().into_iter();
    std::iter::from_fn(move || {
        if page.len() == 0 && offset < store.len() {
            match store.page(offset, 256) {
                Ok(batch) if !batch.is_empty() => {
                    offset += batch.len();
                    page = batch.into_iter();
                }
                result => {
                    offset = store.len();
                    return Some(Err(result
                        .err()
                        .unwrap_or_else(|| io::ErrorKind::UnexpectedEof.into())));
                }
            }
        }
        page.next().map(Ok)
    })
}
