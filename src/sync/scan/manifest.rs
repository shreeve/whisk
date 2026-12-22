//! One bounded run of staged regular files. Each pass builds its own
//! expected versions and reads live attributes from a fresh directory fd.
use super::*;
use crate::sync::tree::Branch;

const MAX_FILES: usize = 4096;
const MAX_NAMES: usize = 262_144;
type Observe<'a> = dyn FnMut(&OsStr, Option<Stamp>) -> io::Result<()> + 'a;

// Fixed-width regular files only. Preserve every field used by Stamp equality.
// Symlinks and multiply linked files keep their individual checks.
#[derive(Debug, PartialEq)]
struct Entry {
    dev: u64,
    ino: u64,
    links: u64,
    size: u64,
    mtime: i64,
    ctime: i64,
    mtime_ns: u32,
    ctime_ns: u32,
    start: u32,
    len: u16,
    mode: u16,
}

impl Entry {
    fn new(start: u32, name: &OsStr, s: &Stamp) -> io::Result<Self> {
        if s.kind != Kind::File || s.target.is_some() {
            return Err(changed(name));
        }
        Ok(Self {
            dev: s.dev,
            ino: s.ino,
            links: s.links,
            size: s.size,
            mtime: s.mtime.0,
            ctime: s.ctime.0,
            mtime_ns: s.mtime.1.try_into().map_err(|_| changed(name))?,
            ctime_ns: s.ctime.1.try_into().map_err(|_| changed(name))?,
            start,
            len: name
                .as_bytes()
                .len()
                .try_into()
                .map_err(|_| changed(name))?,
            mode: s.mode.try_into().map_err(|_| changed(name))?,
        })
    }

    fn name<'a>(&self, names: &'a [u8]) -> &'a OsStr {
        let start = self.start as usize;
        OsStr::from_bytes(&names[start..start + usize::from(self.len)])
    }
}

#[derive(Default)]
pub(in crate::sync) struct Manifest {
    first: PathBuf,
    individual: bool,
    names: Vec<u8>,
    entries: Vec<Entry>,
    seen: Vec<u64>,
}

impl Manifest {
    // The caller checks a false result individually, including all entries
    // beyond the limit. Never rescan a directory for each page or link.
    pub(in crate::sync) fn defer(
        &mut self,
        branch: &Branch,
        path: &Path,
        stamp: &Stamp,
        cancel: &Cancellation,
    ) -> io::Result<bool> {
        if stamp.kind != Kind::File || stamp.links != 1 {
            if !self.entries.is_empty() {
                self.finish(branch, cancel)?;
                self.individual = true;
            }
            return Ok(false);
        }
        if self.first.parent() != path.parent() {
            self.finish(branch, cancel)?;
            self.first = path.to_owned();
            self.individual = false;
        }
        if self.individual {
            return Ok(false);
        }
        let name = path.file_name().ok_or_else(|| changed(path.as_os_str()))?;
        if self.entries.len() == MAX_FILES || self.names.len() + name.len() > MAX_NAMES {
            self.individual = true;
            self.finish(branch, cancel)?;
            return Ok(false);
        }
        self.push(name, stamp)?;
        Ok(true)
    }

    pub(in crate::sync) fn finish(
        &mut self,
        branch: &Branch,
        cancel: &Cancellation,
    ) -> io::Result<()> {
        self.finish_with(branch, cancel, |dir, mut add| {
            darwin::list(dir, cancel, false, &mut add)
        })
    }

