//! Darwin thread policy, packed directory attributes, and filename comparison.
use super::{timestamp, Cancellation, Kind, Stamp};
use std::ffi::{c_void, OsStr};
use std::fs::File;
use std::io;
use std::marker::PhantomData;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::ptr;

// sys/resource.h. Disable materialization even if the file is evicted
// between checking SF_DATALESS and opening it.
const MATERIALIZE_DATALESS: i32 = 3;
const THREAD: i32 = 1;
const OFF: i32 = 1;
extern "C" {
    fn getiopolicy_np(kind: i32, scope: i32) -> i32;
    fn setiopolicy_np(kind: i32, scope: i32, policy: i32) -> i32;
}

// The guard must be dropped on the thread that changed the policy.
pub(super) struct NoHydration(i32, PhantomData<*mut ()>);

impl NoHydration {
    pub(super) fn enter() -> io::Result<Self> {
        // SAFETY: scalar-only syscalls affecting only this thread.
        unsafe {
            let old = getiopolicy_np(MATERIALIZE_DATALESS, THREAD);
            if old < 0 || setiopolicy_np(MATERIALIZE_DATALESS, THREAD, OFF) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(old, PhantomData))
        }
    }
}

impl Drop for NoHydration {
    fn drop(&mut self) {
        // SAFETY: restore this thread's saved policy.
        unsafe { setiopolicy_np(MATERIALIZE_DATALESS, THREAD, self.0) };
    }
}

/// Whether an item's contents are only in iCloud.
pub(super) fn is_evicted(flags: u32) -> io::Result<bool> {
    const SF_DATALESS: u32 = 0x40000000;
    const SF_FIRMLINK: u32 = 0x00800000;
    if flags & SF_FIRMLINK != 0 {
        return Err(io::Error::other("system folder link in the selection"));
    }
    Ok(flags & SF_DATALESS != 0)
}

const ERROR: u32 = 0x20000000; // ATTR_CMN_ERROR in sys/attr.h
const COMMON: u32 = libc::ATTR_CMN_RETURNED_ATTRS
    | libc::ATTR_CMN_NAME
    | libc::ATTR_CMN_DEVID
    | libc::ATTR_CMN_OBJTYPE
    | libc::ATTR_CMN_MODTIME
    | libc::ATTR_CMN_CHGTIME
    | libc::ATTR_CMN_ACCESSMASK
    | libc::ATTR_CMN_FLAGS
    | libc::ATTR_CMN_FILEID;
const FILE: u32 = libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_DATALENGTH;
const ACL: u32 = 0x0040_0000; // ATTR_CMN_EXTENDED_SECURITY, between flags and file ID
const EXT_FLAGS: u32 = 0x200; // ATTR_CMNEXT_EXT_FLAGS, sys/attr.h
const NO_XATTRS: u64 = 2; // EF_NO_XATTRS, sys/stat.h

/// Flags that a copy keeps, or that the disk manages by itself.
const CLONED: u32 = libc::UF_NODUMP | libc::UF_HIDDEN | libc::UF_TRACKED | libc::UF_COMPRESSED;

fn malformed() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid getattrlistbulk record")
}

fn word(row: &[u8], at: usize) -> io::Result<u32> {
    Ok(u32::from_ne_bytes(
        row.get(at..at + 4)
            .ok_or_else(malformed)?
            .try_into()
            .unwrap(),
    ))
}

