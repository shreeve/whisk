//! Reviewed, one-way synchronization of directory contents.
//!
//! A preview is read-only. Applying requires the ID of a preview made with
//! the same roots, direction, mode, comparison policy, and observed versions.
//! Directory roots themselves are containers, not members of the plan.
mod apply;
mod scan;

use scan::{Kind, Stamp};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use xxhash_rust::xxh3::Xxh3;

const TRANSACTION: &str = ".whisk-transaction";
type Inventory = BTreeMap<PathBuf, Stamp>;

/// Destination-only entries are retained in Update and explicitly reviewed in Mirror.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Update,
    Mirror,
}

/// File checksums and plan IDs detect changes between trusted local folders.
pub const CHECKSUM: &str = "XXH3-128";

/// Classification of one relative path. A conflict prevents the entire apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Add,
    Update,
    Metadata,
    Extra,
    Delete,
    Skip,
    Conflict,
}

impl Action {
    /// Stable event spelling shared with the Mac client.
    pub fn name(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Update => "update",
            Self::Metadata => "metadata",
            Self::Extra => "extra",
            Self::Delete => "delete",
            Self::Skip => "skip",
            Self::Conflict => "conflict",
        }
    }

    /// Whether this entry authorizes a filesystem change after explicit approval.
    pub fn writes(self) -> bool {
        matches!(
            self,
            Self::Add | Self::Update | Self::Metadata | Self::Delete
        )
    }
}

/// One review row. `bytes` is regular-file data to stage, not physical I/O.
#[derive(Debug)]
pub struct Change {
    pub path: PathBuf,
    pub action: Action,
    pub bytes: u64,
}

/// Immutable comparison with private version evidence. Iterate `rows()` to display it.
#[derive(Debug)]
pub struct Review {
    source: PathBuf,
    destination: PathBuf,
    left: Inventory,
    right: Inventory,
    rows: Vec<Change>,
    checksum: bool,
    exclusions: Vec<OsString>,
    id: String,
}

fn root(path: &Path) -> io::Result<PathBuf> {
    let path = path.components().as_path();
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(io::Error::other(format!("expected a directory: {path:?}")));
    }
    let path = path.canonicalize()?;
    if path
        .iter()
        .any(|part| part.as_bytes().eq_ignore_ascii_case(TRANSACTION.as_bytes()))
    {
        return Err(io::Error::other(format!(
            "cannot use a private transaction as a folder root: {path:?}"
        )));
    }
    match fs::symlink_metadata(path.join(TRANSACTION)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
        Ok(_) => {
            return Err(io::Error::other(format!(
                "reserved or unfinished {TRANSACTION} in {path:?}; inspect it before continuing"
            )));
        }
    }
    Ok(path)
}

