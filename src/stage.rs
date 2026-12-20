//! PairSync's private, addition-only staging receipt. Each slot holds the
//! SHA-256 of one metadata record in archive order, independent of writer
//! completion order. No file contents, path lists or sidecar files.
use aws_lc_rs::digest::{Context, SHA256};
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
mod bulk;

pub(crate) const PEER: &str = concat!("pairsync/", env!("CARGO_PKG_VERSION"), "/stage-v3");
type Hash = [u8; 32];

fn hex(digest: Context) -> String {
    digest
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Debug, PartialEq)]
struct Stamp {
    dev: u64,
    ino: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    len: u64,
    blocks: u64,
    nlink: u64,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
}

impl From<&Metadata> for Stamp {
    fn from(s: &Metadata) -> Self {
        Self {
            dev: s.dev(),
            ino: s.ino(),
            mode: s.mode(),
            uid: s.uid(),
            gid: s.gid(),
            len: s.len(),
            blocks: s.blocks(),
            nlink: s.nlink(),
            mtime: s.mtime(),
            mtime_nsec: s.mtime_nsec(),
            ctime: s.ctime(),
            ctime_nsec: s.ctime_nsec(),
        }
    }
}

impl Stamp {
    fn is_dir(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }
    fn is_file(&self) -> bool {
        self.mode & 0o170000 == 0o100000
    }
    fn is_symlink(&self) -> bool {
        self.mode & 0o170000 == 0o120000
    }
}

