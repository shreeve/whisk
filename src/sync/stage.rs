//! Construct one addition in the caller's private, pinned staging directory.
//! The caller accounts for completed slots. Only discard a partial payload
//! after checking the private name against the open single-link file.
use super::scan::{self, Kind, Stamp};
use crate::job::Cancellation;
use filetime::{set_file_handle_times, FileTime};
use rustix::fs::{self, Mode, OFlags, SeekFrom};
use rustix::io::Errno;
use std::ffi::OsStr;
use std::fs::{File, Permissions};
use std::io::{self, Read, Write};
use std::ops::Range;
use std::os::fd::IntoRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

#[path = "metadata.rs"]
pub(super) mod metadata;

// Only for newly constructed files and finalized directories. Both values
// are checked against the review again after closing the descriptor.
pub(super) fn set_mode_time(file: &File, stamp: &Stamp) -> io::Result<()> {
    let (sec, ns) = stamp.mtime;
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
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

pub(super) fn with_close<T>(
    file: File,
    work: impl FnOnce(&File) -> io::Result<T>,
) -> io::Result<T> {
    let result = work(&file);
    // SAFETY: into_raw_fd transfers sole responsibility for closing this fd.
    // Never retry close: the descriptor number may already have been reused.
    if unsafe { libc::close(file.into_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    result
}

// Only for an exclusively created, private regular file. Keep the descriptor
// open until the name matches its final version. A replacement or extra alias
// must survive so the transaction's inventory check reports the discrepancy.
pub(super) fn with_private_file<T>(
    parent: &File,
    slot: &OsStr,
    file: File,
    work: impl FnOnce(&File) -> io::Result<T>,
) -> io::Result<T> {
    with_close(file, |file| {
        let result = work(file);
        // Cancellation, a broken stream, or storage exhaustion can leave
        // an incomplete payload. Require the same pinned single-link name.
        // Preserve a failed inspection as evidence even for our own file.
        if result.as_ref().is_err_and(|e| {
            matches!(
                e.kind(),
                io::ErrorKind::Interrupted
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::TimedOut
            ) || matches!(e.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT))
        }) {
            if let Ok(stat) = fs::fstat(file) {
                if let Ok(stamp) = scan::metadata(stat) {
                    let _ = remove_slot(parent, slot, &stamp);
                }
            }
        }
        result
    })
}

#[test]
fn exhausted_storage_discards_only_the_open_single_link_slot() -> io::Result<()> {
    use std::io::Write;
    for code in [libc::ENOSPC, libc::EDQUOT] {
        for change in ["none", "substitute", "alias"] {
            let temp = tempfile::tempdir()?;
            let dir = File::open(temp.path())?;
            let path = temp.path().join("slot");
            let other = temp.path().join("other");
            let file = File::options().write(true).create_new(true).open(&path)?;
            let result: io::Result<()> =
                with_private_file(&dir, OsStr::new("slot"), file, |mut fd| {
                    fd.write_all(b"partial")?;
                    match change {
                        "substitute" => {
                            std::fs::rename(&path, &other)?;
                            std::fs::write(&path, b"other")?;
                        }
                        "alias" => std::fs::hard_link(&path, &other)?,
                        _ => {}
                    }
                    Err(io::Error::from_raw_os_error(code))
                });
            assert_eq!(result.unwrap_err().raw_os_error(), Some(code));
            if change == "none" {
                assert!(!path.try_exists()?);
            } else {
                assert_eq!(std::fs::read(other)?, b"partial");
                assert_eq!(
                    std::fs::read(path)?,
                    if change == "alias" {
                        &b"partial"[..]
                    } else {
                        b"other"
                    }
                );
            }
        }
    }
    Ok(())
}

fn unsupported_seek(err: Errno) -> bool {
    // ENOTSUP and EOPNOTSUPP are distinct on Darwin and aliases on Linux.
    matches!(err, Errno::INVAL | Errno::NOTSUP | Errno::NOSYS) || err == Errno::OPNOTSUPP
}

// Some filesystems support only the implicit hole at EOF. A missing extent
// map is safe for a dense copy only if allocation covers the reviewed length.
fn first_hole(probe: rustix::io::Result<u64>, size: u64, allocated: u64) -> io::Result<u64> {
    let hole = match probe {
        Ok(offset) if offset <= size => offset,
        Ok(_) => return Err(io::Error::other("source exceeds reviewed size")),
        Err(e) if unsupported_seek(e) => size,
        Err(e) => return Err(e.into()),
    };
    if hole > allocated {
        return Err(unsupported("buffered staging would expand a sparse file"));
    }
    Ok(hole)
}

pub(super) fn layout(file: &File, size: u64, meta: &std::fs::Metadata) -> io::Result<(u64, u64)> {
    // APFS can report ENXIO for both extent seeks on a compressed file.
    // Its logical contents are readable in full, independent of st_blocks.
    #[cfg(target_os = "macos")]
    if std::os::macos::fs::MetadataExt::st_flags(meta) & libc::UF_COMPRESSED != 0 {
        return Ok((size, size));
    }
    let allocated = meta.blocks().saturating_mul(512);
    let hole = first_hole(fs::seek(file, SeekFrom::Hole(0)), size, allocated)?;
    Ok((hole, allocated))
}

// ENXIO means the hole continues through EOF. A concurrent truncation can
// give the same answer, so recheck the source length after the last extent.
pub(super) fn next_extent(file: &File, hole: u64, size: u64) -> io::Result<Option<Range<u64>>> {
    let start = match fs::seek(file, SeekFrom::Data(hole)) {
        Ok(start) if start > hole && start < size => start,
        Ok(_) => return Err(unsupported("inconsistent sparse file extents")),
        Err(Errno::NXIO) => return Ok(None),
        Err(e) if unsupported_seek(e) => return Err(unsupported("cannot locate sparse file data")),
        Err(e) => return Err(e.into()),
    };
    let end = fs::seek(file, SeekFrom::Hole(start))?;
    if end <= start || end > size {
        return Err(unsupported("inconsistent sparse file extents"));
    }
    Ok(Some(start..end))
}

fn copy_data(
    mut input: &File,
    mut output: &File,
    mut remaining: u64,
    buffer: &mut [u8],
    cancel: &Cancellation,
) -> io::Result<()> {
    while remaining > 0 {
        cancel.check()?;
        let n = remaining.min(buffer.len() as u64) as usize;
        input.read_exact(&mut buffer[..n])?;
        cancel.check()?;
        output.write_all(&buffer[..n])?;
        cancel.advance(n);
        remaining -= n as u64;
    }
    Ok(())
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
            use std::os::fd::AsRawFd;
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

fn copy_sparse(
    input: &File,
    output: &File,
    size: u64,
    first: u64,
    mut allocated: u64,
    buffer: &mut [u8],
    cancel: &Cancellation,
) -> io::Result<()> {
    // Refuse a non-sparse destination before extending a potentially huge file.
    let probe = size.min(64 * 1024);
    output.set_len(probe)?;
    if next_extent(output, 0, probe)?.is_some() {
        return Err(unsupported("destination cannot preserve sparse files"));
    }
    output.set_len(size)?;
    copy_data(input, output, first, buffer, cancel)?;
    allocated -= first;
    let mut hole = first;
    let mut holes = Holes::default();
    while hole < size {
        cancel.check()?;
        let Some(data) = next_extent(input, hole, size)? else {
            break;
        };
        holes.record(hole, data.start)?;
        let len = data.end - data.start;
        allocated = allocated
            .checked_sub(len)
            .ok_or_else(|| unsupported("sparse data exceeds source allocation"))?;
        fs::seek(input, SeekFrom::Start(data.start))?;
        fs::seek(output, SeekFrom::Start(data.start))?;
        copy_data(input, output, len, buffer, cancel)?;
        hole = data.end;
    }

    holes.record(hole, size)?;
    holes.finish(output, cancel)?;
    // Independently compare every finalized extent with the source.
    if fs::seek(output, SeekFrom::Hole(0))? != first {
        return Err(unsupported("staging changed a sparse file hole"));
    }
    hole = first;
    while hole < size {
        cancel.check()?;
        let data = next_extent(input, hole, size)?;
        if next_extent(output, hole, size)? != data {
            return Err(unsupported("staging changed a sparse file hole"));
        }
        let Some(data) = data else { break };
        hole = data.end;
    }
    if input.metadata()?.len() != size {
        return Err(io::Error::other("source length changed"));
    }
    Ok(())
}

fn buffered(
    mut input: &File,
    parent: &File,
    slot: &OsStr,
    expected: &Stamp,
    buffer: &mut [u8],
    cancel: &Cancellation,
    inspect: impl FnOnce(&File) -> io::Result<Stamp>,
) -> io::Result<Stamp> {
    if buffer.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty copy buffer",
        ));
    }
    cancel.check()?;
    let size = expected.size;
    let (hole, allocated) = if size == 0 {
        (0, 0)
    } else {
        let meta = input.metadata()?;
        if meta.len() != size {
            return Err(io::Error::other("source length changed"));
        }
        let layout = layout(input, size, &meta)?;
        fs::seek(input, SeekFrom::Start(0))?;
        layout
    };
    cancel.check()?;
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let output = fs::openat(parent, slot, flags, Mode::from_raw_mode(0o600))?;
    with_private_file(parent, slot, output.into(), |output| {
        if hole == size {
            copy_data(input, output, size, buffer, cancel)?;
            if input.read(&mut [0])? != 0 {
                return Err(io::Error::other("source exceeds reviewed size"));
            }
        } else {
            copy_sparse(input, output, size, hole, allocated, buffer, cancel)?;
        }
        cancel.check()?;
        metadata::apply(input, output)?;
        set_mode_time(output, expected)?;
        inspect(output)
    })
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
        return Err(io::Error::other("symbolic link changed during staging"));
    }
    Ok(file)
}

