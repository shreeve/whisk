//! New files and links under private names, their dates, and their details.
use super::scan::{self, Kind, Stamp};
use crate::job::Cancellation;
use filetime::{set_file_handle_times, FileTime};
use rustix::fs::{self, AtFlags, Mode, OFlags, SeekFrom};
use rustix::io::Errno;
use std::ffi::{OsStr, OsString};
use std::fs::{File, Permissions};
use std::io::{self, Read, Write};
use std::ops::Range;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
#[cfg(target_os = "linux")]
use std::path::Path;
use xxhash_rust::xxh3::Xxh3Default;

#[path = "metadata.rs"]
pub(super) mod metadata;

pub(super) fn set_mode_time(file: &File, stamp: &Stamp) -> io::Result<()> {
    let (sec, ns) = stamp.mtime;
    #[cfg(target_os = "macos")]
    {
        let mut attrs = libc::attrlist {
            bitmapcount: 5,
            reserved: 0,
            commonattr: libc::ATTR_CMN_MODTIME | libc::ATTR_CMN_ACCESSMASK,
            volattr: 0,
            dirattr: 0,
            fileattr: 0,
            forkattr: 0,
        };
        // Darwin attribute order: timespec followed by a 32-bit access mask.
        let mut values = [0u8; 20];
        values[..8].copy_from_slice(&sec.to_ne_bytes());
        values[8..16].copy_from_slice(&ns.to_ne_bytes());
        values[16..].copy_from_slice(&stamp.mode.to_ne_bytes());
        // SAFETY: both buffers are writable, valid for this call, and the
        // packed attribute byte count matches the requested native fields.
        let rc = unsafe {
            libc::fsetattrlist(
                file.as_raw_fd(),
                std::ptr::addr_of_mut!(attrs).cast(),
                values.as_mut_ptr().cast(),
                values.len(),
                0,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOTSUP) {
            return Err(err);
        }
    }
    set_file_handle_times(file, None, Some(FileTime::from_unix_time(sec, ns as u32)))?;
    file.set_permissions(Permissions::from_mode(stamp.mode))
}

fn unsupported(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message)
}

/// A private file beside its final name, removed unless it lands.
pub(super) struct Slot {
    pub(super) dir: File,
    pub(super) name: OsString,
    pub(super) file: File,
    pub(super) kept: bool,
}

impl Slot {
    pub(super) fn new(dir: File, name: OsString) -> io::Result<Self> {
        let flags =
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let file = fs::openat(&dir, &name, flags, Mode::from_raw_mode(0o600))?.into();
        Ok(Self {
            dir,
            name,
            file,
            kept: false,
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if !self.kept {
            discard(&self.dir, &self.name);
        }
    }
}

/// Remove a private item, including one that already has its access rules.
pub(super) fn discard(dir: &File, name: &OsStr) {
    let removed = fs::unlinkat(dir, name, AtFlags::empty());
    #[cfg(target_os = "macos")]
    if matches!(removed, Err(Errno::ACCESS | Errno::PERM)) {
        let _rules = Lifted::new(dir, name, false);
        let _ = fs::unlinkat(dir, name, AtFlags::empty());
    }
    let _ = removed;
}

/// Access rules taken off one file, because they also forbid renaming it.
#[cfg(target_os = "macos")]
pub(super) struct Lifted {
    file: File,
    rules: metadata::darwin::Acl,
}

#[cfg(target_os = "macos")]
impl Lifted {
    /// With `standard`, lift only the rule "everyone deny delete", and only
    /// from a file with this one name.
    pub(super) fn new(dir: &File, name: &OsStr, standard: bool) -> Option<Self> {
        use metadata::darwin::Acl;
        let file = scan::open_file(dir, name).ok()?;
        let rules = Acl::read(&file).ok()??;
        if standard
            && (file.metadata().ok()?.nlink() != 1 || !Acl::is_delete_guard(&rules.bytes().ok()?))
        {
            return None;
        }
        Acl::install(None, &file).ok()?;
        Some(Self { file, rules })
    }

    pub(super) fn restore(self) -> io::Result<()> {
        metadata::darwin::Acl::install(Some(&self.rules), &self.file)
    }
}

/// A new file did not read back as it was written.
#[derive(Debug)]
pub(super) struct Unverified;

impl std::fmt::Display for Unverified {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the new file does not match its original")
    }
}

impl std::error::Error for Unverified {}

/// The original lost its end while it was read. It is probably being written
/// again, so what was read may be no version of it at all.
#[derive(Debug)]
pub(super) struct Shorter;

impl std::fmt::Display for Shorter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::Skipped::SHORTER)
    }
}

impl std::error::Error for Shorter {}

pub(super) fn still_as_long(file: &File, size: u64) -> io::Result<()> {
    if size > 0 && file.metadata()?.len() < size {
        return Err(io::Error::other(Shorter));
    }
    Ok(())
}

/// What a new file should hold, for reading it back. Without Verify this
/// does nothing.
pub(super) struct Check {
    hash: Option<Box<Xxh3Default>>,
    end: u64,
}

