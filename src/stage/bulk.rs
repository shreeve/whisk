//! Darwin's packed getattrlistbulk records, without following symlinks.
//! Use only complete regular-file results. Directories need st_size and
//! symlink, special, or incomplete records go through symlink_metadata.
use super::{Child, Stamp};
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const COMMON: u32 = libc::ATTR_CMN_RETURNED_ATTRS
    | libc::ATTR_CMN_NAME
    | libc::ATTR_CMN_DEVID
    | libc::ATTR_CMN_OBJTYPE
    | libc::ATTR_CMN_MODTIME
    | libc::ATTR_CMN_CHGTIME
    | libc::ATTR_CMN_OWNERID
    | libc::ATTR_CMN_GRPID
    | libc::ATTR_CMN_ACCESSMASK
    | libc::ATTR_CMN_FILEID;
const FILE: u32 =
    libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE | libc::ATTR_FILE_DATALENGTH;

// Packed in attribute-bit order with 4-byte alignment even for 64-bit values.
fn word(row: &[u8], offset: usize) -> u32 {
    u32::from_ne_bytes(row[offset..offset + 4].try_into().unwrap())
}
fn wide(row: &[u8], offset: usize) -> u64 {
    u64::from_ne_bytes(row[offset..offset + 8].try_into().unwrap())
}

fn parse(row: &[u8]) -> Option<Child> {
    if row.len() < 92 || word(row, 4) != COMMON {
        return None;
    }
    // attrreference_t offset is relative to the reference itself.
    let start = 24 + word(row, 24) as usize;
    let bytes = row
        .get(start..start + word(row, 28) as usize)?
        .strip_suffix(&[0])?;
    if bytes.is_empty()
        || matches!(bytes, b"." | b"..")
        || bytes.contains(&0)
        || bytes.contains(&b'/')
    {
        return None;
    }
    let mode = word(row, 80);
    let directory = word(row, 36) == 2; // VDIR
    let stamp = (word(row, 36) == 1
        && mode & 0o170000 == 0o100000
        && word(row, 16) == FILE
        && start >= 112)
        .then(|| Stamp {
            dev: word(row, 32) as i32 as u64,
            ino: wide(row, 84),
            mode,
            uid: word(row, 72),
            gid: word(row, 76),
            mtime: wide(row, 40) as i64,
            mtime_nsec: wide(row, 48) as i64,
            ctime: wide(row, 56) as i64,
            ctime_nsec: wide(row, 64) as i64,
            nlink: word(row, 92) as u64,
            blocks: wide(row, 96) / 512,
            len: wide(row, 104),
        });
    Some(Child {
        name: OsString::from_vec(bytes.to_vec()),
        directory,
        stamp,
    })
}

pub(super) fn read(path: &Path, buf: &mut [u8]) -> io::Result<Option<Vec<Child>>> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    let mut attrs = libc::attrlist {
        bitmapcount: 5,
        reserved: 0,
        commonattr: COMMON,
        volattr: 0,
        dirattr: 0,
        fileattr: FILE,
        forkattr: 0,
    };
    let mut rows = Vec::new();
    loop {
        // SAFETY: both pointers refer to writable storage for this call.
        // The kernel receives the actual buffer length and owns neither pointer.
        let count = unsafe {
            libc::getattrlistbulk(
                dir.as_raw_fd(),
                std::ptr::addr_of_mut!(attrs).cast(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                0,
            )
        };
        if count == 0 {
            return Ok(Some(rows));
        }
        if count < 0 {
            let err = io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(libc::ENOTSUP | libc::EINVAL | libc::ENOSYS | libc::ERANGE) => Ok(None),
                _ => Err(err),
            };
        }
        // Bound speculative metadata for very wide directories.
        if rows.len() + count as usize > super::MAX_CHILDREN {
            return Ok(None);
        }
        let mut rest = &buf[..];
        for _ in 0..count {
            if rest.len() < 4 {
                return Ok(None);
            }
            let len = word(rest, 0) as usize;
            let Some(child) = rest.get(..len).and_then(parse) else {
                return Ok(None);
            };
            rows.push(child);
            rest = &rest[len..];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_attrs_match_lstat_across_buffers() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path();
        for n in 0..72 {
            std::fs::write(path.join(format!("payload {n}")), vec![3; n * 257])?;
        }
        std::fs::hard_link(path.join("payload 1"), path.join("alias"))?;
        let rows = read(path, &mut [0; 2048])?.expect("expected complete Darwin metadata");
        assert_eq!(rows.len(), 73);
        for child in rows {
            let original = super::super::stat(&path.join(&child.name))?;
            assert_eq!(child.stamp, Some(original));
        }
        Ok(())
    }

    #[test]
    fn invalid_fields_require_fallback() {
        let mut bytes = [0u8; 120];
        for (index, value) in [
            (4, COMMON),
            (16, FILE),
            (24, 88),
            (28, 2),
            (36, 1),
            (80, 0o100644),
        ] {
            bytes[index..index + 4].copy_from_slice(&value.to_ne_bytes());
        }
        bytes[112] = b'f';
        assert!(parse(&bytes).unwrap().stamp.is_some());
        for len in 0..114 {
            assert!(parse(&bytes[..len]).is_none());
        }
        bytes[16] = 0;
        assert!(parse(&bytes).unwrap().stamp.is_none());
        bytes[112] = b'/';
        assert!(parse(&bytes).is_none());
        bytes[24..28].copy_from_slice(&u32::MAX.to_ne_bytes());
        assert!(parse(&bytes).is_none());
    }
}