/// One record: its name, and its stamp unless that takes a separate lookup.
fn parse(row: &[u8], acls: bool) -> io::Result<(&OsStr, Option<Stamp>)> {
    // Length, five returned masks, optional error, then attrreference_t.
    let common = word(row, 4)?;
    let mut at = 24;
    if common & ERROR != 0 {
        let code = word(row, at)?;
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        at += 4;
    }
    // Missing common fields shift every later offset. Fallback statat can
    // cross a boundary before we have checked the covered entry's flags.
    if common & !(ERROR | ACL) != COMMON
        || word(row, 8)? != 0
        || word(row, 12)? & !libc::ATTR_DIR_MOUNTSTATUS != 0
        || word(row, 16)? & !FILE != 0
        || word(row, 20)? & !EXT_FLAGS != 0
    {
        return Err(malformed());
    }
    let start = at + word(row, at)? as usize;
    let end = start + word(row, at + 4)? as usize;
    let name = row
        .get(start..end)
        .and_then(|s| s.strip_suffix(&[0]))
        .ok_or_else(malformed)?;
    if start < at + 8 || name.contains(&0) {
        return Err(malformed());
    }
    let name = OsStr::from_bytes(name);
    // Packed in attribute order, with only 4-byte alignment for 64-bit fields.
    // A permission list adds one more reference before the file ID.
    let mut moved = [0; 84];
    let mut fields = &row[at..start];
    let listed = common & ACL != 0;
    let acl = listed && word(fields, 60)? != 0;
    if listed {
        let rest = fields.get(64..).ok_or_else(malformed)?;
        let end = (56 + rest.len()).min(moved.len());
        moved[..56].copy_from_slice(&fields[..56]);
        moved[56..end].copy_from_slice(&rest[..end - 56]);
        fields = &moved[..end];
    }
    // Bulk attributes describe the firmlink or mount point itself. A later
    // statat can instead see the directory on the other side.
    let flags = word(fields, 52)?;
    let evicted = is_evicted(flags)?;
    let object_type = word(fields, 12)?;
    let wide = |i: usize| u64::from_ne_bytes(fields[i..i + 8].try_into().unwrap());
    if evicted && fields.len() >= 64 {
        // Never look any closer, which could start a download.
        let item = Stamp {
            kind: Kind::Evicted,
            dev: word(fields, 8)? as i32 as u64,
            ino: wide(56),
            links: 1,
            size: 0,
            mode: word(fields, 48)? & 0o7777,
            mtime: timestamp(wide(16) as i64, wide(24))?,
            ctime: timestamp(wide(32) as i64, wide(40))?,
            target: None,
            plain: false,
        };
        return Ok((name, Some(item)));
    }
    if word(row, 12)? != 0 {
        // Both mounted directories and automount triggers forbid lookup.
        if word(fields, 64)? != 0 {
            return Err(io::Error::other(format!(
                "mount boundary in sync tree: {name:?}"
            )));
        }
        return Ok((name, None));
    }
    if object_type == 2 {
        // VDIR
        return Err(io::Error::other(format!("unknown mount status: {name:?}")));
    }
    if word(row, 16)? != FILE {
        return Ok((name, None));
    }
    let extended = word(row, 20)? == EXT_FLAGS;
    if fields.len() < if extended { 84 } else { 76 } {
        return Err(malformed());
    }
    let mode = word(fields, 48)?;
    if object_type != 1 || mode & 0o170000 != 0o100000 {
        return Ok((name, None));
    }
    let size = wide(68);
    if size > i64::MAX as u64 {
        return Err(malformed());
    }
    let item = Stamp {
        kind: Kind::File,
        dev: word(fields, 8)? as i32 as u64,
        ino: wide(56),
        links: word(fields, 64)?.into(),
        size,
        mode: mode & 0o7777,
        mtime: timestamp(wide(16) as i64, wide(24))?,
        ctime: timestamp(wide(32) as i64, wide(40))?,
        target: None,
        plain: if acls {
            !acl && flags & !CLONED == 0
        } else {
            extended && flags & !libc::UF_TRACKED == 0 && wide(76) & NO_XATTRS != 0
        },
    };
    Ok((name, Some(item)))
}

/// Visit a folder's entries in bulk. False if the volume cannot list this way.
pub(super) fn list(
    dir: &File,
    cancel: &Cancellation,
    acls: bool,
    add: &mut impl FnMut(&OsStr, Option<Stamp>) -> io::Result<()>,
) -> io::Result<bool> {
    // Each listing thread walks one directory at a time. Reuse the packed
    // attribute buffer across siblings without sharing mutable memory.
    #[repr(align(8))]
    struct Buffer([u8; 64 * 1024]);
    thread_local! {
        static BUFFER: std::cell::RefCell<Box<Buffer>> =
            std::cell::RefCell::new(Box::new(Buffer([0; 64 * 1024])));
    }
    BUFFER.with_borrow_mut(|buf| read_entries(dir, cancel, acls, add, &mut buf.0))
}

