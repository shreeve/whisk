//! PairSync's private, addition-only staging receipt. Each slot holds the
//! SHA-256 of one metadata record in archive order, independent of writer
//! completion order. No file contents, path lists or sidecar files.
use aws_lc_rs::digest::{Context, SHA256};
use std::collections::HashMap;
use std::fs::{self, Metadata};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(crate) const PEER: &str = concat!("pairsync/", env!("CARGO_PKG_VERSION"), "/stage-v2");
type Hash = [u8; 32];

fn hex(digest: Context) -> String {
    digest
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// Match PairSync's Undo encoding exactly. Include raw relative path bytes,
// never lossy display names. The staging hash also binds mode and ownership.
fn record(name: &Path, s: &Metadata, undo: Option<&mut Context>) -> io::Result<Hash> {
    let mut storage = [0u8; 256];
    let mut buf = &mut storage[..];
    if s.is_dir() {
        buf.write_all(b"\0d")?
    } else if s.is_symlink() {
        buf.write_all(b"\0l")?
    } else if s.is_file() {
        if s.blocks().saturating_mul(512) < s.len() {
            return Err(io::Error::other(format!(
                "sparse file requires rsync: {name:?}"
            )));
        }
        write!(buf, "\0{}", s.len())?
    } else {
        return Err(io::Error::other(format!(
            "unsupported staged item: {name:?}"
        )));
    };
    if s.mode() & 0o7000 != 0 {
        return Err(io::Error::other(format!(
            "special permissions require rsync: {name:?}"
        )));
    }
    write!(
        buf,
        "\0{}:{}:{}:{}:{}:{}:{}\0{}\0",
        s.dev(),
        s.ino(),
        s.len(),
        s.mtime(),
        s.mtime_nsec(),
        s.ctime(),
        s.ctime_nsec(),
        s.nlink()
    )?;
    let left = buf.len();
    let stamp = &storage[..256 - left];
    let bytes = name.as_os_str().as_bytes();
    if let Some(undo) = undo.filter(|_| bytes.contains(&b'/')) {
        undo.update(bytes);
        undo.update(stamp);
    }
    let mut hash = Context::new(&SHA256);
    hash.update(bytes);
    hash.update(stamp);
    for value in [s.mode(), s.uid(), s.gid()] {
        hash.update(&value.to_be_bytes());
    }
    Ok(hash.finish().as_ref().try_into().unwrap())
}

pub(crate) struct Linked {
    old: Hash,
    initial: Metadata,
    pub links: u64,
}

fn stable(s: &Metadata) -> (u64, u64, u64, i64, i64, u32, u32, u32) {
    (
        s.dev(),
        s.ino(),
        s.len(),
        s.mtime(),
        s.mtime_nsec(),
        s.mode(),
        s.uid(),
        s.gid(),
    )
}

pub(crate) struct Ledger {
    root: PathBuf,
    slots: Mutex<Vec<Hash>>,
}

impl Ledger {
    pub fn new(stage: &Path) -> Self {
        Self {
            root: stage.join(crate::ROOT),
            slots: Mutex::default(),
        }
    }

    fn hash(&self, path: &Path, s: &Metadata) -> io::Result<Hash> {
        let relative = path.strip_prefix(&self.root).map_err(io::Error::other)?;
        record(relative, s, None)
    }

    pub fn put(&self, index: usize, path: &Path, s: &Metadata) -> io::Result<()> {
        let value = self.hash(path, s)?;
        let mut slots = self.slots.lock().unwrap();
        if slots.len() <= index {
            slots.resize(index + 1, [0; 32]);
        }
        slots[index] = value;
        Ok(())
    }

    // Each hard link changes the first name's ctime and link count. Match
    // its original record before replacing it with the final inode stamp.
    pub fn before_link(&self, first: &Path, s: Metadata) -> io::Result<Linked> {
        if s.nlink() != 1 {
            return Err(io::Error::other(format!("unexpected links: {first:?}")));
        }
        Ok(Linked {
            old: self.hash(first, &s)?,
            initial: s,
            links: 2,
        })
    }

    pub fn relink(&self, originals: HashMap<&Path, Linked>) -> io::Result<()> {
        if originals.is_empty() {
            return Ok(());
        }
        let mut changes = HashMap::with_capacity(originals.len());
        for (first, group) in originals {
            let final_meta = fs::symlink_metadata(first)?;
            if stable(&final_meta) != stable(&group.initial) || final_meta.nlink() != group.links {
                return Err(io::Error::other(format!(
                    "hard link changed during copy: {first:?}"
                )));
            }
            changes.insert(group.old, self.hash(first, &final_meta)?);
        }
        for slot in self.slots.lock().unwrap().iter_mut() {
            if let Some(new) = changes.remove(slot) {
                *slot = new;
                if changes.is_empty() {
                    break;
                }
            }
        }
        if !changes.is_empty() {
            return Err(io::Error::other("hard link source changed during copy"));
        }
        Ok(())
    }

    pub fn finish(&self, batch: &Path, count: u64) -> io::Result<String> {
        let mut slots = self.slots.lock().unwrap();
        if slots.len() as u64 != count || slots.is_empty() {
            return Err(io::Error::other("incomplete staged selection"));
        }
        // Whisk's private root rename changes only this ctime.
        slots[0] = record(Path::new("."), &fs::symlink_metadata(batch)?, None)?;
        let mut seal = Context::new(&SHA256);
        for slot in slots.iter() {
            if *slot == [0; 32] {
                return Err(io::Error::other("missing staged entry"));
            }
            seal.update(slot);
        }
        Ok(hex(seal))
    }
}

struct Check {
    seal: Context,
    undo: Context,
    links: HashMap<(u64, u64), (u64, u64, u64, PathBuf)>,
    entries: u64,
    files: u64,
    bytes: u64,
    next: Instant,
}

impl Check {
    fn visit(&mut self, root: &Path, path: &mut PathBuf) -> io::Result<()> {
        let relative = path.strip_prefix(root).map_err(io::Error::other)?;
        let name = if path == root {
            Path::new(".")
        } else {
            relative
        };
        let s = fs::symlink_metadata(&*path)
            .map_err(|e| io::Error::new(e.kind(), format!("{name:?}: {e}")))?;
        self.seal.update(&record(name, &s, Some(&mut self.undo))?);
        self.entries += 1;
        if self.entries % 1024 == 0 && Instant::now() >= self.next {
            self.next = Instant::now() + Duration::from_millis(500);
            writeln!(
                io::stdout().lock(),
                "progress:{}:{}",
                self.entries - 1,
                serde_json::json!(name.to_string_lossy())
            )?;
        }
        if s.is_file() {
            self.files += 1;
            self.bytes = self
                .bytes
                .checked_add(s.len())
                .ok_or_else(|| io::Error::other("file size overflow"))?;
            if s.nlink() > 1 {
                let group = self
                    .links
                    .entry((s.dev(), s.ino()))
                    .or_insert_with(|| (s.nlink(), 0, s.len(), name.to_owned()));
                if group.0 != s.nlink() || group.2 != s.len() {
                    return Err(io::Error::other(format!("hard link changed: {name:?}")));
                }
                group.1 += 1;
            }
        } else if s.is_dir() {
            let mut children = fs::read_dir(&*path)?
                .map(|child| child.map(|e| e.file_name()))
                .collect::<io::Result<Vec<_>>>()?;
            children.sort_unstable();
            for child in children {
                path.push(child);
                self.visit(root, path)?;
                path.pop();
            }
        }
        Ok(())
    }
}

// Read-only and independent of the writer. PairSync alone authorizes renames.
pub(crate) fn check(root: &Path) -> io::Result<String> {
    let mut check = Check {
        seal: Context::new(&SHA256),
        undo: Context::new(&SHA256),
        links: HashMap::new(),
        entries: 0,
        files: 0,
        bytes: 0,
        next: Instant::now(),
    };
    check.visit(root, &mut root.to_owned())?;
    let logical = check.bytes;
    for (expected, seen, size, first) in check.links.into_values() {
        if expected != seen {
            return Err(io::Error::other(format!(
                "hard link outside staged folder: {first:?}"
            )));
        }
        check.bytes -= (seen - 1) * size;
    }
    Ok(format!(
        "{}:{}:{}:{}:{logical}:{}",
        hex(check.seal),
        check.entries,
        check.files,
        check.bytes,
        hex(check.undo)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{plan::Filters, receiver::receive, sender::Source, ENCODER, ROOT};

    #[test]
    fn receipt_matches_real_tree_and_rejects_edits() -> io::Result<()> {
        let src = tempfile::tempdir()?;
        let folder = src.path().join("tree");
        fs::create_dir(&folder)?;
        fs::create_dir(folder.join("empty"))?;
        fs::write(folder.join("alpha"), b"first")?;
        fs::hard_link(folder.join("alpha"), folder.join("beta"))?;
        fs::hard_link(folder.join("alpha"), folder.join("zeta"))?;
        std::os::unix::fs::symlink("absent", folder.join("dangling"))?;
        fs::write(folder.join("x\ny"), vec![7; 150_000])?;
        for n in 0..128 {
            fs::write(folder.join(format!("f{n}")), b"123")?;
        }
        let mut archive = Vec::new();
        let source = Source {
            disk: src.path(),
            member: Path::new(ROOT),
            staging_name: None,
            filters: None,
        };
        ENCODER.send(&source, &mut archive)?;
        for writers in [1, 4, 8] {
            let stage = tempfile::tempdir()?;
            let filters = Filters {
                stage_receipt: true,
                ..Filters::default()
            };
            let received = receive(archive.as_slice(), stage.path(), writers, &filters, |_| {})?;
            received.finish_directories()?;
            let batch = stage.path().join("batch");
            fs::rename(stage.path().join(ROOT), &batch)?;
            let seal = received.stage_seal(&batch)?.unwrap();
            let checked = check(&batch)?;
            let parts: Vec<_> = checked.split(':').collect();
            assert_eq!(parts[0], seal);
            assert_eq!(parts[1], received.entries.to_string());
            assert_eq!(parts[2], "132");
            assert_eq!(parts[3], received.bytes.to_string());
            assert_eq!(parts[4], (received.bytes + 10).to_string());
            fs::write(batch.join("tree/f0"), b"xyz")?;
            assert_ne!(check(&batch)?.split(':').next(), Some(seal.as_str()));
            fs::hard_link(batch.join("tree/alpha"), stage.path().join("outside"))?;
            assert!(check(&batch).is_err());
        }
        Ok(())
    }
}