#[cfg(target_os = "linux")]
pub(super) fn check_link_attrs(parent: &File, name: &OsStr) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // O_PATH link fds do not support flistxattr. Only examine the literal
    // leaf below the pinned directory, without following the link.
    scan::check_name(name)?;
    let path = Path::new(&format!("/proc/self/fd/{}", parent.as_raw_fd())).join(name);
    if fs::llistxattr_query(path)? != 0 {
        return Err(unsupported("cannot stage Linux symbolic link attributes"));
    }
    Ok(())
}

/// Recreate the reviewed text byte for byte. Neither the source nor the
/// destination link is resolved, even for attribute updates.
pub(super) fn link(
    parent: &File,
    name: &OsStr,
    expected: &Stamp,
    stage: &File,
    slot: &OsStr,
) -> io::Result<Option<Stamp>> {
    if expected.kind != Kind::Link
        || expected.links != 1
        || expected.mode & 0o6000 != 0
        || Path::new(slot).file_name() != Some(slot)
    {
        return Err(io::Error::other("changed or unsupported symbolic link"));
    }
    if !scan::source_present(parent, name, expected)? {
        return Ok(None);
    }
    let target = expected
        .target
        .as_deref()
        .ok_or_else(|| io::Error::other("missing link text"))?;
    #[cfg(target_os = "macos")]
    let actual = {
        let input = open_link(parent, name, expected)?;
        fs::symlinkat(target, stage, slot)?;
        let stamp = scan::lookup(stage, slot)?;
        let output = open_link(stage, slot, &stamp)?;
        with_close(output, |output| {
            metadata::apply(&input, output)?;
            if stamp.mode != expected.mode {
                output.set_permissions(Permissions::from_mode(expected.mode))?;
            }
            let (sec, ns) = expected.mtime;
            set_file_handle_times(output, None, Some(FileTime::from_unix_time(sec, ns as u32)))
        })?;
        let live = scan::lookup(stage, slot)?;
        if (live.dev, live.ino) != (stamp.dev, stamp.ino) {
            return Err(io::Error::other("staged symbolic link changed"));
        }
        live
    };
    #[cfg(target_os = "linux")]
    let actual = {
        use rustix::fs::{AtFlags, Timestamps, UTIME_OMIT};
        check_link_attrs(parent, name)?;
        fs::symlinkat(target, stage, slot)?;
        check_link_attrs(stage, slot)?;
        let mut times = Timestamps {
            last_access: Default::default(),
            last_modification: Default::default(),
        };
        times.last_access.tv_nsec = UTIME_OMIT;
        times.last_modification.tv_sec = expected.mtime.0;
        times.last_modification.tv_nsec = expected.mtime.1 as _;
        fs::utimensat(stage, slot, &times, AtFlags::SYMLINK_NOFOLLOW)?;
        scan::lookup(stage, slot)?
    };
    if actual.kind != Kind::Link
        || actual.links != 1
        || actual.target != expected.target
        || actual.mtime != expected.mtime
        || actual.mode != expected.mode
    {
        return Err(io::Error::other("symbolic link failed stage verification"));
    }
    if !scan::source_present(parent, name, expected)? {
        remove_slot(stage, slot, &actual)?;
        return Ok(None);
    }
    Ok(Some(actual))
}