impl Check {
    pub(super) fn new(verify: bool, file: &File) -> Self {
        #[cfg(target_os = "macos")]
        if verify {
            // Read from the disk later, not from memory.
            // SAFETY: a plain flag on a live descriptor.
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1) };
        }
        #[cfg(target_os = "linux")]
        let _ = file;
        Self {
            hash: verify.then(Box::default),
            end: 0,
        }
    }

    /// Note data as it is written. Anything passed over stays empty.
    pub(super) fn data(&mut self, at: u64, data: &[u8]) {
        if let Some(hash) = &mut self.hash {
            static EMPTY: [u8; 64 * 1024] = [0; 64 * 1024];
            while self.end < at {
                let n = (at - self.end).min(EMPTY.len() as u64);
                hash.update(&EMPTY[..n as usize]);
                self.end += n;
            }
            hash.update(data);
            self.end += data.len() as u64;
        }
    }

    /// Read the finished file back and compare.
    pub(super) fn confirm(mut self, file: &File, cancel: &Cancellation) -> io::Result<()> {
        if self.hash.is_none() {
            return Ok(());
        }
        fs::fsync(file)?;
        #[cfg(target_os = "linux")]
        // SAFETY: advice about a live descriptor.
        unsafe {
            libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
        }
        let size = file.metadata()?.len();
        self.data(size, &[]);
        let mut buffer = vec![0; super::apply::BUFFER.min(size as usize).max(1)];
        let read = |buf: &mut [u8], at| file.read_at(buf, at);
        let actual = super::compare::digest_with(&mut buffer, read, 0..size, cancel)?;
        if self.end != size || self.hash.unwrap().digest128() != actual {
            return Err(io::Error::other(Unverified));
        }
        Ok(())
    }
}

/// Less storage than data means empty ranges, unless macOS compressed the file.
pub(super) fn sparse(file: &File, size: u64) -> io::Result<bool> {
    let live = file.metadata()?;
    #[cfg(target_os = "macos")]
    if std::os::macos::fs::MetadataExt::st_flags(&live) & libc::UF_COMPRESSED != 0 {
        return Ok(false);
    }
    Ok(live.blocks().saturating_mul(512) < size)
}

/// The next range with data at or after `at`. It is empty after the last one.
/// Without `holes`, or if the volume cannot tell, everything counts as data.
pub(super) fn data_range(file: &File, at: u64, size: u64, holes: bool) -> Range<u64> {
    if !holes {
        return at..size;
    }
    match fs::seek(file, SeekFrom::Data(at)) {
        Err(Errno::NXIO) => size..size,
        Err(_) => at..size,
        Ok(start) => {
            let start = start.clamp(at, size);
            match fs::seek(file, SeekFrom::Hole(start)) {
                Ok(end) if end > start => start..end.min(size),
                _ => start..size,
            }
        }
    }
}

/// Create a symbolic link under a private name, with the details that
/// `apply` brings and the reviewed date.
pub(super) fn make_link(
    dir: &File,
    name: &OsStr,
    stamp: &Stamp,
    apply: impl FnOnce(Option<&File>) -> io::Result<()>,
) -> io::Result<()> {
    use fs::{Timestamps, UTIME_OMIT};
    let target = stamp.target.as_deref().ok_or(io::ErrorKind::InvalidData)?;
    if stamp.kind != Kind::Link || stamp.links != 1 || stamp.mode & 0o6000 != 0 {
        return Err(unsupported("unsupported symbolic link"));
    }
    fs::symlinkat(target, dir, name)?;
    let result = (|| -> io::Result<()> {
        let made = scan::lookup(dir, name)?;
        apply(metadata_file(dir, name, &made)?.as_ref())?;
        #[cfg(target_os = "macos")]
        if made.mode != stamp.mode {
            let mode = Mode::from_raw_mode(stamp.mode as u16);
            fs::chmodat(dir, name, mode, AtFlags::SYMLINK_NOFOLLOW)?;
        }
        let mut times = Timestamps {
            last_access: Default::default(),
            last_modification: Default::default(),
        };
        times.last_access.tv_nsec = UTIME_OMIT;
        times.last_modification.tv_sec = stamp.mtime.0;
        times.last_modification.tv_nsec = stamp.mtime.1 as _;
        // Some volumes keep only whole seconds, which is close enough.
        Ok(fs::utimensat(dir, name, &times, AtFlags::SYMLINK_NOFOLLOW)?)
    })();
    if result.is_err() {
        discard(dir, name);
    }
    result
}

/// Copy a local symbolic link to a private name.
pub(super) fn link(
    source: &File,
    name: &OsStr,
    stamp: &Stamp,
    dir: &File,
    temp: &OsStr,
) -> io::Result<()> {
    let input = metadata_file(source, name, stamp)?;
    make_link(dir, temp, stamp, |output| match (&input, output) {
        (Some(input), Some(output)) => metadata::apply(input, output),
        _ => Ok(()),
    })
}