    fn finish_with(
        &mut self,
        branch: &Branch,
        cancel: &Cancellation,
        list: impl FnOnce(&File, &mut Observe<'_>) -> io::Result<bool>,
    ) -> io::Result<()> {
        if self.entries.is_empty() {
            return Ok(());
        }
        cancel.check()?;
        if self.entries.len() < 64 || self.individual || !self.bulk(branch, cancel, list)? {
            for entry in &self.entries {
                cancel.check()?;
                let dir = branch.parent(&self.first)?;
                let name = entry.name(&self.names);
                if Entry::new(entry.start, name, &lookup(&dir, name)?)? != *entry {
                    return Err(changed(name));
                }
            }
        }
        self.names.clear();
        self.entries.clear();
        self.seen.clear();
        Ok(())
    }

    fn bulk(
        &mut self,
        branch: &Branch,
        cancel: &Cancellation,
        list: impl FnOnce(&File, &mut Observe<'_>) -> io::Result<bool>,
    ) -> io::Result<bool> {
        let (dir, before) = branch.open_chain(&self.first)?;
        let mut started = false;
        let supported = list(&dir, &mut |name, stamp| {
            started = true;
            cancel.check()?;
            check_name(name)?;
            // Directories, links, and withdrawn files can share this parent.
            // They have separate checks; sealing still checks the full count.
            if let Ok(i) = self.index(name) {
                let live = match stamp {
                    Some(s) => s,
                    None => lookup(&dir, name)?,
                };
                self.mark(i, name, &live)?;
            }
            Ok(())
        })?;
        cancel.check()?;
        if !supported && !started {
            return Ok(false);
        }
        if !supported || !self.complete() || branch.open_chain(&self.first)?.1 != before {
            return Err(changed(self.first.as_os_str()));
        }
        Ok(true)
    }

    fn push(&mut self, name: &OsStr, stamp: &Stamp) -> io::Result<()> {
        check_name(name)?;
        let n = self.entries.len();
        if n == MAX_FILES
            || self
                .entries
                .last()
                .is_some_and(|e| e.name(&self.names) >= name)
        {
            return Err(changed(name));
        }
        // MAX_FILES names of at most u16::MAX bytes fit in a 32-bit arena.
        let entry = Entry::new(self.names.len() as u32, name, stamp)?;
        self.names.extend_from_slice(name.as_bytes());
        self.entries.push(entry);
        if n % 64 == 0 {
            self.seen.push(0);
        }
        Ok(())
    }

    fn index(&self, name: &OsStr) -> Result<usize, usize> {
        self.entries
            .binary_search_by(|e| e.name(&self.names).cmp(name))
    }

    fn mark(&mut self, i: usize, name: &OsStr, stamp: &Stamp) -> io::Result<()> {
        let expected = &self.entries[i];
        let mask = 1 << (i % 64);
        if self.seen[i / 64] & mask != 0 || Entry::new(expected.start, name, stamp)? != *expected {
            return Err(changed(name));
        }
        self.seen[i / 64] |= mask;
        Ok(())
    }

    fn complete(&self) -> bool {
        self.seen
            .iter()
            .map(|w| w.count_ones() as usize)
            .sum::<usize>()
            == self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MTIME: (i64, i64) = (1_700_000_000, 123_456_789);

    #[test]
    fn private_runs_reject_missing_changed_or_detached_files() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut branch = Branch::new(&File::open(tmp.path())?, &["top".into()])?;
        let top = tmp.path().join("tree/top");
        std::fs::create_dir(&top)?;
        let dir = File::open(&top)?;
        branch
            .parents
            .remember(Path::new("top"), &metadata(fs::fstat(&dir)?)?)?;
        let cancel = Cancellation::default();
        for i in 0..129 {
            std::fs::write(top.join(format!("f{i:03}")), b"1234")?;
        }
        let collect = || -> io::Result<Manifest> {
            let mut run = Manifest::default();
            for i in 0..129 {
                let path = PathBuf::from(format!("top/f{i:03}"));
                let s = lookup(&dir, path.file_name().unwrap())?;
                assert!(run.defer(&branch, &path, &s, &cancel)?);
            }
            Ok(run)
        };
        let mut run = collect()?;
        run.finish(&branch, &cancel)?;
        assert!(run.entries.is_empty());
        collect()?.finish_with(&branch, &cancel, |_, _| Ok(false))?;
        let first = OsStr::new("f000");
        let stopped = Cancellation::default();
        let err = collect()?
            .finish_with(&branch, &stopped, |_, add| {
                add(first, None)?;
                stopped.cancel();
                add(OsStr::new("f001"), None)?;
                Ok(true)
            })
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        let err = collect()?
            .finish_with(&branch, &cancel, |_, add| {
                add(first, None)?;
                Err(io::ErrorKind::UnexpectedEof.into())
            })
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert!(collect()?
            .finish_with(&branch, &cancel, |_, add| {
                add(first, None)?;
                Ok(false)
            })
            .is_err());
        let mut run = collect()?;
        let old = tmp.path().join("old");
        std::fs::rename(&top, &old)?;
        std::os::unix::fs::symlink(&old, &top)?;
        assert!(run.finish(&branch, &cancel).is_err());
        std::fs::remove_file(&top)?;
        std::fs::rename(&old, &top)?;
        let mut run = collect()?;
        let file = top.join("f064");
        std::fs::hard_link(&file, tmp.path().join("alias"))?;
        assert!(run.finish(&branch, &cancel).is_err());
        std::fs::remove_file(tmp.path().join("alias"))?;
        let mut run = collect()?;
        std::fs::write(&file, b"changed")?;
        assert!(run.finish(&branch, &cancel).is_err());
        let mut run = collect()?;
        let mut fallback = collect()?;
        std::fs::remove_file(file)?;
        assert!(run.finish(&branch, &cancel).is_err());
        assert!(fallback
            .finish_with(&branch, &cancel, |_, _| Ok(false))
            .is_err());
        let mut run = Manifest::default();
        let stamp = lookup(&dir, first)?;
        assert!(run.defer(&branch, Path::new("top/f000"), &stamp, &cancel)?);
        std::fs::remove_file(top.join(first))?;
        std::os::unix::fs::symlink("absent", top.join("link"))?;
        let link = lookup(&dir, OsStr::new("link"))?;
        let err = run
            .defer(&branch, Path::new("top/link"), &link, &cancel)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        Ok(())
    }

    #[test]
    fn overflow_checks_pending_files_before_switching_to_individual_checks() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut branch = Branch::new(&File::open(tmp.path())?, &["top".into()])?;
        let top = tmp.path().join("tree/top");
        std::fs::create_dir(&top)?;
        let dir = File::open(&top)?;
        branch
            .parents
            .remember(Path::new("top"), &metadata(fs::fstat(&dir)?)?)?;
        let cancel = Cancellation::default();
        let mut run = Manifest::default();
        let mut changed_run = Manifest::default();
        for i in 0..=MAX_FILES {
            let name = format!("f{i:04}");
            let path = Path::new("top").join(&name);
            std::fs::write(top.join(&name), i.to_string())?;
            let stamp = lookup(&dir, OsStr::new(&name))?;
            assert_eq!(run.defer(&branch, &path, &stamp, &cancel)?, i < MAX_FILES);
            if i == MAX_FILES {
                std::fs::remove_file(top.join("f0000"))?;
                assert!(changed_run.defer(&branch, &path, &stamp, &cancel).is_err());
            } else {
                assert!(changed_run.defer(&branch, &path, &stamp, &cancel)?);
            }
        }
        assert!(run.entries.is_empty() && run.individual);
        Ok(())
    }

    impl Manifest {
        fn observe(&mut self, name: &OsStr, stamp: &Stamp) -> io::Result<()> {
            let i = self.index(name).map_err(|_| changed(name))?;
            self.mark(i, name, stamp)
        }

        fn check(&mut self, dir: &File, bulk: bool, cancel: &Cancellation) -> io::Result<()> {
            cancel.check()?;
            let before = metadata(fs::fstat(dir)?)?;
            self.seen.fill(0);
            if bulk {
                let packed = darwin::list(dir, cancel, false, &mut |name, stamp| {
                    cancel.check()?;
                    let live = match stamp {
                        Some(s) => s,
                        None => lookup(dir, name)?,
                    };
                    self.observe(name, &live)
                })?;
                if !packed {
                    return Err(io::ErrorKind::Unsupported.into());
                }
            } else {
                for item in fs::Dir::read_from(dir)? {
                    cancel.check()?;
                    let item = item?;
                    let bytes = item.file_name().to_bytes();
                    if !matches!(bytes, b"." | b"..") {
                        let name = OsStr::from_bytes(bytes);
                        self.observe(name, &lookup(dir, name)?)?;
                    }
                }
            }
            check_dir(dir, &before)?;
            if !self.complete() {
                return Err(io::Error::other("incomplete reference listing"));
            }
            Ok(())
        }
    }

    #[test]
    fn literal_inventory_is_exact() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = File::open(tmp.path())?;
        let mut manifest = Manifest::default();
        for i in 0..129 {
            let name = format!("f{i:03}");
            std::fs::write(tmp.path().join(&name), b"before")?;
            filetime::set_file_mtime(
                tmp.path().join(&name),
                filetime::FileTime::from_unix_time(MTIME.0, MTIME.1 as u32),
            )?;
            let name = OsStr::new(&name);
            manifest.push(name, &lookup(&dir, name)?)?;
        }
        let last = lookup(&dir, OsStr::new("f128"))?;
        manifest.observe(OsStr::new("f128"), &last)?;
        assert!(!manifest.complete());
        assert!(manifest.observe(OsStr::new("f128"), &last).is_err());
        for name in ["f12", "F128", "f128x", "f129"] {
            assert!(manifest.observe(OsStr::new(name), &last).is_err());
        }
        let check = |m: &mut Manifest, bulk| {
            m.check(&File::open(tmp.path())?, bulk, &Cancellation::default())
        };
        let cancel = Cancellation::default();
        cancel.cancel();
        for bulk in [true, false] {
            let error = manifest.check(&dir, bulk, &cancel).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted);
            check(&mut manifest, bulk)?;
        }
        let extra = tmp.path().join("extra");
        std::fs::write(&extra, b"unknown")?;
        for bulk in [true, false] {
            assert!(check(&mut manifest, bulk).is_err());
        }
        std::fs::remove_file(&extra)?;
        let file = File::options().write(true).open(tmp.path().join("f064"))?;
        use std::os::unix::fs::FileExt;
        file.write_all_at(b"after!", 0)?;
        for bulk in [true, false] {
            assert!(check(&mut manifest, bulk).is_err());
        }
        drop(file);
        let entry = &mut manifest.entries[64];
        let name = OsStr::new("f064");
        *entry = Entry::new(entry.start, name, &lookup(&dir, name)?)?;
        std::fs::remove_file(tmp.path().join("f128"))?;
        for bulk in [true, false] {
            assert!(check(&mut manifest, bulk).is_err());
        }
        Ok(())
    }

    #[test]
    fn packed_file_retains_the_complete_version() -> io::Result<()> {
        assert_eq!(std::mem::size_of::<Entry>(), 64);
        let temp = tempfile::NamedTempFile::new()?;
        let s = metadata(fs::fstat(&temp)?)?;
        let name = OsStr::new("item");
        let mut m = Manifest::default();
        m.push(name, &s)?;
        let mutations: [fn(&mut Stamp); 10] = [
            |s| s.dev ^= 1,
            |s| s.ino ^= 1,
            |s| s.links += 1,
            |s| s.size += 1,
            |s| s.mtime.0 -= 1,
            |s| s.ctime.0 -= 1,
            |s| s.mtime.1 ^= 1,
            |s| s.ctime.1 ^= 1,
            |s| s.mode ^= 1,
            |s| s.kind = Kind::Link,
        ];
        for change in mutations {
            let mut live = s.clone();
            change(&mut live);
            assert_ne!(s, live);
            assert!(m.observe(name, &live).is_err());
            assert!(!m.complete());
        }
        m.observe(name, &s)?;
        assert!(m.complete());
        Ok(())
    }

    #[cfg(feature = "profile-sync")]
    mod ceiling {
        use super::*;
        use crate::sync::stage;
        use std::io::Write;
        use std::os::unix::fs::MetadataExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Instant;
        const WIDTH: usize = 1_000;

        fn space(dir: &File, files: usize) -> io::Result<()> {
            let info = fs::fstatvfs(dir)?;
            let free = info.f_bavail.saturating_mul(info.f_frsize);
            if free < 20_000_000_000 + files as u64 * 10_000 {
                return Err(io::Error::other(
                    "insufficient free space for APFS reference",
                ));
            }
            Ok(())
        }

        fn path(base: &Path, group: usize) -> PathBuf {
            base.join(format!("p{:03}/g{}", group / 10, group % 10))
        }

        fn bytes(group: usize, i: usize) -> [u8; 6] {
            let n = (group * WIDTH + i) as u64;
            n.to_le_bytes()[..6].try_into().unwrap()
        }

        #[test]
        #[ignore = "disposable APFS reference, up to one million six-byte files"]
        fn directory_ceiling() -> io::Result<()> {
            let number = |key: &str, default| {
                std::env::var(key)
                    .map_or(default, |n| n.parse::<usize>().expect("expected a count"))
            };
            let groups = number("WHISK_GROUPS", 16);
            let workers = number("WHISK_WORKERS", 6);
            assert!((1..=1000).contains(&groups) && (1..=12).contains(&workers));
            let temp = tempfile::tempdir()?;
            let base = temp.path();
            let root = File::open(base)?;
            assert!(crate::sync::plan::precise_times(&root), "APFS required");
            space(&root, groups * WIDTH)?;
            let mut desired = metadata(fs::fstat(&root)?)?;
            desired.mode = 0o640;
            desired.mtime = MTIME;
            let next = AtomicUsize::new(0);
            let create = || -> io::Result<()> {
                let _guard = inhibit_hydration()?;
                loop {
                    let group = next.fetch_add(1, Ordering::Relaxed);
                    if group >= groups {
                        return Ok(());
                    }
                    space(&root, 0)?;
                    let folder = path(base, group);
                    std::fs::create_dir_all(&folder)?;
                    let dir = File::open(folder)?;
                    for i in 0..WIDTH {
                        let flags = OFlags::WRONLY
                            | OFlags::CREATE
                            | OFlags::EXCL
                            | OFlags::CLOEXEC
                            | OFlags::NOFOLLOW;
                        let fd = fs::openat(
                            &dir,
                            format!("f{i:03}"),
                            flags,
                            Mode::from_raw_mode(0o600),
                        )?;
                        stage::with_close(fd.into(), |mut file| {
                            file.write_all(&bytes(group, i))?;
                            stage::set_mode_time(file, &desired)?;
                            Ok(())
                        })?;
                    }
                }
            };
            let start = Instant::now();
            std::thread::scope(|scope| {
                let handles: Vec<_> = (0..workers).map(|_| scope.spawn(create)).collect();
                for handle in handles {
                    handle.join().unwrap()?;
                }
                Ok::<_, io::Error>(())
            })?;
            let created = start.elapsed();
            let cancel = Cancellation::default();
            let mut scans = [std::time::Duration::ZERO; 2];
            let mut inventory = std::time::Duration::ZERO;
            for group in 0..groups {
                let folder = path(base, group);
                let start = Instant::now();
                let mut manifest = Manifest::default();
                for i in 0..WIDTH {
                    let name = format!("f{i:03}");
                    let file = folder.join(&name);
                    let stat = std::fs::symlink_metadata(&file)?;
                    assert!(stat.is_file() && stat.nlink() == 1 && stat.len() == 6);
                    assert_eq!(stat.mode() & 0o7777, desired.mode);
                    assert_eq!((stat.mtime(), stat.mtime_nsec()), MTIME);
                    assert_eq!(std::fs::read(&file)?, bytes(group, i));
                    let stamp =
                        metadata(fs::statat(fs::CWD, &file, fs::AtFlags::SYMLINK_NOFOLLOW)?)?;
                    manifest.push(OsStr::new(&name), &stamp)?;
                }
                inventory += start.elapsed();
                for index in [group % 2, 1 - group % 2] {
                    let start = Instant::now();
                    manifest.check(&File::open(&folder)?, index == 1, &cancel)?;
                    scans[index] += start.elapsed();
                }
            }
            let start = Instant::now();
            temp.close()?;
            println!(
        "files={} workers={workers} create={created:?} inventory={inventory:?} individual={:?} packed={:?} remove={:?}",
        groups * WIDTH, scans[0], scans[1], start.elapsed()
    );
            Ok(())
        }
    }
}