pub(super) fn remove_slot(dir: &File, slot: &OsStr, expected: &Stamp) -> io::Result<()> {
    let flags = match expected.kind {
        Kind::Dir => fs::AtFlags::REMOVEDIR,
        Kind::File | Kind::Link if expected.links == 1 => fs::AtFlags::empty(),
        _ => return Err(io::Error::other("unsupported private stage slot")),
    };
    if scan::lookup(dir, slot)? != *expected {
        return Err(io::Error::other("private stage changed"));
    }
    fs::unlinkat(dir, slot, flags)?;
    Ok(())
}

// Only for newly created additions. Displaced destination objects must never
// receive the staging ACL adjustment, even when they occupy a private slot.
pub(super) fn remove_new_slot(dir: &File, slot: &OsStr, expected: &Stamp) -> io::Result<()> {
    let result = remove_slot(dir, slot, expected);
    #[cfg(target_os = "macos")]
    if let Err(e) = result {
        return retry_protected_directory(dir, slot, expected, None, e, || {
            Ok(fs::unlinkat(dir, slot, fs::AtFlags::REMOVEDIR)?)
        });
    }
    result
}

pub(super) fn publish_new(
    transaction: &File,
    dir: &File,
    slot: &OsStr,
    expected: &Stamp,
    destination: &File,
    name: &OsStr,
) -> io::Result<()> {
    let publish = || {
        Ok(fs::renameat_with(
            dir,
            slot,
            destination,
            name,
            fs::RenameFlags::NOREPLACE,
        )?)
    };
    let result = publish();
    #[cfg(target_os = "macos")]
    if let Err(e) = result {
        return retry_protected_directory(dir, slot, expected, Some(transaction), e, publish);
    }
    #[cfg(target_os = "linux")]
    let _ = (transaction, expected);
    result
}

