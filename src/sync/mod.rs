//! One-way comparison and reviewed execution between two existing local directories.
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
mod apply;
mod compare;
mod journal;
mod mutation;
mod plan;
pub mod remote;
mod scan;
mod stage;
mod store;
mod tree;
mod verify;

pub use apply::{ApprovedCopy, CopyTotals, SyncAuthorization};
pub use journal::{acknowledge_interrupted_copy, inspect_copy, CopyOutcome};

use crate::job::Cancellation;
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

// Only the receiver can attest that execution stopped before publication
// and left no private job behind. Neither errno nor a missing receipt proves it.
#[derive(Debug)]
struct Unpublished(io::Error);

impl std::fmt::Display for Unpublished {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for Unpublished {}

pub(crate) fn unpublished(error: io::Error) -> io::Error {
    io::Error::new(error.kind(), Unpublished(error))
}

pub(crate) fn is_unpublished(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|e| e.is::<Unpublished>())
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
    /// Size and precise mtime can miss edits with restored timestamps.
    pub quick_mode: bool,
    /// Compare staged bytes to the source, then check the published content.
    pub verify_content: bool,
    /// Literal basenames protected at every depth.
    pub excluded: Vec<OsString>,
    /// Source and destination UI generations, in that order.
    pub pane_revisions: [u64; 2],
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
            pane_revisions: [0; 2],
        }
    }

    /// Run on a worker thread. On cancellation or an incomplete scan, discard
    /// the partial review. Metadata comparisons cover modes and mtimes.
    pub fn compare(&self, cancel: &Cancellation) -> io::Result<Review> {
        plan::build(self, cancel)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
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
    HardLink,
    PrivilegedMode,
    Directory,
    LinkEqual,
    LinkMismatch,
    Size,
    Empty,
    QuickMatch,
    HeadMismatch,
    TailMismatch,
    ContentMismatch,
    ContentEqual,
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

#[derive(Debug, Default)]
pub struct Summary {
    pub bytes_to_copy: u64,
    pub bytes_read_per_side: u64,
    pub deletions: usize,
    pub conflicts: usize,
    pub quick_matches: usize,
    /// Special source entries, excluding unchanged matches and user exclusions.
    pub skipped: usize,
    /// Both root filesystems have recognized subsecond timestamp support.
    pub quick_mode_available: bool,
    /// Mirror of an empty root requires separate confirmation.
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
        Ok(self
            .records
            .page(offset, limit.min(1024))?
            .into_iter()
            .map(|r| r.row)
            .collect())
    }

    pub fn rows(&self) -> impl Iterator<Item = io::Result<Row>> + '_ {
        records(&self.records).map(|record| record.map(|r| r.row))
    }

    /// Paths and types for the job log, in review order.
    pub fn skipped(&self) -> impl Iterator<Item = io::Result<crate::Skipped>> + '_ {
        records(&self.records).filter_map(|record| match record {
            Err(e) => Some(Err(e)),
            Ok(record) if record.row.reason == Reason::Special => {
                let kind = record.source?.kind.skipped()?;
                Some(Ok(crate::Skipped {
                    path: record.row.path,
                    kind,
                }))
            }
            _ => None,
        })
    }

    /// A clear review still needs approval and live version checks.
    pub fn blocked(&self) -> bool {
        self.summary.conflicts != 0 || (self.summary.empty_source && self.summary.deletions != 0)
    }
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
