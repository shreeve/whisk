//! Darwin-specific protections and packed, descriptor-relative enumeration.
use super::{Kind, Stamp, Tree};
use std::collections::HashMap;
use std::ffi::{c_void, OsStr};
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

// sys/resource.h. The policy also closes the race between checking SF_DATALESS
// and opening an object, including traversal into a placeholder directory.
const MATERIALIZE_DATALESS: i32 = 3;
const THREAD: i32 = 1;
const OFF: i32 = 1;
extern "C" {
    fn getiopolicy_np(kind: i32, scope: i32) -> i32;
    fn setiopolicy_np(kind: i32, scope: i32, policy: i32) -> i32;
}

pub(super) struct NoHydration(i32);

impl NoHydration {
    pub(super) fn enter() -> io::Result<Self> {
        // SAFETY: scalar-only syscalls; change only this worker's policy.
        unsafe {
            let old = getiopolicy_np(MATERIALIZE_DATALESS, THREAD);
            if old < 0 || setiopolicy_np(MATERIALIZE_DATALESS, THREAD, OFF) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(old))
        }
    }
}

impl Drop for NoHydration {
    fn drop(&mut self) {
        // SAFETY: restore the calling thread's saved policy.
        unsafe { setiopolicy_np(MATERIALIZE_DATALESS, THREAD, self.0) };
    }
}

pub(super) fn check_flags(flags: u32) -> io::Result<()> {
    const SF_DATALESS: u32 = 0x40000000;
    const SF_FIRMLINK: u32 = 0x00800000;
    if flags & (SF_DATALESS | SF_FIRMLINK) != 0 {
        return Err(io::Error::other(
            "dataless placeholder or firmlink in sync tree",
        ));
    }
    Ok(())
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

fn wide(row: &[u8], at: usize) -> u64 {
    u64::from_ne_bytes(row[at..at + 8].try_into().unwrap())
}

fn parse(row: &[u8]) -> io::Result<(&OsStr, Option<Stamp>)> {
    // length, five returned masks, optional error, then attrreference_t.
    let common = word(row, 4)?;
    let mut at = 24;
    if common & ERROR != 0 {
        let code = word(row, at)?;
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        at += 4;
    }
    if common & libc::ATTR_CMN_NAME == 0 || common & !(COMMON | ERROR) != 0 {
        return Err(malformed());
    }
    let start = at + word(row, at)? as usize;
    let end = start + word(row, at + 4)? as usize;
    let name = row
        .get(start..end)
        .and_then(|s| s.strip_suffix(&[0]))
        .ok_or_else(malformed)?;
    if start < at + 8
        || name.is_empty()
        || name.contains(&0)
        || name.contains(&b'/')
        || matches!(name, b"." | b"..")
    {
        return Err(malformed());
    }
    let name = OsStr::from_bytes(name);
    // The returned masks determine the layout. Missing attributes, directories
    // (st_size), links, and special files all use fstatat without following.
    if common & !ERROR != COMMON || word(row, 16)? != FILE {
        return Ok((name, None));
    }
    let fields = &row[at..start];
    if fields.len() < 76 {
        return Err(malformed());
    }
    let mode = word(fields, 48)?;
    if word(fields, 12)? != 1 || mode & 0o170000 != 0o100000 {
        return Ok((name, None));
    }
    check_flags(word(fields, 52)?)?;
    let item = Stamp {
        kind: Kind::File,
        dev: word(fields, 8)? as i32 as u64,
        ino: wide(fields, 56),
        links: word(fields, 64)? as u64,
        size: wide(fields, 68),
        mode: mode & 0o7777,
        mtime: (wide(fields, 16) as i64, wide(fields, 24) as i64),
        ctime: (wide(fields, 32) as i64, wide(fields, 40) as i64),
        target: None,
        digest: None,
    };
    Ok((name, Some(item)))
}

pub(super) fn list(
    dir: &File,
    buffer: &mut [u8],
    add: &mut impl FnMut(&OsStr, Option<Stamp>) -> io::Result<()>,
) -> io::Result<bool> {
    let mut attrs = libc::attrlist {
        bitmapcount: 5,
        reserved: 0,
        commonattr: COMMON | ERROR,
        volattr: 0,
        dirattr: 0,
        fileattr: FILE,
        forkattr: 0,
    };
    let mut started = false;
    loop {
        crate::check_cancelled()?;
        // SAFETY: writable attribute list and buffer, bounded by the supplied size.
        let count = unsafe {
            libc::getattrlistbulk(
                dir.as_raw_fd(),
                ptr::addr_of_mut!(attrs).cast(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                libc::FSOPT_NOFOLLOW.into(),
            )
        };
        if count == 0 {
            return Ok(true);
        }
        if count < 0 {
            let error = io::Error::last_os_error();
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
            let (name, item) = parse(row)?;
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

fn key(name: &OsStr) -> io::Result<Vec<u16>> {
    let text = name
        .to_str()
        .ok_or_else(|| io::Error::other("ambiguous non-UTF-8 Mac name"))?;
    if text.is_ascii() {
        return Ok(text
            .bytes()
            .map(|b| b.to_ascii_lowercase().into())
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
        CFStringFold(s, 1, ptr::null()); // case insensitive, locale independent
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

// Conservative, rejection-only check, including siblings in absent subtrees.
// Merge the ordered path sets and discard sibling keys when leaving each folder.
pub(super) fn aliases(a: &Tree, b: &Tree) -> io::Result<()> {
    let mut left = a.keys().peekable();
    let mut right = b.keys().peekable();
    let mut stack: Vec<(&Path, HashMap<_, _>)> = Vec::new();
    while let Some(path) = match (left.peek(), right.peek()) {
        (Some(x), Some(y)) if x == y => {
            right.next();
            left.next()
        }
        (Some(x), Some(y)) if x < y => left.next(),
        (_, Some(_)) => right.next(),
        _ => left.next(),
    } {
        crate::check_cancelled()?;
        let Some(parent) = path.parent() else {
            continue;
        };
        while stack
            .last()
            .is_some_and(|(dir, _)| !parent.starts_with(dir))
        {
            stack.pop();
        }
        if !matches!(stack.last(), Some((dir, _)) if *dir == parent) {
            stack.push((parent, HashMap::new()));
        }
        let names = &mut stack.last_mut().unwrap().1;
        if let Some(other) = names.insert(key(path.file_name().unwrap())?, path) {
            return Err(io::Error::other(format!(
                "sync name collision: {other:?} and {path:?}"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(parse(&row).unwrap().1.is_some());
        for n in 0..102 {
            assert!(parse(&row[..n]).is_err());
        }
        row[76..80].copy_from_slice(&0x40000000u32.to_ne_bytes());
        assert!(parse(&row).is_err());
        row[4..8].copy_from_slice(&(COMMON | ERROR).to_ne_bytes());
        row[24..28].copy_from_slice(&libc::EACCES.to_ne_bytes());
        assert_eq!(parse(&row).unwrap_err().raw_os_error(), Some(libc::EACCES));
    }
}