// macOS applies "everyone deny delete" to moves as well as removals. Only
// retry that exact protection on our pinned new directory. Restore it on the
// same descriptor immediately after rename, including on a lost name race.
#[cfg(target_os = "macos")]
fn retry_protected_directory(
    dir: &File,
    slot: &OsStr,
    expected: &Stamp,
    transaction: Option<&File>,
    error: io::Error,
    retry: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    use metadata::darwin::Acl;
    if expected.kind != Kind::Dir || error.kind() != io::ErrorKind::PermissionDenied {
        return Err(error);
    }
    let folder = scan::open_directory(dir, slot, (expected.dev, expected.ino))?;
    scan::check_dir(&folder, expected)?;
    let Some(acl) = Acl::read(&folder)? else {
        return Err(error);
    };
    let bytes = acl.bytes()?;
    if !Acl::is_delete_guard(&bytes)
        || (transaction.is_none() && super::tree::count_children(&folder)? != 0)
    {
        return Err(error);
    }
    // A crash in the rename/restore interval must prevent reconciliation
    // from accepting the directory based only on identity, mode, and mtime.
    let marker = format!("restore-delete-acl-{}", expected.ino);
    let marker = OsStr::new(&marker);
    let guard = if let Some(tx) = transaction {
        fs::mkdirat(tx, marker, Mode::from_raw_mode(0o700))?;
        Some((tx, scan::lookup(tx, marker)?))
    } else {
        None
    };
    if scan::lookup(dir, slot)? != *expected {
        return Err(io::Error::other("private directory changed"));
    }
    scan::check_dir(&folder, expected)?;
    Acl::install(None, &folder)?;
    let result = (|| {
        let live = scan::lookup(dir, slot)?;
        scan::check_dir(&folder, &live)?;
        if live
            != (Stamp {
                ctime: live.ctime,
                ..expected.clone()
            })
        {
            return Err(io::Error::other("private directory changed"));
        }
        retry()
    })();
    if result.is_err() || transaction.is_some() {
        Acl::install(Some(&acl), &folder)?;
        if Acl::read(&folder)?.map(|a| a.bytes()).transpose()? != Some(bytes) {
            return Err(io::Error::other("directory delete protection not restored"));
        }
    }
    if let Some((tx, stamp)) = guard {
        remove_slot(tx, marker, &stamp)?;
    }
    result
}