// Match PairSync's Undo encoding exactly. Include raw relative path bytes,
// never lossy display names. The staging hash also binds mode and ownership.
fn record(name: &Path, s: &Stamp, undo: Option<&mut Context>) -> io::Result<Hash> {
    let mut storage = [0u8; 256];
    let mut buf = &mut storage[..];
    if s.is_dir() {
        buf.write_all(b"\0d")?
    } else if s.is_symlink() {
        buf.write_all(b"\0l")?
    } else if s.is_file() {
        if s.blocks.saturating_mul(512) < s.len {
            return Err(io::Error::other(format!(
                "sparse file requires rsync: {name:?}"
            )));
        }
        write!(buf, "\0{}", s.len)?
    } else {
        return Err(io::Error::other(format!(
            "unsupported staged item: {name:?}"
        )));
    };
    if s.mode & 0o7000 != 0 {
        return Err(io::Error::other(format!(
            "special permissions require rsync: {name:?}"
        )));
    }
    write!(
        buf,
        "\0{}:{}:{}:{}:{}:{}:{}\0{}\0",
        s.dev, s.ino, s.len, s.mtime, s.mtime_nsec, s.ctime, s.ctime_nsec, s.nlink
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
    for value in [s.mode, s.uid, s.gid] {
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
        record(relative, &s.into(), None)
    }

    pub fn put(&self, index: usize, path: &Path, s: &Metadata) -> io::Result<()> {
        let value = self.hash(path, s)?;
        let mut slots = self.slots.lock().unwrap();
        if slots.len() <= index {
            slots.resize(index + 1, [0; 32]);
        }
        if slots[index] != [0; 32] {
            return Err(io::Error::other("duplicate staged entry"));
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
        slots[0] = record(
            Path::new("."),
            &Stamp::from(&fs::symlink_metadata(batch)?),
            None,
        )?;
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

// Prefetch only a sliding window of sibling directories. Workers never
// wait on their children. The consumer alone advances both ordered hashes.
#[cfg(target_os = "macos")]
const MAX_CHILDREN: usize = 4096;
struct Child {
    name: OsString,
    directory: bool,
    stamp: Option<Stamp>,
}

struct Directory {
    stamp: Stamp,
    children: Option<Vec<Child>>,
}

fn stat(path: &Path) -> io::Result<Stamp> {
    fs::symlink_metadata(path)
        .map(|s| Stamp::from(&s))
        .map_err(|e| io::Error::new(e.kind(), format!("{path:?}: {e}")))
}

fn directory(path: &Path, _buf: &mut [u8]) -> io::Result<Directory> {
    let stamp = stat(path)?;
    if !stamp.is_dir() {
        return Err(io::Error::other(format!(
            "staged folder replaced: {path:?}"
        )));
    }
    #[cfg(target_os = "macos")]
    if let Some(mut children) = bulk::read(path, _buf)? {
        children.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        return Ok(Directory {
            stamp,
            children: Some(children),
        });
    }
    Ok(Directory {
        stamp,
        children: None,
    })
}

type Reply = mpsc::Sender<io::Result<Directory>>;
struct Pool {
    send: mpsc::SyncSender<(PathBuf, Reply)>,
    window: usize,
}

impl Pool {
    fn load(&self, path: PathBuf) -> io::Result<mpsc::Receiver<io::Result<Directory>>> {
        let (tx, rx) = mpsc::channel();
        self.send
            .send((path, tx))
            .map_err(|_| io::Error::other("stage reader stopped"))?;
        Ok(rx)
    }

    fn start<'a, 'env>(scope: &'a std::thread::Scope<'a, 'env>, count: usize) -> io::Result<Self> {
        let (send, rx) = mpsc::sync_channel::<(PathBuf, Reply)>(count * 2);
        let jobs = Arc::new(Mutex::new(rx));
        for _ in 0..count {
            let jobs = Arc::clone(&jobs);
            std::thread::Builder::new().spawn_scoped(scope, move || {
                let mut buf = vec![0; 64 * 1024];
                loop {
                    let job = jobs.lock().unwrap().recv();
                    let Ok((path, reply)) = job else { break };
                    let _ = reply.send(directory(&path, &mut buf));
                }
            })?;
        }
        Ok(Self {
            send,
            window: count * 2,
        })
    }
}

impl Check {
    fn add(&mut self, name: &Path, s: &Stamp) -> io::Result<()> {
        self.seal.update(&record(name, s, Some(&mut self.undo))?);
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
                .checked_add(s.len)
                .ok_or_else(|| io::Error::other("file size overflow"))?;
            if s.nlink > 1 {
                let group = self
                    .links
                    .entry((s.dev, s.ino))
                    .or_insert_with(|| (s.nlink, 0, s.len, name.to_owned()));
                if group.0 != s.nlink || group.2 != s.len {
                    return Err(io::Error::other(format!("hard link changed: {name:?}")));
                }
                group.1 += 1;
            }
        }
        Ok(())
    }
    fn visit(
        &mut self,
        pool: &Pool,
        root: &Path,
        path: &mut PathBuf,
        dir: Directory,
    ) -> io::Result<()> {
        let name = if path == root {
            Path::new(".")
        } else {
            path.strip_prefix(root).map_err(io::Error::other)?
        };
        self.add(name, &dir.stamp)?;
        let Some(children) = dir.children else {
            // Portable and wide-directory fallback: retain names only.
            let mut names = fs::read_dir(&*path)?
                .map(|e| e.map(|item| item.file_name()))
                .collect::<io::Result<Vec<_>>>()?;
            names.sort_unstable();
            for child in names {
                path.push(child);
                let s = stat(path)?;
                if s.is_dir() {
                    let dir = pool
                        .load(path.to_owned())?
                        .recv()
                        .map_err(io::Error::other)??;
                    self.visit(pool, root, path, dir)?;
                } else {
                    self.add(path.strip_prefix(root).map_err(io::Error::other)?, &s)?;
                }
                path.pop();
            }
            return Ok(());
        };
        // Start one directory at a time. Widen only for siblings of a
        // leaf. Never retain speculative metadata across a deeper subtree.
        let mut ahead = 0;
        let mut width = 1;
        let mut pending = VecDeque::new();
        let mut descended = false;
        for (index, child) in children.iter().enumerate() {
            if child.directory {
                while pending.len() < width && ahead < children.len() {
                    let next = &children[ahead];
                    if next.directory {
                        pending.push_back(pool.load(path.join(&next.name))?);
                    }
                    ahead += 1;
                }
                let sub = pending
                    .pop_front()
                    .unwrap()
                    .recv()
                    .map_err(io::Error::other)??;
                if sub
                    .children
                    .as_ref()
                    .is_some_and(|items| items.iter().all(|c| !c.directory))
                {
                    width = pool.window;
                } else {
                    pending.clear();
                    ahead = index + 1;
                    width = 1;
                    descended = true;
                }
                path.push(&child.name);
                self.visit(pool, root, path, sub)?;
            } else {
                path.push(&child.name);
                let fresh;
                let s = match &child.stamp {
                    Some(s) if !descended => s,
                    _ => {
                        fresh = stat(path)?;
                        &fresh
                    }
                };
                if s.is_dir() {
                    return Err(io::Error::other(format!("staged entry replaced: {path:?}")));
                }
                self.add(path.strip_prefix(root).map_err(io::Error::other)?, s)?;
            }
            path.pop();
        }
        Ok(())
    }
}

// Read-only and independent of the writer. PairSync alone authorizes renames.
pub(crate) fn check(root: &Path) -> io::Result<String> {
    let threads = std::thread::available_parallelism()
        .map_or(2, usize::from)
        .min(8);
    check_with(root, threads)
}

fn check_with(root: &Path, threads: usize) -> io::Result<String> {
    let mut check = Check {
        seal: Context::new(&SHA256),
        undo: Context::new(&SHA256),
        links: HashMap::new(),
        entries: 0,
        files: 0,
        bytes: 0,
        next: Instant::now(),
    };
    let dir = directory(root, &mut vec![0; 64 * 1024])?;
    std::thread::scope(|scope| {
        let pool = Pool::start(scope, threads)?;
        check.visit(&pool, root, &mut root.to_owned(), dir)
    })?;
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

    #[test]
    fn sibling_order_links_and_undo_match_a_serial_walk() -> io::Result<()> {
        fn visit(
            root: &Path,
            path: &Path,
            seal: &mut Context,
            undo: &mut Context,
        ) -> io::Result<()> {
            let name = if root == path {
                Path::new(".")
            } else {
                path.strip_prefix(root).unwrap()
            };
            let stamp = stat(path)?;
            seal.update(&record(name, &stamp, Some(undo))?);
            if stamp.is_dir() {
                let mut paths = fs::read_dir(path)?
                    .map(|e| e.map(|item| item.path()))
                    .collect::<io::Result<Vec<_>>>()?;
                paths.sort();
                for child in paths {
                    visit(root, &child, seal, undo)?;
                }
            }
            Ok(())
        }
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let tree = root.join("root");
        fs::create_dir(&tree)?;
        for n in (0..48).rev() {
            let path = tree.join(format!("d{n:02}"));
            fs::create_dir(&path)?;
            fs::write(path.join("data"), b"real")?;
            if n % 11 == 4 {
                fs::create_dir_all(path.join("deep/empty"))?;
                fs::write(path.join("z"), b"")?;
            }
        }
        fs::hard_link(tree.join("d02/data"), tree.join("d46/alias"))?;
        std::os::unix::fs::symlink("../missing", tree.join("d05/link"))?;
        fs::write(tree.join("d09/é\n"), b"abc")?;
        let mut seal = Context::new(&SHA256);
        let mut undo = Context::new(&SHA256);
        visit(root, root, &mut seal, &mut undo)?;
        let expected = format!("{}:113:54:195:199:{}", hex(seal), hex(undo));
        for n in [1, 2, 8] {
            assert_eq!(check_with(root, n)?, expected);
        }
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(tree.join("d02/data"), fs::Permissions::from_mode(0o600))?;
        fs::set_permissions(tree.join("d02/data"), fs::Permissions::from_mode(0o640))?;
        assert_ne!(check(root)?.split(':').next(), expected.split(':').next());
        fs::remove_file(tree.join("d46/alias"))?;
        assert_ne!(
            check(root)?.split(':').next_back(),
            expected.split(':').next_back()
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn wide_folder_falls_back_without_losing_names() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        for i in 0..=MAX_CHILDREN {
            fs::File::create(root.path().join(format!("f{i}")))?;
        }
        assert!(bulk::read(root.path(), &mut vec![0; 64 * 1024])?.is_none());
        let result = check(root.path())?;
        assert_eq!(
            result.split(':').nth(2).unwrap().parse::<usize>().unwrap(),
            MAX_CHILDREN + 1
        );
        Ok(())
    }
}
