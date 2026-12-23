//! The basic messages between two computers: fixed fields, paths, and failures.
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

const MAX_PATH: usize = 64 * 1024;

pub fn read<const N: usize>(r: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    r.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub fn expect(r: &mut impl Read, tag: &[u8; 4]) -> io::Result<()> {
    if read::<4>(r)? != *tag {
        return Err(io::Error::other("unexpected Whisk protocol message"));
    }
    Ok(())
}

pub fn path(w: &mut impl Write, name: &OsStr) -> io::Result<()> {
    let bytes = name.as_bytes();
    if bytes.len() > MAX_PATH {
        return Err(io::Error::other("path too long"));
    }
    w.write_all(&(bytes.len() as u32).to_be_bytes())?;
    w.write_all(bytes)
}

pub fn get_path(r: &mut impl Read) -> io::Result<PathBuf> {
    let len = u32::from_be_bytes(read(r)?) as usize;
    if len > MAX_PATH {
        return Err(io::Error::other("oversized path from peer"));
    }
    let mut bytes = vec![0; len];
    r.read_exact(&mut bytes)?;
    Ok(OsString::from_vec(bytes).into())
}

pub fn fail(w: &mut impl Write, err: &io::Error) -> io::Result<()> {
    w.write_all(b"FAIL")?;
    path(w, OsStr::new(&err.to_string()))?;
    w.flush()
}

/// Read the reason that follows FAIL.
pub fn failure(r: &mut impl Read) -> io::Result<io::Error> {
    let detail = get_path(r)?;
    Ok(io::Error::other(format!(
        "The other computer reported: {}",
        detail.display()
    )))
}