pub(super) fn regular(
    source_parent: &File,
    source_name: &OsStr,
    expected: &Stamp,
    stage_parent: &File,
    slot: &OsStr,
    buffer: &mut [u8],
    cancel: &Cancellation,
) -> io::Result<Option<Stamp>> {
    cancel.check()?;
    if Path::new(slot).file_name() != Some(slot) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid stage slot",
        ));
    }
    if expected.kind != Kind::File || expected.links == 0 || expected.mode & 0o6000 != 0 {
        return Err(unsupported("staging requires an unprivileged regular file"));
    }
    let source = match scan::open_regular(source_parent, source_name, expected) {
        Ok(source) => source,
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && !scan::source_present(source_parent, source_name, expected)? =>
        {
            return Ok(None)
        }
        Err(e) => return Err(e),
    };
    let staged = with_close(source, |input| {
        #[cfg(target_os = "macos")]
        metadata::safe_flags(input)?;
        let inspect = |output: &File| {
            let actual = scan::lookup(stage_parent, slot)?;
            if actual.links != 1
                || actual.size != expected.size
                || actual.mode != expected.mode
                || actual.mtime != expected.mtime
                || (actual.dev, actual.ino) == (expected.dev, expected.ino)
            {
                return Err(io::Error::other(
                    "staged file does not match source metadata",
                ));
            }
            scan::check_regular(stage_parent, slot, output, &actual)?;
            Ok(actual)
        };
        cancel.check()?;
        #[cfg(target_os = "macos")]
        let cloned =
            if expected.dev == stage_parent.metadata()?.dev() && metadata::can_clone(input)? {
                // Clone the selected descriptor. Only unsupported/cross-device
                // errors permit a second, independently exclusive creation.
                match fs::fclonefileat(input, stage_parent, slot, fs::CloneFlags::NOOWNERCOPY) {
                    Ok(()) => true,
                    Err(rustix::io::Errno::NOTSUP | rustix::io::Errno::XDEV) => false,
                    Err(err) => return Err(err.into()),
                }
            } else {
                false
            };
        #[cfg(target_os = "linux")]
        let cloned = false;
        let staged = if cloned {
            #[cfg(feature = "profile-sync")]
            crate::profile::count(&crate::profile::CLONES, 1);
            let stamp = scan::lookup(stage_parent, slot)?;
            if stamp.links != 1 || (stamp.dev, stamp.ino) == (expected.dev, expected.ino) {
                return Err(io::Error::other("unexpected cloned file identity"));
            }
            let output = scan::open_regular(stage_parent, slot, &stamp)?;
            with_private_file(stage_parent, slot, output, |output| {
                metadata::apply(input, output)?;
                if stamp.mode != expected.mode {
                    output.set_permissions(Permissions::from_mode(expected.mode))?;
                }
                let (sec, ns) = expected.mtime;
                let mtime = FileTime::from_unix_time(sec, ns as u32);
                if FileTime::from_last_modification_time(&output.metadata()?) != mtime {
                    set_file_handle_times(output, None, Some(mtime))?;
                }
                inspect(output)
            })?
        } else {
            buffered(input, stage_parent, slot, expected, buffer, cancel, inspect)?
        };
        // Unlinking an open file changes its link count and ctime. Check its
        // name before treating descriptor drift as a change to the payload.
        match scan::source_after_read(source_parent, source_name, input, expected) {
            Ok(true) => Ok(Some(staged)),
            Ok(false) => {
                remove_slot(stage_parent, slot, &staged)?;
                Ok(None)
            }
            Err(e) if scan::edit(&e, expected).is_some() => {
                remove_slot(stage_parent, slot, &staged)?;
                Err(e)
            }
            Err(e) => Err(e),
        }
    })?;
    let Some(staged) = staged else {
        return Ok(None);
    };
    if scan::lookup(stage_parent, slot)? != staged {
        return Err(io::Error::other("staged file changed at close"));
    }
    if let Err(stop) = cancel.check() {
        remove_slot(stage_parent, slot, &staged)?;
        return Err(stop);
    }
    Ok(Some(staged))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs as disk;
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;

    #[test]
    fn mode_and_nanosecond_time_survive_close() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = File::open(temp.path())?;
        for (name, mode) in [("file", 0o541), ("directory", 0o1751)] {
            let path = temp.path().join(name);
            let file = if name == "file" {
                File::create(path)?
            } else {
                disk::create_dir(&path)?;
                File::open(path)?
            };
            let mut wanted = scan::lookup(&root, OsStr::new(name))?;
            wanted.mtime = (1_700_000_000, 987_654_321);
            wanted.mode = mode;
            with_close(file, |fd| set_mode_time(fd, &wanted))?;
            let live = scan::lookup(&root, OsStr::new(name))?;
            assert_eq!((live.mode, live.mtime), (mode, wanted.mtime));
        }
        Ok(())
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn delete_guard_retry_restores_on_collision_and_refuses_other_acls() -> io::Result<()> {
        use metadata::darwin::Acl;
        let temp = tempfile::tempdir()?;
        let tx = File::open(temp.path())?;
        let slot = OsStr::new("private");
        let path = temp.path().join(slot);
        disk::create_dir(&path)?;
        disk::write(temp.path().join("occupied"), b"keep")?;
        let pinned = File::open(&path)?;
        for rule in ["everyone deny delete", "everyone deny delete,writeattr"] {
            assert!(std::process::Command::new("/bin/chmod")
                .args(["+a", rule])
                .arg(&path)
                .status()?
                .success());
            let acl = || Acl::read(&pinned)?.unwrap().bytes();
            let before = acl()?;
            let expected = scan::lookup(&tx, slot)?;
            let result = retry_protected_directory(
                &tx,
                slot,
                &expected,
                Some(&tx),
                io::ErrorKind::PermissionDenied.into(),
                || {
                    assert!(scan::lookup(&tx, OsStr::new("occupied")).is_ok());
                    Ok(fs::renameat_with(
                        &tx,
                        slot,
                        &tx,
                        "occupied",
                        fs::RenameFlags::NOREPLACE,
                    )?)
                },
            );
            let after = acl()?;
            Acl::install(None, &pinned)?;
            assert_eq!(after, before);
            assert_eq!(disk::read(temp.path().join("occupied"))?, b"keep");
            assert_eq!(disk::read_dir(temp.path())?.count(), 2);
            let kind = if rule == "everyone deny delete" {
                io::ErrorKind::AlreadyExists
            } else {
                io::ErrorKind::PermissionDenied
            };
            assert_eq!(result.unwrap_err().kind(), kind);
        }
        Ok(())
    }

    #[test]
    fn removes_only_matching_empty_directories_and_single_link_slots() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = File::open(temp.path())?;
        let slot = OsStr::new("0");
        let path = temp.path().join(slot);
        let remove = || remove_slot(&dir, slot, &scan::lookup(&dir, slot)?);
        disk::create_dir(&path)?;
        let mut stale = scan::lookup(&dir, slot)?;
        stale.mode ^= 0o100;
        assert!(remove_slot(&dir, slot, &stale).is_err());
        disk::write(path.join("child"), b"data")?;
        assert!(remove().is_err());
        assert_eq!(disk::read(path.join("child"))?, b"data");
        disk::remove_file(path.join("child"))?;
        remove()?;
        assert!(!path.try_exists()?);

        let target = temp.path().join("target");
        disk::write(&target, b"keep")?;
        disk::hard_link(&target, &path)?;
        assert!(remove().is_err());
        disk::remove_file(&path)?;
        symlink(&target, &path)?;
        remove()?;
        assert_eq!(disk::read(target)?, b"keep");
        let _socket = UnixListener::bind(&path)?;
        assert!(remove().is_err());
        assert!(path.try_exists()?);
        Ok(())
    }

    #[test]
    fn stages_exact_bytes_and_metadata_and_keeps_occupied_slots() -> io::Result<()> {
        let src = tempfile::tempdir()?;
        let dst = tempfile::tempdir()?;
        let parent = File::open(src.path())?;
        let stage = File::open(dst.path())?;
        let name = OsStr::new("source");
        let slot = OsStr::new("0");
        let path = src.path().join(name);
        let data = b"abc\0defgh";
        disk::write(&path, data)?;
        disk::set_permissions(&path, Permissions::from_mode(0o541))?;
        filetime::set_file_mtime(&path, FileTime::from_unix_time(1_700_000_000, 123_456_789))?;
        let expected = scan::lookup(&parent, name)?;
        let cancel = Cancellation::default();
        let stage_one =
            |slot| regular(&parent, name, &expected, &stage, slot, &mut [0; 2], &cancel);
        let stamp = stage_one(slot)?.expect("present source");
        assert_eq!(stamp, scan::lookup(&stage, slot)?);
        assert_eq!(stamp.mode, expected.mode);
        assert_eq!(stamp.mtime, expected.mtime);
        assert_eq!(stamp.links, 1);
        assert_eq!(disk::read(dst.path().join(slot))?, data);
        assert_eq!(
            stage_one(slot).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(scan::lookup(&stage, slot)?, stamp);
        symlink(&path, dst.path().join("link"))?;
        assert!(stage_one(OsStr::new("link")).is_err());
        assert_eq!(disk::read_link(dst.path().join("link"))?, path);
        assert_eq!(scan::lookup(&parent, name)?, expected);
        Ok(())
    }

    #[test]
    fn failed_stage_removes_only_the_open_private_file() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let dir = File::open(root.path())?;
        disk::write(root.path().join("input"), b"bytes")?;
        let name = OsStr::new("input");
        let slot = OsStr::new("0");
        let expected = scan::lookup(&dir, name)?;
        for swap in [false, true] {
            let input = scan::open_regular(&dir, name, &expected)?;
            let path = root.path().join(slot);
            let result = buffered(
                &input,
                &dir,
                slot,
                &expected,
                &mut [0; 5],
                &Cancellation::default(),
                |_| {
                    if swap {
                        disk::rename(&path, root.path().join("saved"))?;
                        disk::write(&path, b"unrelated")?;
                    }
                    Err(io::ErrorKind::Interrupted.into())
                },
            );
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
            if swap {
                assert_eq!(disk::read(&path)?, b"unrelated");
                assert_eq!(disk::read(root.path().join("saved"))?, b"bytes");
            } else {
                assert!(!path.try_exists()?);
            }
        }
        Ok(())
    }

    #[test]
    fn buffered_path_copies_short_chunks_and_empty_files() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = File::open(temp.path())?;
        let cancel = Cancellation::default();
        let copy = |name: &str, slot: &str| {
            let name = OsStr::new(name);
            let slot = OsStr::new(slot);
            let expected = scan::lookup(&dir, name)?;
            let input = scan::open_regular(&dir, name, &expected)?;
            buffered(&input, &dir, slot, &expected, &mut [0; 3], &cancel, |_| {
                scan::lookup(&dir, slot)
            })
        };
        for (name, slot, bytes) in [("a", "0", &b"1234567"[..]), ("b", "1", &b""[..])] {
            disk::write(temp.path().join(name), bytes)?;
            let expected = scan::lookup(&dir, OsStr::new(name))?;
            let stamp = copy(name, slot)?;
            assert_eq!(stamp.mode, expected.mode);
            assert_eq!(stamp.mtime, expected.mtime);
            assert_eq!(disk::read(temp.path().join(slot))?, bytes);
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn buffered_path_reproduces_resource_fork_and_restores_mtime() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let dir = File::open(root.path())?;
        let name = OsStr::new("source");
        let slot = OsStr::new("0");
        let path = root.path().join(name);
        disk::write(&path, b"data")?;
        let fork = vec![51; 512 * 1024 + 33];
        let key = "com.apple.ResourceFork";
        fs::setxattr(&path, key, &fork, fs::XattrFlags::empty())?;
        filetime::set_file_mtime(&path, FileTime::from_unix_time(1_700_000_000, 123_456_789))?;
        let expected = scan::lookup(&dir, name)?;
        let input = scan::open_regular(&dir, name, &expected)?;
        let staged = buffered(
            &input,
            &dir,
            slot,
            &expected,
            &mut [0; 64],
            &Cancellation::default(),
            |_| scan::lookup(&dir, slot),
        )?;
        assert_eq!(staged.mtime, expected.mtime);
        let dest = scan::open_regular(&dir, slot, &staged)?;
        let mut bytes = vec![0; fork.len()];
        assert_eq!(fs::fgetxattr(&dest, key, &mut bytes[..])?, fork.len());
        assert!(bytes == fork);
        Ok(())
    }

    #[test]
    fn dense_fallback_requires_full_allocation_and_propagates_io_errors() {
        for probe in [
            Ok(8192),
            Err(Errno::INVAL),
            Err(Errno::NOTSUP),
            Err(Errno::OPNOTSUPP),
            Err(Errno::NOSYS),
        ] {
            assert_eq!(first_hole(probe, 8192, 8192).unwrap(), 8192);
            for bytes in [0, 4096] {
                assert_eq!(
                    first_hole(probe, 8192, bytes).unwrap_err().kind(),
                    io::ErrorKind::Unsupported
                );
            }
        }
        assert_eq!(
            first_hole(Err(Errno::IO), 8192, 8192)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EIO)
        );
        assert!(first_hole(Ok(8193), 8192, 12288).is_err());
    }

    #[test]
    fn buffered_preserves_leading_interior_trailing_and_all_holes() -> io::Result<()> {
        use std::os::unix::fs::FileExt;

        // APFS can coalesce gaps below 33.554432 MB when the file is closed.
        const GAP: u64 = 40 << 20;
        const SIZE: u64 = 3 * GAP + 17;
        for offsets in [&[][..], &[GAP, 2 * GAP], &[0, SIZE - 7]] {
            let temp = tempfile::tempdir()?;
            let dir = File::open(temp.path())?;
            let name = OsStr::new("source");
            let slot = OsStr::new("0");
            let path = temp.path().join(name);
            let file = File::create(&path)?;
            file.set_len(SIZE)?;
            for &offset in offsets {
                file.write_all_at(b"abc\0xyz", offset)?;
            }
            drop(file);
            let expected = scan::lookup(&dir, name)?;
            let input = scan::open_regular(&dir, name, &expected)?;
            assert!(fs::seek(&input, SeekFrom::Hole(0))? < SIZE);
            let stamp = buffered(
                &input,
                &dir,
                slot,
                &expected,
                &mut [0; 97],
                &Cancellation::default(),
                |_| scan::lookup(&dir, slot),
            )?;
            assert_eq!(stamp.size, SIZE);
            assert_eq!(stamp.mode, expected.mode);
            assert_eq!(stamp.mtime, expected.mtime);
            let output = File::open(temp.path().join(slot))?;
            assert!(output.metadata()?.blocks() * 512 < SIZE);
            for offset in [0, GAP, GAP + GAP / 2, 2 * GAP, SIZE - 1] {
                for seek in [SeekFrom::Hole(offset), SeekFrom::Data(offset)] {
                    assert_eq!(fs::seek(&output, seek), fs::seek(&input, seek));
                }
                let mut actual = [0; 128];
                let mut original = [0; 128];
                output.read_exact_at(&mut actual, offset.min(SIZE - 128))?;
                input.read_exact_at(&mut original, offset.min(SIZE - 128))?;
                assert_eq!(actual, original);
            }
        }
        Ok(())
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn punched_gaps_survive_spill_and_close() -> io::Result<()> {
        use std::os::unix::fs::FileExt;

        let temp = tempfile::tempdir()?;
        let path = temp.path().join("fragmented");
        let file = File::create(&path)?;
        let mut holes = Holes::default();
        for i in 0..1025 {
            let start = i * 8192;
            holes.record(start, start + 4096)?;
            file.write_all_at(&[0x7b; 4096], start + 4096)?;
        }
        assert!(holes.ranges.as_ref().unwrap().is_rolled());
        assert!(holes.finish(&file, &Cancellation::default())?);
        drop(file);
        let file = File::open(path)?;
        for i in 0..1025 {
            let start = i * 8192;
            assert_eq!(fs::seek(&file, SeekFrom::Data(start))?, start + 4096);
            assert_eq!(fs::seek(&file, SeekFrom::Hole(start + 4096))?, start + 8192);
            let mut block = [0; 8192];
            file.read_exact_at(&mut block, start)?;
            assert_eq!(block[..4096], [0; 4096]);
            assert_eq!(block[4096..], [0x7b; 4096]);
        }
        Ok(())
    }

    #[test]
    fn buffered_never_accepts_holes_filled_at_close() -> io::Result<()> {
        use std::os::unix::fs::FileExt;

        let temp = tempfile::tempdir()?;
        let dir = File::open(temp.path())?;
        let name = OsStr::new("source");
        let slot = OsStr::new("0");
        let writer = File::create(temp.path().join(name))?;
        writer.set_len(4 << 20)?;
        writer.write_all_at(b"data", 1 << 20)?;
        let expected = scan::lookup(&dir, name)?;
        let input = scan::open_regular(&dir, name, &expected)?;
        let first = fs::seek(&input, SeekFrom::Data(0))?;
        buffered(
            &input,
            &dir,
            slot,
            &expected,
            &mut [0; 4096],
            &Cancellation::default(),
            |_| scan::lookup(&dir, slot),
        )?;
        let output = File::open(temp.path().join(slot))?;
        assert_eq!(fs::seek(&output, SeekFrom::Data(0))?, first);
        assert_eq!(
            fs::seek(&output, SeekFrom::Hole(first))?,
            fs::seek(&input, SeekFrom::Hole(first))?
        );
        assert_eq!(
            std::fs::read(temp.path().join(name))?,
            std::fs::read(temp.path().join(slot))?
        );
        Ok(())
    }

    #[test]
    fn buffered_rejects_sparse_length_drift_and_cancellation_before_creation() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = File::open(temp.path())?;
        let name = OsStr::new("source");
        let slot = OsStr::new("0");
        let cancel = Cancellation::default();
        let file = File::create(temp.path().join(name))?;
        file.set_len(1 << 20)?;
        let expected = scan::lookup(&dir, name)?;
        let input = scan::open_regular(&dir, name, &expected)?;
        let copy = || {
            buffered(&input, &dir, slot, &expected, &mut [0; 8], &cancel, |_| {
                panic!("unexpected inspection")
            })
        };
        for size in [expected.size - 1, expected.size + 1] {
            file.set_len(size)?;
            assert!(copy().is_err());
            assert!(!temp.path().join(slot).try_exists()?);
            // Drift after preflight also looks like a trailing hole to SEEK_DATA.
            let output = tempfile::tempfile()?;
            let err = copy_sparse(&input, &output, expected.size, 0, 0, &mut [0; 8], &cancel)
                .unwrap_err();
            assert_eq!(err.to_string(), "source length changed");
        }
        file.set_len(expected.size)?;
        cancel.cancel();
        assert_eq!(copy().unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(!temp.path().join(slot).try_exists()?);
        Ok(())
    }

    #[test]
    fn failed_inspection_leaves_the_slot_for_recovery() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = File::open(temp.path())?;
        let name = OsStr::new("source");
        disk::write(temp.path().join(name), b"data")?;
        let expected = scan::lookup(&dir, name)?;
        let input = scan::open_regular(&dir, name, &expected)?;
        let error = buffered(
            &input,
            &dir,
            OsStr::new("0"),
            &expected,
            &mut [0; 8],
            &Cancellation::default(),
            |_| Err(io::Error::other("inspection failed")),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "inspection failed");
        assert_eq!(disk::read(temp.path().join("0"))?, b"data");
        Ok(())
    }

    #[test]
    fn refuses_stale_unsafe_and_cancelled_inputs_before_creation() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = File::open(temp.path())?;
        let stage = tempfile::tempdir_in(temp.path())?;
        let parent = File::open(stage.path())?;
        let path = temp.path().join("file");
        disk::write(&path, b"one")?;
        let cancel = Cancellation::default();
        let run = |name: &str, slot: &str, stamp: &Stamp| {
            regular(
                &dir,
                OsStr::new(name),
                stamp,
                &parent,
                OsStr::new(slot),
                &mut [0; 8],
                &cancel,
            )
        };
        let stamp = scan::lookup(&dir, OsStr::new("file"))?;
        assert!(run("file", "../escape", &stamp).is_err());
        assert!(!temp.path().join("escape").try_exists()?);
        disk::write(&path, b"longer")?;
        assert!(run("file", "0", &stamp).is_err());
        symlink("file", temp.path().join("link"))?;
        let _socket = UnixListener::bind(temp.path().join("socket"))?;
        for name in ["link", "socket"] {
            let current = scan::lookup(&dir, OsStr::new(name))?;
            assert_eq!(
                run(name, "0", &current).unwrap_err().kind(),
                io::ErrorKind::Unsupported
            );
        }
        disk::write(temp.path().join("fresh"), b"data")?;
        let fresh = scan::lookup(&dir, OsStr::new("fresh"))?;
        let mut privileged = fresh.clone();
        privileged.mode |= 0o4000;
        assert_eq!(
            run("fresh", "0", &privileged).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        cancel.cancel();
        assert_eq!(
            run("fresh", "0", &fresh).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        assert!(disk::read_dir(stage.path())?.next().is_none());
        Ok(())
    }

    #[test]
    fn multi_link_input_gets_a_distinct_single_link_stage_with_user_attributes() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("source");
        disk::write(&path, b"payload")?;
        disk::hard_link(&path, temp.path().join("alias"))?;
        let file = File::open(&path)?;
        fs::fsetxattr(&file, "user.whisk", b"keep", fs::XattrFlags::empty())?;
        let dir = File::open(temp.path())?;
        let name = OsStr::new("alias");
        let expected = scan::lookup(&dir, name)?;
        assert_eq!(expected.links, 2);
        let slot = OsStr::new("0");
        let stage = regular(
            &dir,
            name,
            &expected,
            &dir,
            slot,
            &mut [0; 4],
            &Cancellation::default(),
        )?
        .unwrap();
        assert_eq!(stage.links, 1);
        assert_ne!(stage.ino, expected.ino);
        assert_eq!(scan::lookup(&dir, name)?, expected);
        let dest = scan::open_regular(&dir, slot, &stage)?;
        assert!(metadata::equivalent(&file, &dest)?);
        let mut buf = [0; 4];
        assert_eq!(fs::fgetxattr(&dest, "user.whisk", &mut buf[..])?, 4);
        assert_eq!(&buf, b"keep");
        assert_eq!(
            metadata::apply(&dest, &file).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        Ok(())
    }
}