fn bind(hash: &mut Xxh3, bytes: &[u8]) {
    hash.update(&(bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}

fn fingerprint(hash: &mut Xxh3, root: &Path, entries: &Inventory) -> io::Result<()> {
    bind(hash, root.as_os_str().as_bytes());
    hash.update(&(entries.len() as u64).to_be_bytes());
    for (rel, s) in entries {
        crate::check_cancelled()?;
        bind(hash, rel.as_os_str().as_bytes());
        hash.update(&[s.kind as u8]);
        for value in [
            s.dev,
            s.ino,
            s.links,
            s.size,
            u64::from(s.mode),
            s.mtime.0 as u64,
            s.mtime.1 as u64,
            s.ctime.0 as u64,
            s.ctime.1 as u64,
        ] {
            hash.update(&value.to_be_bytes());
        }
        bind(
            hash,
            s.target
                .as_deref()
                .unwrap_or(Path::new(""))
                .as_os_str()
                .as_bytes(),
        );
        bind(hash, s.digest.as_ref().map_or(&[], |d| d.as_slice()));
    }
    Ok(())
}

fn classify(a: Option<&Stamp>, b: Option<&Stamp>, mode: Mode, strict: bool) -> Option<Action> {
    use Action::*;
    let action = match (a, b) {
        (Some(s), _) if s.kind == Kind::Special => Skip,
        (None, Some(d)) if d.kind == Kind::Special => Skip,
        (None, Some(_)) if mode == Mode::Update => Extra,
        (Some(s), Some(d)) if s.kind != d.kind => Conflict,
        // Reject privileged modes rather than silently setting or dropping them.
        (Some(s), _) if s.mode & 0o6000 != 0 => Conflict,
        (_, Some(d)) if d.mode & 0o6000 != 0 => Conflict,
        (Some(s), Some(d)) if (s.mode ^ d.mode) & 0o1000 != 0 => Conflict,
        (Some(s), _) if s.kind != Kind::Dir && s.links > 1 => Conflict,
        (_, Some(d)) if d.kind != Kind::Dir && d.links > 1 => Conflict,
        (Some(_), None) => Add,
        (None, Some(_)) => Delete,
        (Some(s), Some(d)) => match s.kind {
            Kind::File
                if s.size != d.size
                    || (if strict {
                        s.digest != d.digest
                    } else {
                        s.mtime != d.mtime
                    }) =>
            {
                Update
            }
            Kind::Link if s.link_text() != d.link_text() || s.mtime != d.mtime => Update,
            Kind::Dir | Kind::File if s.mode != d.mode || s.mtime != d.mtime => Metadata,
            _ => return None,
        },
        (None, None) => unreachable!(),
    };
    Some(action)
}

/// Compare two existing local directory roots. Refuses overlaps, ambiguous
/// names, and incomplete listings. Fast equality uses size and precise mtime;
/// `checksum` reads all in-scope regular files with XXH3-128.
pub fn compare(
    source: &Path,
    destination: &Path,
    mode: Mode,
    checksum: bool,
) -> io::Result<Review> {
    compare_excluding(source, destination, mode, checksum, &[])
}

impl Stamp {
    // Path equality normalizes repeated separators, `.` and trailing `/`.
    // The text stored by a symbolic link must survive byte for byte.
    fn link_text(&self) -> Option<&std::ffi::OsStr> {
        self.target.as_deref().map(Path::as_os_str)
    }
}

/// Compare the in-scope contents, pruning exact basenames on both sides.
/// Excluded entries also protect their destination ancestors against deletion.
pub fn compare_excluding(
    source: &Path,
    destination: &Path,
    mode: Mode,
    checksum: bool,
    exclude: &[OsString],
) -> io::Result<Review> {
    let mut filters = crate::plan::Filters::default();
    for name in exclude {
        filters.exclude(name.clone())?;
    }
    let mut exclusions = filters.excluded;
    exclusions.sort_unstable();
    exclusions.dedup();
    let source = root(source)?;
    let destination = root(destination)?;
    for (parent, child) in [(&source, &destination), (&destination, &source)] {
        let p = fs::metadata(parent)?;
        for ancestor in child.ancestors() {
            let c = fs::metadata(ancestor)?;
            if (c.dev(), c.ino()) == (p.dev(), p.ino()) {
                return Err(io::Error::other("source and destination overlap"));
            }
        }
    }
    let (left, right) = scan::scoped_pair(&source, &destination, checksum, &exclusions, false)?;
    let mut protected = BTreeSet::new();
    for rel in right.keys().filter(|rel| excluded(rel, &exclusions)) {
        protected.extend(rel.ancestors().skip(1));
    }
    let mut hash = Xxh3::new();
    hash.update(b"Whisk local review 1\0");
    hash.update(&[mode as u8, checksum as u8]);
    hash.update(&[exclusions.len() as u8]);
    for name in &exclusions {
        bind(&mut hash, name.as_bytes());
    }
    fingerprint(&mut hash, &source, &left)?;
    fingerprint(&mut hash, &destination, &right)?;
    let mut rows = Vec::new();
    let mut a = left.keys().peekable();
    let mut b = right.keys().peekable();
    while let Some(rel) = match (a.peek(), b.peek()) {
        (Some(x), Some(y)) if x == y => {
            b.next();
            a.next()
        }
        (Some(x), Some(y)) if x < y => a.next(),
        (_, Some(_)) => b.next(),
        _ => a.next(),
    } {
        crate::check_cancelled()?;
        if rel.as_os_str().is_empty() || excluded(rel, &exclusions) {
            continue;
        }
        let s = left.get(rel);
        let d = right.get(rel);
        if let Some(mut action) = classify(s, d, mode, checksum) {
            if action == Action::Delete && protected.contains(rel.as_path()) {
                action = Action::Extra;
            }
            let bytes = s
                .filter(|v| v.kind == Kind::File && matches!(action, Action::Add | Action::Update))
                .map_or(0, |v| v.size);
            bind(&mut hash, rel.as_os_str().as_bytes());
            hash.update(&[action as u8]);
            rows.push(Change {
                path: rel.clone(),
                action,
                bytes,
            });
        }
    }
    let id = format!("{:032x}", hash.digest128());
    Ok(Review {
        source,
        destination,
        left,
        right,
        rows,
        checksum,
        exclusions,
        id,
    })
}

fn excluded(path: &Path, names: &[OsString]) -> bool {
    !names.is_empty()
        && path
            .file_name()
            .is_some_and(|n| names.binary_search_by(|k| k.as_os_str().cmp(n)).is_ok())
}

impl Review {
    /// Digest of the comparison policy, both inventories, and exact actions.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Changed, retained, skipped, and conflicting paths in deterministic order.
    pub fn rows(&self) -> &[Change] {
        &self.rows
    }

    /// Type, mode, or link conflicts require manual resolution. Mirror
    /// refuses any deletion when the review includes a special-file skip.
    pub fn blocked(&self) -> bool {
        self.rows.iter().any(|r| r.action == Action::Conflict)
            || (self.rows.iter().any(|r| r.action == Action::Skip)
                && self.rows.iter().any(|r| r.action == Action::Delete))
    }

    /// Stage and publish a reviewed job against quiescent roots. Updates and
    /// removals require exclusive use by the caller. An interrupted publication
    /// may leave a partial result and a transaction for manual reconciliation.
    /// Progress reports the staged path, operation count, and logical bytes;
    /// only `Ok(())` indicates completion. An approval is a stale-plan check
    /// for trusted trees. It does not authenticate the caller.
    pub fn apply(&self, approval: &str, progress: impl FnMut(&Path, u64, u64)) -> io::Result<()> {
        if self.id != approval {
            return Err(io::Error::other(
                "stale or incorrect approval; review the current plan",
            ));
        }
        if self.blocked() {
            return Err(io::Error::other(
                "resolve conflicts or protected removals before applying",
            ));
        }
        apply::execute(self, progress)
    }
}
