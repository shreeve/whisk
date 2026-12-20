//! PairSync's private, addition-only staging receipt. Each slot holds the
//! SHA-256 of one metadata record in archive order, independent of writer
//! completion order. Only directories enter the private scheduling index.
use aws_lc_rs::digest::{Context, SHA256};
use rustix::fs::{openat, statat, AtFlags, Mode, OFlags};
use std::collections::{HashMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
mod bulk;

pub(crate) const PEER: &str = concat!("pairsync/", env!("CARGO_PKG_VERSION"), "/stage-v4");
type Hash = [u8; 32];
const MAX_INDEX: usize = 512 * 1024 * 1024;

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

    pub fn open_root(&self) -> io::Result<File> {
        open_root(&self.root)
    }

    pub fn open_folder(&self, root: &File, path: &Path) -> io::Result<File> {
        let rel = path.strip_prefix(&self.root).map_err(io::Error::other)?;
        if rel.as_os_str().is_empty() {
            return root.try_clone();
        }
        folder(root, rel)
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

    pub fn finish<'a>(
        &self,
        batch: &Path,
        count: u64,
        dirs: impl Iterator<Item = &'a Path>,
    ) -> io::Result<String> {
        let tree = self.tree_seal(batch, count)?;
        // Use the decoder's existing archive order. This file is a sibling
        // in PairSync's private stage, never part of the published selection.
        let mut index = Vec::from(tree.as_bytes());
        for dir in dirs {
            let name = dir.strip_prefix(&self.root).map_err(io::Error::other)?;
            if !name.as_os_str().is_empty() {
                index.extend_from_slice(name.as_os_str().as_bytes());
                index.push(0);
                if index.len() > MAX_INDEX {
                    return Err(io::Error::other("staged folder index too large"));
                }
            }
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(index_path(batch)?)?;
        file.write_all(&index)?;
        Ok(index_seal(&index))
    }

    fn tree_seal(&self, batch: &Path, count: u64) -> io::Result<String> {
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

fn index_path(batch: &Path) -> io::Result<PathBuf> {
    let mut name = batch
        .file_name()
        .ok_or_else(|| io::Error::other("missing batch"))?
        .to_owned();
    name.push(".folders");
    Ok(batch.with_file_name(name))
}

fn index_seal(index: &[u8]) -> String {
    let mut hash = Context::new(&SHA256);
    hash.update(index);
    hex(hash)
}

fn changed() -> io::Error {
    io::Error::other("The staged folder changed")
}

// The expected seal comes from the authenticated receiver, never the disk.
// Check it before using a single folder name for speculative I/O.
pub(crate) fn check_folders(root: &Path, expected: &str) -> io::Result<String> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(index_path(root)?)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.mode() & 0o077 != 0 {
        return Err(changed());
    }
    if meta.len() > MAX_INDEX as u64 {
        return Err(changed());
    }
    let mut index = Vec::with_capacity(meta.len() as usize);
    file.take(meta.len() + 1).read_to_end(&mut index)?;
    if index.len() < 64 || index.len() as u64 != meta.len() || index_seal(&index) != expected {
        return Err(changed());
    }
    let (tree, names) = index.split_at(64);
    let tree = std::str::from_utf8(tree).map_err(|_| changed())?;
    let result = check_with(root, threads(), names)?;
    let (actual, tail) = result.split_once(':').ok_or_else(changed)?;
    if actual != tree {
        return Err(changed());
    }
    Ok(format!("{expected}:{tail}"))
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

// Bound the metadata in each prefetched result. Only the ordered consumer
// opens exceptionally wide fallback listings, retaining names without stamps.
#[cfg(target_os = "macos")]
const MAX_CHILDREN: usize = 16384;
struct Child {
    name: OsString,
    directory: bool,
    stamp: Option<Stamp>,
}

struct Directory {
    stamp: Stamp,
    children: Option<Vec<Child>>,
}

#[cfg(test)]
fn stat(path: &Path) -> io::Result<Stamp> {
    fs::symlink_metadata(path)
        .map(|s| Stamp::from(&s))
        .map_err(|e| io::Error::new(e.kind(), format!("{path:?}: {e}")))
}

fn open_root(root: &Path) -> io::Result<File> {
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)
}

// Resolve each indexed folder below the pinned batch, even if a parent
// was replaced with a link after the writer finished.
fn folder(root: &File, path: &Path) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    #[cfg(target_os = "macos")]
    {
        let no_links = OFlags::from_bits_retain(libc::O_NOFOLLOW_ANY as _);
        Ok(openat(root, path, flags | no_links, Mode::empty())?.into())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut fd = root.try_clone()?;
        for name in path {
            fd = openat(&fd, name, flags | OFlags::NOFOLLOW, Mode::empty())?.into();
        }
        Ok(fd)
    }
}

#[allow(clippy::unnecessary_cast)]
fn child_stamp(dir: &File, name: &OsStr) -> io::Result<Stamp> {
    let s = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
    Ok(Stamp {
        dev: s.st_dev as u64,
        ino: s.st_ino as u64,
        mode: s.st_mode as u32,
        uid: s.st_uid,
        gid: s.st_gid,
        len: s.st_size as u64,
        blocks: s.st_blocks as u64,
        nlink: s.st_nlink as u64,
        mtime: s.st_mtime as i64,
        mtime_nsec: s.st_mtime_nsec as i64,
        ctime: s.st_ctime as i64,
        ctime_nsec: s.st_ctime_nsec as i64,
    })
}

fn directory(dir: &File, _buf: &mut [u8]) -> io::Result<Directory> {
    let stamp = Stamp::from(&dir.metadata()?);
    #[cfg(target_os = "macos")]
    if let Some(mut children) = bulk::read(dir, _buf)? {
        for child in &mut children {
            if !child.directory && child.stamp.is_none() {
                child.stamp = Some(child_stamp(dir, &child.name)?);
            }
        }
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

enum Listing {
    Batch(std::vec::IntoIter<Child>),
    Names(File, std::vec::IntoIter<OsString>),
}

impl Listing {
    fn new(root: &File, path: &Path, dir: Directory) -> io::Result<Self> {
        if let Some(children) = dir.children {
            return Ok(Self::Batch(children.into_iter()));
        }
        let fd = if path.as_os_str().is_empty() {
            root.try_clone()?
        } else {
            folder(root, path)?
        };
        if Stamp::from(&fd.metadata()?) != dir.stamp {
            return Err(changed());
        }
        let mut names = Vec::new();
        for entry in rustix::fs::Dir::read_from(&fd)? {
            let item = entry?;
            let bytes = item.file_name().to_bytes();
            if !matches!(bytes, b"." | b"..") {
                names.push(OsStr::from_bytes(bytes).to_owned());
            }
        }
        names.sort_unstable();
        Ok(Self::Names(fd, names.into_iter()))
    }

    fn next(&mut self) -> io::Result<Option<Child>> {
        match self {
            Self::Batch(items) => Ok(items.next()),
            Self::Names(fd, items) => {
                let Some(name) = items.next() else {
                    return Ok(None);
                };
                let s = child_stamp(fd, &name)?;
                Ok(Some(Child {
                    name,
                    directory: s.is_dir(),
                    stamp: Some(s),
                }))
            }
        }
    }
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

    fn start<'a, 'env>(
        scope: &'a std::thread::Scope<'a, 'env>,
        count: usize,
        root: &'env File,
    ) -> io::Result<Self> {
        let (send, rx) = mpsc::sync_channel::<(PathBuf, Reply)>(count * 2);
        let jobs = Arc::new(Mutex::new(rx));
        for _ in 0..count {
            let jobs = Arc::clone(&jobs);
            std::thread::Builder::new().spawn_scoped(scope, move || {
                let mut buf = vec![0; 64 * 1024];
                loop {
                    let job = jobs.lock().unwrap().recv();
                    let Ok((path, reply)) = job else { break };
                    let _ =
                        reply.send(folder(root, &path).and_then(|dir| directory(&dir, &mut buf)));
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
}

// The writer knows the complete folder schedule, including non-leaf
// siblings. Schedule each folder once. Do not discard results when depth
// changes or submit individual jobs for regular files.
pub(crate) fn threads() -> usize {
    std::thread::available_parallelism()
        .map_or(2, usize::from)
        .min(8)
}

fn check_with(root: &Path, threads: usize, names: &[u8]) -> io::Result<String> {
    let mut check = Check {
        seal: Context::new(&SHA256),
        undo: Context::new(&SHA256),
        links: HashMap::new(),
        entries: 0,
        files: 0,
        bytes: 0,
        next: Instant::now(),
    };
    let mut dirs = names.split(|&b| b == 0);
    if dirs.next_back() != Some(&[][..]) {
        return Err(changed());
    }
    let fd = open_root(root)?;
    std::thread::scope(|scope| -> io::Result<()> {
        let pool = Pool::start(scope, threads, &fd)?;
        let mut pending = VecDeque::new();
        let mut path = PathBuf::new();
        let mut stack = Vec::new();
        let mut dir = directory(&fd, &mut vec![0; 64 * 1024])?;
        check.add(Path::new("."), &dir.stamp)?;
        loop {
            while pending.len() < pool.window {
                let Some(bytes) = dirs.next() else { break };
                let rel = Path::new(OsStr::from_bytes(bytes));
                if bytes.is_empty()
                    || !rel
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_)))
                {
                    return Err(changed());
                }
                pending.push_back((bytes, pool.load(rel.to_owned())?));
            }
            stack.push(Listing::new(&fd, &path, dir)?);
            loop {
                let Some(children) = stack.last_mut() else {
                    return if pending.is_empty() && dirs.next().is_none() {
                        Ok(())
                    } else {
                        Err(changed())
                    };
                };
                let Some(child) = children.next()? else {
                    stack.pop();
                    path.pop();
                    continue;
                };
                path.push(&child.name);
                let rel = path.as_path();
                if child.directory {
                    let (expected, rx) = pending.pop_front().ok_or_else(changed)?;
                    if rel.as_os_str().as_bytes() != expected {
                        return Err(changed());
                    }
                    dir = rx.recv().map_err(io::Error::other)??;
                    check.add(rel, &dir.stamp)?;
                    break;
                }
                let stamp = child.stamp.as_ref().ok_or_else(changed)?;
                if stamp.is_dir() {
                    return Err(changed());
                }
                check.add(rel, stamp)?;
                path.pop();
            }
        }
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

    fn schedule(root: &Path) -> io::Result<Vec<u8>> {
        fn collect(root: &Path, path: &Path, buf: &mut Vec<u8>) -> io::Result<()> {
            let mut children = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
            children.sort_unstable_by_key(|d| d.file_name());
            for child in children {
                if child.file_type()?.is_dir() {
                    let p = child.path();
                    buf.extend_from_slice(p.strip_prefix(root).unwrap().as_os_str().as_bytes());
                    buf.push(0);
                    collect(root, &p, buf)?;
                }
            }
            Ok(())
        }
        let mut buf = Vec::new();
        collect(root, root, &mut buf)?;
        Ok(buf)
    }
    fn check(root: &Path) -> io::Result<String> {
        check_with(root, threads(), &schedule(root)?)
    }

    #[test]
    fn never_open_a_swapped_ancestor() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let other = tempfile::tempdir()?;
        fs::create_dir(other.path().join("inner"))?;
        std::os::unix::fs::symlink(other.path(), temp.path().join("redirect"))?;
        let root = open_root(temp.path())?;
        assert!(folder(&root, Path::new("redirect/inner")).is_err());
        Ok(())
    }

    #[test]
    fn indexed_folders_detect_deep_edits_and_preserve_order() -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let src = tempfile::tempdir()?;
        let folder = src.path().join("nested");
        fs::create_dir(&folder)?;
        for i in 0..300 {
            let path = folder.join(format!("dir-{i}")).join("empty");
            fs::create_dir_all(&path)?;
            fs::write(path.with_file_name("leaf"), b"data")?;
        }
        let mut archive = Vec::new();
        let source = Source {
            disk: src.path(),
            member: Path::new(ROOT),
            staging_name: None,
            filters: None,
        };
        ENCODER.send(&source, &mut archive)?;
        let filters = Filters {
            stage_receipt: true,
            ..Default::default()
        };
        let stage = tempfile::tempdir()?;
        let received = receive(archive.as_slice(), stage.path(), 4, &filters, |_| {})?;
        received.finish_directories()?;
        let batch = stage.path().join("batch");
        fs::rename(stage.path().join(ROOT), &batch)?;
        let seal = received.stage_seal(&batch)?.unwrap();
        let file = index_path(&batch)?;
        let index = fs::read(&file)?;
        assert_eq!(&index[64..], schedule(&batch)?);
        assert_eq!(
            check_folders(&batch, &seal)?.split_once(':').unwrap().1,
            check(&batch)?.split_once(':').unwrap().1
        );
        let leaf = batch.join("nested/dir-12/leaf");
        fs::write(&file, &index[..index.len() - 1])?;
        assert!(check_folders(&batch, &seal).is_err());
        fs::write(&file, &index)?;
        assert!(check_folders(&batch, &seal).is_ok());
        fs::set_permissions(&leaf, fs::Permissions::from_mode(0o400))?;
        assert!(check_folders(&batch, &seal).is_err());
        Ok(())
    }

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
            let checked = check_folders(&batch, &seal)?;
            assert_eq!(
                checked.split_once(':').unwrap().1,
                check(&batch)?.split_once(':').unwrap().1
            );
            let parts: Vec<_> = checked.split(':').collect();
            assert_eq!(parts[0], seal);
            assert_eq!(parts[1], received.entries.to_string());
            assert_eq!(parts[2], "132");
            assert_eq!(parts[3], received.bytes.to_string());
            assert_eq!(parts[4], (received.bytes + 10).to_string());
            fs::write(batch.join("tree/f0"), b"xyz")?;
            assert!(check_folders(&batch, &seal).is_err());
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
            assert_eq!(check_with(root, n, &schedule(root)?)?, expected);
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
        assert!(bulk::read(&File::open(root.path())?, &mut vec![0; 64 * 1024])?.is_none());
        let result = check(root.path())?;
        assert_eq!(
            result.split(':').nth(2).unwrap().parse::<usize>().unwrap(),
            MAX_CHILDREN + 1
        );
        Ok(())
    }
}