fn read_entries(
    dir: &File,
    cancel: &Cancellation,
    acls: bool,
    add: &mut impl FnMut(&OsStr, Option<Stamp>) -> io::Result<()>,
    buffer: &mut [u8],
) -> io::Result<bool> {
    let mut attrs = libc::attrlist {
        bitmapcount: 5,
        reserved: 0,
        commonattr: COMMON | ERROR | if acls { ACL } else { 0 },
        volattr: 0,
        dirattr: libc::ATTR_DIR_MOUNTSTATUS,
        fileattr: FILE,
        forkattr: EXT_FLAGS,
    };
    let mut started = false;
    loop {
        cancel.check()?;
        // SAFETY: writable attribute list and buffer, bounded by the supplied size.
        let count = unsafe {
            libc::getattrlistbulk(
                dir.as_raw_fd(),
                ptr::addr_of_mut!(attrs).cast(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                0x20, // FSOPT_ATTR_CMN_EXTENDED; bulk always reports the link itself.
            )
        };
        if count == 0 {
            return Ok(true);
        }
        if count < 0 {
            let error = io::Error::last_os_error();
            // Fall back only if the filesystem rejected the very first call.
            if !started
                && matches!(
                    error.raw_os_error(),
                    Some(libc::ENOTSUP | libc::ENOSYS | libc::EINVAL | libc::ERANGE)
                )
            {
                return Ok(false);
            }
            return Err(error);
        }
        started = true;
        let mut tail = &buffer[..];
        for _ in 0..count {
            let len = word(tail, 0)? as usize;
            let row = tail.get(..len).ok_or_else(malformed)?;
            let (name, item) = parse(row, acls)?;
            add(name, item)?;
            tail = &tail[len..];
        }
    }
}

#[repr(C)]
struct Range {
    location: isize,
    length: isize,
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFStringCreateMutable(allocator: *const c_void, capacity: isize) -> *mut c_void;
    fn CFStringAppendCharacters(s: *mut c_void, chars: *const u16, length: isize);
    fn CFStringFold(s: *mut c_void, flags: usize, locale: *const c_void);
    fn CFStringNormalize(s: *mut c_void, form: isize);
    fn CFStringGetLength(s: *const c_void) -> isize;
    fn CFStringGetCharacters(s: *const c_void, range: Range, chars: *mut u16);
    fn CFRelease(s: *const c_void);
}

/// The form in which a disk compares names, with or without case.
pub(super) fn key(name: &OsStr, fold: bool) -> io::Result<Vec<u16>> {
    let text = name
        .to_str()
        .ok_or_else(|| io::Error::other("ambiguous non-UTF-8 Mac name"))?;
    if text.is_ascii() {
        return Ok(text
            .bytes()
            .map(|b| if fold { b.to_ascii_lowercase() } else { b }.into())
            .collect());
    }
    let mut chars: Vec<_> = text.encode_utf16().collect();
    // SAFETY: a private mutable string owns a copy of the UTF-16 input. Copy
    // out exactly its resulting length and release our sole reference.
    unsafe {
        let s = CFStringCreateMutable(ptr::null(), 0);
        if s.is_null() {
            return Err(io::Error::other("cannot allocate filename comparison key"));
        }
        CFStringAppendCharacters(s, chars.as_ptr(), chars.len() as isize);
        CFStringNormalize(s, 0); // canonical decomposition
        if fold {
            CFStringFold(s, 1, ptr::null()); // case insensitive, locale independent
        }
        CFStringNormalize(s, 0);
        let length = CFStringGetLength(s);
        chars.resize(length as usize, 0);
        CFStringGetCharacters(
            s,
            Range {
                location: 0,
                length,
            },
            chars.as_mut_ptr(),
        );
        CFRelease(s);
    }
    Ok(chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuse_automounts_and_incomplete_boundary_evidence() {
        let mut row = [0u8; 104];
        for (at, value) in [
            (4, COMMON),
            (12, libc::ATTR_DIR_MOUNTSTATUS),
            (24, 76),
            (28, 2),
            (36, 2),
        ] {
            row[at..at + 4].copy_from_slice(&value.to_ne_bytes());
        }
        row[100] = b'd';
        assert!(parse(&row, false).unwrap().1.is_none());
        for status in [1u32, 2, 3] {
            row[88..92].copy_from_slice(&status.to_ne_bytes());
            assert!(parse(&row, false).is_err(), "mount status {status}");
        }
        row[88..92].fill(0);
        row[12..16].fill(0);
        assert!(
            parse(&row, false).is_err(),
            "directory without mount status"
        );
        row[12..16].copy_from_slice(&libc::ATTR_DIR_MOUNTSTATUS.to_ne_bytes());
        row[4..8].copy_from_slice(&(COMMON & !libc::ATTR_CMN_FILEID).to_ne_bytes());
        row[80..84].copy_from_slice(&2u32.to_ne_bytes());
        assert!(parse(&row, false).is_err(), "trigger without file ID");
        row[80..84].fill(0);
        row[76..80].copy_from_slice(&0x00800000u32.to_ne_bytes());
        assert!(parse(&row, false).is_err(), "firmlink without file ID");
        row[4..8].copy_from_slice(&(COMMON & !libc::ATTR_CMN_MODTIME).to_ne_bytes());
        row[76..80].fill(0);
        row[60..64].copy_from_slice(&0x00800000u32.to_ne_bytes());
        assert!(parse(&row, false).is_err(), "firmlink without mtime");
    }

    #[test]
    fn packed_files_match_single_lookups() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        for i in 0..1024 {
            std::fs::write(temp.path().join(format!("item-{i}")), b"data")?;
        }
        let dir = File::open(temp.path())?;
        let mut hits = 0;
        let mut total = 0;
        let bulk = list(&dir, &Cancellation::default(), false, &mut |name, stamp| {
            total += 1;
            if let Some(stamp) = stamp {
                assert_eq!(stamp, super::super::lookup(&dir, name)?);
                hits += 1;
            }
            Ok(())
        })?;
        println!("packed hits={hits}/{total} bulk={bulk}");
        if bulk {
            assert_eq!(total, 1024);
        }
        Ok(())
    }

    #[test]
    fn plain_file_hint_requires_no_attributes_and_only_local_tracking() {
        let mut row = [0u8; 112];
        for (at, value) in [
            (4, COMMON),
            (16, FILE),
            (20, EXT_FLAGS),
            (24, 84),
            (28, 2),
            (36, 1),
            (72, 0o100600),
        ] {
            row[at..at + 4].copy_from_slice(&value.to_ne_bytes());
        }
        row[108] = b'x';
        let plain = |row: &[u8]| parse(row, false).unwrap().1.unwrap().plain;
        assert!(!plain(&row));
        row[100..108].copy_from_slice(&NO_XATTRS.to_ne_bytes());
        assert!(plain(&row));
        row[76..80].copy_from_slice(&libc::UF_TRACKED.to_ne_bytes());
        assert!(plain(&row));
        for flag in [
            libc::UF_HIDDEN,
            libc::UF_NODUMP,
            libc::UF_TRACKED | libc::UF_HIDDEN,
            libc::UF_IMMUTABLE,
            libc::UF_APPEND,
            libc::UF_COMPRESSED,
        ] {
            row[76..80].copy_from_slice(&flag.to_ne_bytes());
            assert!(!plain(&row));
        }
        row[76..80].fill(0);
        row[20..24].fill(0);
        assert!(!plain(&row));
        row[20..24].copy_from_slice(&EXT_FLAGS.to_ne_bytes());
        row[24..28].copy_from_slice(&80u32.to_ne_bytes());
        row[104] = b'x';
        assert!(parse(&row, false).is_err());
    }

    #[test]
    fn rejects_truncation_errors_and_placeholder_flags() {
        let mut row = [0u8; 104];
        for (at, value) in [
            (4, COMMON),
            (16, FILE),
            (24, 76),
            (28, 2),
            (36, 1),
            (72, 0o100600),
        ] {
            row[at..at + 4].copy_from_slice(&value.to_ne_bytes());
        }
        row[100] = b'a';
        assert!(parse(&row, false).unwrap().1.is_some());
        for n in 0..102 {
            assert!(parse(&row[..n], false).is_err());
        }
        row[76..80].copy_from_slice(&0x40000000u32.to_ne_bytes());
        let evicted = parse(&row, false).unwrap().1.unwrap();
        assert_eq!((evicted.kind, evicted.links), (Kind::Evicted, 1));
        row[16..20].fill(0);
        row[12..16].copy_from_slice(&libc::ATTR_DIR_MOUNTSTATUS.to_ne_bytes());
        row[76..80].copy_from_slice(&0x00800000u32.to_ne_bytes());
        assert!(parse(&row, false).is_err());
        row[76..80].fill(0);
        row[88..92].copy_from_slice(&libc::DIR_MNTSTATUS_MNTPOINT.to_ne_bytes());
        assert!(parse(&row, false).is_err());
        row[4..8].copy_from_slice(&(COMMON | ERROR).to_ne_bytes());
        row[24..28].copy_from_slice(&libc::EACCES.to_ne_bytes());
        assert_eq!(
            parse(&row, false).unwrap_err().raw_os_error(),
            Some(libc::EACCES)
        );
    }
}