/// Open an item for its tags and access rules. Linux links have none to read.
pub(super) fn metadata_file(dir: &File, name: &OsStr, stamp: &Stamp) -> io::Result<Option<File>> {
    let file = match stamp.kind {
        Kind::File => scan::open_regular(dir, name, stamp)?,
        Kind::Dir => scan::open_directory(dir, name, (stamp.dev, stamp.ino))?,
        #[cfg(target_os = "macos")]
        Kind::Link => open_link(dir, name, stamp)?,
        #[cfg(target_os = "linux")]
        Kind::Link => {
            check_link_attrs(dir, name)?;
            return Ok(None);
        }
        _ => return Err(unsupported("unsupported item")),
    };
    Ok(Some(file))
}

/// Change the details of an existing file. A read-only file needs write
/// access for its tags, so `work` must set the final mode.
pub(super) fn update<T>(file: &File, work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let mode = file.metadata()?.mode() & 0o7777;
    let closed = mode & 0o200 == 0;
    if closed {
        file.set_permissions(Permissions::from_mode(mode | 0o200))?;
    }
    let result = work();
    if closed && result.is_err() {
        let _ = file.set_permissions(Permissions::from_mode(mode));
    }
    result
}

// APFS can allocate short gaps during writeback. Record only gaps between
// the bytes actually written, never infer holes from zero-filled payloads.
// Keep 1,024 gaps in memory, then spill to an anonymous file.
#[derive(Default)]
pub(super) struct Holes {
    count: u64,
    #[cfg(target_os = "macos")]
    ranges: Option<Box<tempfile::SpooledTempFile>>,
}

impl Holes {
    pub(super) fn record(&mut self, start: u64, end: u64) -> io::Result<()> {
        if start < end {
            #[cfg(target_os = "macos")]
            {
                let ranges = self
                    .ranges
                    .get_or_insert_with(|| Box::new(tempfile::spooled_tempfile(1024 * 16)));
                ranges.write_all(&start.to_le_bytes())?;
                ranges.write_all(&end.to_le_bytes())?;
            }
            self.count += 1;
        }
        Ok(())
    }

    pub(super) fn finish(self, file: &File, cancel: &Cancellation) -> io::Result<bool> {
        if self.count == 0 {
            return Ok(false);
        }
        cancel.check()?;
        fs::fsync(file)?;
        #[cfg(target_os = "macos")]
        if let Some(mut ranges) = self.ranges {
            use std::io::Seek;
            ranges.rewind()?;
            let mut changed = false;
            for _ in 0..self.count {
                cancel.check()?;
                let mut bytes = [0; 8];
                ranges.read_exact(&mut bytes)?;
                let start = u64::from_le_bytes(bytes);
                ranges.read_exact(&mut bytes)?;
                let end = u64::from_le_bytes(bytes);
                match fs::seek(file, SeekFrom::Data(start)) {
                    Err(Errno::NXIO) => break,
                    Ok(pos) if pos >= end => continue,
                    Ok(_) => {}
                    Err(e) => return Err(e.into()),
                }
                let hole = libc::fpunchhole_t {
                    fp_flags: 0,
                    reserved: 0,
                    fp_offset: start.try_into().map_err(|_| io::ErrorKind::InvalidData)?,
                    fp_length: end
                        .checked_sub(start)
                        .and_then(|len| len.try_into().ok())
                        .ok_or(io::ErrorKind::InvalidData)?,
                };
                // SAFETY: the live private descriptor and initialized range
                // remain valid for the duration of this synchronous call.
                if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PUNCHHOLE, &hole) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                changed = true;
            }
            if changed {
                fs::fsync(file)?;
            }
        }
        Ok(true)
    }
}

#[cfg(target_os = "macos")]
pub(super) fn open_link(parent: &File, name: &OsStr, expected: &Stamp) -> io::Result<File> {
    scan::check_name(name)?;
    // O_SYMLINK opens the link itself. Combining it with O_NOFOLLOW would
    // reject links. O_EVTONLY avoids a data open even if the name changes.
    let flags = OFlags::SYMLINK
        | OFlags::CLOEXEC
        | OFlags::NONBLOCK
        | OFlags::from_bits_retain(libc::O_EVTONLY as _);
    let file = File::from(fs::openat(parent, name, flags, Mode::empty())?);
    let stat = file.metadata()?;
    if !stat.is_symlink()
        || stat.nlink() != 1
        || (stat.dev(), stat.ino()) != (expected.dev, expected.ino)
        || scan::lookup(parent, name)? != *expected
    {
        return Err(io::Error::other("symbolic link changed"));
    }
    Ok(file)
}

#[cfg(target_os = "linux")]
fn check_link_attrs(parent: &File, name: &OsStr) -> io::Result<()> {
    // O_PATH link fds do not support flistxattr. Only examine the literal
    // leaf below the pinned directory, without following the link.
    scan::check_name(name)?;
    let path = Path::new(&format!("/proc/self/fd/{}", parent.as_raw_fd())).join(name);
    if fs::llistxattr_query(path)? != 0 {
        return Err(unsupported("cannot copy Linux symbolic link attributes"));
    }
    Ok(())
}
