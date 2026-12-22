//! One metadata record on the existing ordered peer stream. All lengths are
//! big endian. A bounded metadata block precedes the raw resource fork; the
//! receiver never allocates a buffer proportional to the fork length.
use crate::job::Cancellation;
use crate::ssh::wire::read;
use crate::sync::stage::metadata;
#[cfg(target_os = "macos")]
use metadata::darwin::{self, Acl};
use rustix::fs;
use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;

const MAX_BLOCK: usize = 32 << 20;
const MAX_ATTRS: usize = 4096;
const MAX_ACL: usize = 44 + 128 * 24;
const HEADER: usize = 24;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid peer metadata record")
}

fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "unrepresentable peer metadata")
}

fn kind(stat: &Metadata, reviewed_links: Option<u64>) -> io::Result<u8> {
    if stat.nlink() == 0 || (stat.is_file() && reviewed_links.is_some_and(|n| stat.nlink() != n)) {
        return Err(unsupported());
    }
    if stat.is_file() {
        return Ok(1);
    }
    if stat.is_dir() {
        return Ok(2);
    }
    #[cfg(target_os = "macos")]
    if stat.is_symlink() && stat.nlink() == 1 {
        return Ok(3);
    }
    Err(unsupported())
}

#[derive(Default, PartialEq)]
struct Record {
    flags: u32,
    acl: Vec<u8>,
    fork: u32,
    attrs: BTreeMap<CString, Vec<u8>>,
}

impl Record {
    fn capture(file: &File, _stat: &Metadata) -> io::Result<Self> {
        let names = metadata::names(file)?;
        #[cfg(target_os = "macos")]
        let (names, mut record) = {
            use std::os::macos::fs::MetadataExt;
            let mut names = names;
            let flags = darwin::portable_flags(file, _stat.st_flags())?;
            let record = Self {
                flags,
                acl: Acl::read(file)?
                    .as_ref()
                    .map(Acl::bytes)
                    .transpose()?
                    .unwrap_or_default(),
                fork: darwin::fork_size(file, &mut names)?.unwrap_or(0) as u32,
                attrs: BTreeMap::new(),
            };
            (names, record)
        };
        #[cfg(target_os = "linux")]
        let mut record = Self::default();
        if names.len() > MAX_ATTRS || record.acl.len() > MAX_ACL {
            return Err(unsupported());
        }
        let mut total = 0;
        for name in names {
            let value = metadata::value(file, &name)?;
            total += name.as_bytes_with_nul().len() + 4 + value.len();
            if total > MAX_BLOCK {
                return Err(unsupported());
            }
            record.attrs.insert(name, value);
        }
        Ok(record)
    }

    fn write(&self, w: &mut impl Write, kind: u8) -> io::Result<()> {
        // The sorted name list fixes the order of values.
        let name_bytes: usize = self.attrs.keys().map(|n| n.as_bytes_with_nul().len()).sum();
        let value_bytes: usize = self.attrs.values().map(|v| 4 + v.len()).sum();
        let mut header = [0; HEADER];
        header[..4].copy_from_slice(b"MTA1");
        header[4] = kind;
        // Byte 5 is reserved and must remain zero. Provenance is host-local.
        header[6..8].copy_from_slice(&(self.acl.len() as u16).to_be_bytes());
        header[8..12].copy_from_slice(&self.flags.to_be_bytes());
        header[12..16].copy_from_slice(&self.fork.to_be_bytes());
        header[16..20].copy_from_slice(&(name_bytes as u32).to_be_bytes());
        header[20..].copy_from_slice(&(value_bytes as u32).to_be_bytes());
        w.write_all(&header)?;
        w.write_all(&self.acl)?;
        for name in self.attrs.keys() {
            w.write_all(name.as_bytes_with_nul())?;
        }
        for value in self.attrs.values() {
            w.write_all(&(value.len() as u32).to_be_bytes())?;
            w.write_all(value)?;
        }
        Ok(())
    }

    fn read(r: &mut impl Read, kind: u8) -> io::Result<Self> {
        let header = read::<HEADER>(r)?;
        if &header[..4] != b"MTA1" || header[4] != kind {
            return Err(invalid());
        }
        if header[5] != 0 {
            return Err(unsupported());
        }
        let mut fields = &header[6..];
        let acl_len = u16::from_be_bytes(read(&mut fields)?) as usize;
        let flags = u32::from_be_bytes(read(&mut fields)?);
        let fork = u32::from_be_bytes(read(&mut fields)?);
        let name_bytes = u32::from_be_bytes(read(&mut fields)?) as usize;
        let value_bytes = u32::from_be_bytes(read(&mut fields)?) as usize;
        if acl_len > MAX_ACL
            || name_bytes > metadata::MAX_NAMES
            || value_bytes > MAX_BLOCK - name_bytes
        {
            return Err(invalid());
        }
        #[cfg(target_os = "linux")]
        if flags != 0 || fork != 0 || acl_len != 0 {
            return Err(unsupported());
        }
        #[cfg(target_os = "macos")]
        darwin::check_flags(flags)?;
        let mut acl = vec![0; acl_len];
        r.read_exact(&mut acl)?;
        let mut raw = vec![0; name_bytes];
        r.read_exact(&mut raw)?;
        // Reject reserved names before the local name parser filters out
        // OS-managed attributes. A peer cannot supply them as ordinary data.
        if raw.iter().filter(|&&b| b == 0).count() > MAX_ATTRS
            || raw
                .split(|b| *b == 0)
                .any(|name| matches!(name, b"com.apple.provenance" | b"com.apple.ResourceFork"))
        {
            return Err(invalid());
        }
        let names = metadata::parse_names(&raw)?;
        if !names.iter().flat_map(|n| n.as_bytes_with_nul()).eq(&raw) {
            return Err(invalid());
        }
        let mut values = r.take(value_bytes as u64);
        let mut attrs = BTreeMap::new();
        for name in names {
            let size = u32::from_be_bytes(read(&mut values)?) as usize;
            if size > metadata::MAX_VALUE || size as u64 > values.limit() {
                return Err(invalid());
            }
            let mut bytes = vec![0; size];
            values.read_exact(&mut bytes)?;
            attrs.insert(name, bytes);
        }
        if values.limit() != 0 {
            return Err(invalid());
        }
        Ok(Self {
            flags,
            acl,
            fork,
            attrs,
        })
    }
}

/// The same canonical bytes as send for a known-plain regular file.
pub(super) fn plain_digest() -> u128 {
    static EMPTY: std::sync::OnceLock<u128> = std::sync::OnceLock::new();
    *EMPTY.get_or_init(|| {
        let mut bytes = Vec::with_capacity(HEADER + 4);
        Record::default().write(&mut bytes, 1).unwrap();
        bytes.extend_from_slice(b"MEND");
        xxhash_rust::xxh3::xxh3_128(&bytes)
    })
}

/// The caller checks the source stamp and sends the enclosing completion tag.
pub(in crate::sync) fn send(w: &mut impl Write, file: &File) -> io::Result<()> {
    let stat = file.metadata()?;
    let kind = kind(&stat, None)?;
    let record = Record::capture(file, &stat)?;
    record.write(w, kind)?;
    #[cfg(target_os = "macos")]
    {
        let size = record.fork as usize;
        let mut buf = vec![0; darwin::CHUNK.min(size)];
        for offset in (0..size).step_by(darwin::CHUNK) {
            let chunk = &mut buf[..darwin::CHUNK.min(size - offset)];
            darwin::read_chunk(file, offset, chunk)?;
            w.write_all(chunk)?;
        }
    }
    w.write_all(b"MEND")
}

// Pin the descriptor version before the first blocking request or reply.
pub(super) struct Destination<'a> {
    file: &'a File,
    before: Metadata,
    kind: u8,
}

impl<'a> Destination<'a> {
    pub(super) fn new(file: &'a File) -> io::Result<Self> {
        Self::reviewed(file, 1)
    }

    pub(super) fn reviewed(file: &'a File, links: u64) -> io::Result<Self> {
        let before = file.metadata()?;
        let kind = kind(&before, Some(links))?;
        Ok(Self { file, before, kind })
    }

    pub(super) fn check(&self) -> io::Result<()> {
        let version = |stat: &Metadata| {
            (
                stat.dev(),
                stat.ino(),
                stat.nlink(),
                stat.mode(),
                stat.size(),
                stat.mtime(),
                stat.mtime_nsec(),
                stat.ctime(),
                stat.ctime_nsec(),
                #[cfg(target_os = "macos")]
                std::os::macos::fs::MetadataExt::st_flags(stat),
            )
        };
        if version(&self.before) != version(&self.file.metadata()?) {
            return Err(io::Error::other("destination changed receiving metadata"));
        }
        Ok(())
    }
}

/// MEND terminates the record. Only the enclosing reply confirms the source
/// stayed valid. No part of the record may be installed before that check.
pub(super) fn receive_checked<R: Read>(
    r: &mut R,
    destination: Destination<'_>,
    cancel: &Cancellation,
    finish: impl FnOnce(&mut R) -> io::Result<()>,
) -> io::Result<()> {
    let incoming = Incoming::read(r, destination.kind)?;
    finish(r)?;
    incoming.apply(destination, cancel)
}

// Only complete records may leave the ordered reader. A resource fork
// remains spooled, independent of the regular file's payload size.
pub(super) struct Incoming {
    wanted: Record,
    kind: u8,
    #[cfg(target_os = "macos")]
    fork: tempfile::SpooledTempFile,
}

impl Incoming {
    pub(super) fn large(&self) -> bool {
        self.wanted.fork != 0
            || self.wanted.attrs.len() > 64
            || self.wanted.attrs.values().map(Vec::len).sum::<usize>() > 65_536
    }

    /// Access rules could hide a folder's contents from its owner.
    pub(super) fn guarded(&self) -> bool {
        !self.wanted.acl.is_empty()
    }

    pub(super) fn regular(r: &mut impl Read) -> io::Result<Self> {
        Self::read(r, 1)
    }

    pub(super) fn non_regular(r: &mut impl Read, kind: super::Kind) -> io::Result<Self> {
        match kind {
            super::Kind::Dir => Self::read(r, 2),
            #[cfg(target_os = "macos")]
            super::Kind::Link => Self::read(r, 3),
            _ => Err(unsupported()),
        }
    }

    fn read(r: &mut impl Read, kind: u8) -> io::Result<Self> {
        let wanted = Record::read(r, kind)?;
        #[cfg(target_os = "macos")]
        let fork = {
            use std::io::Seek;
            // Spill large forks to anonymous storage. A broken input stream
            // must not leave part of the new fork in a live destination.
            let mut spool = tempfile::spooled_tempfile(darwin::CHUNK);
            let size = u64::from(wanted.fork);
            if size != 0 && io::copy(&mut r.take(size), &mut spool)? != size {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            spool.rewind()?;
            spool
        };
        if read::<4>(r)? != *b"MEND" {
            return Err(invalid());
        }
        Ok(Self {
            wanted,
            kind,
            #[cfg(target_os = "macos")]
            fork,
        })
    }

    pub(super) fn apply(
        self,
        destination: Destination<'_>,
        cancel: &Cancellation,
    ) -> io::Result<()> {
        #[cfg(feature = "profile-sync")]
        let _timer = crate::profile::Timer::start(&crate::profile::METADATA_APPLY_NS);
        if self.kind != destination.kind {
            return Err(invalid());
        }
        cancel.check()?;
        let file = destination.file;
        let wanted = self.wanted;
        #[cfg(target_os = "macos")]
        let mut fork = self.fork;
        #[cfg(target_os = "macos")]
        let acl = if wanted.acl.is_empty() {
            None
        } else {
            Some(Acl::decode(&wanted.acl)?)
        };
        destination.check()?;
        let current = Record::capture(file, &destination.before)?;
        destination.check()?;
        cancel.check()?;
        // Fork records carry only a length. With no fork, equality covers all
        // portable values and there is no write to check a second time.
        if wanted.fork == 0 && current == wanted {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        {
            let size = wanted.fork as usize;
            let mut buf = vec![0; darwin::CHUNK.min(size)];
            let mut checked = vec![0; buf.len()];
            for offset in (0..size).step_by(darwin::CHUNK) {
                let n = darwin::CHUNK.min(size - offset);
                fork.read_exact(&mut buf[..n])?;
                if offset == 0 && current.fork > wanted.fork {
                    fs::fremovexattr(file, darwin::FORK)?;
                }
                darwin::write_chunk(file, offset, &buf[..n])?;
                darwin::read_chunk(file, offset, &mut checked[..n])?;
                if checked[..n] != buf[..n] {
                    return Err(unsupported());
                }
            }
        }
        for (name, value) in &wanted.attrs {
            if current.attrs.get(name) != Some(value) {
                fs::fsetxattr(file, name.as_c_str(), value, fs::XattrFlags::empty())?;
            }
        }
        for name in current.attrs.keys() {
            if !wanted.attrs.contains_key(name) {
                fs::fremovexattr(file, name.as_c_str())?;
            }
        }
        #[cfg(target_os = "macos")]
        {
            if wanted.fork == 0 && current.fork != 0 {
                fs::fremovexattr(file, darwin::FORK)?;
            }
            if wanted.flags != current.flags {
                darwin::set_flags(file, wanted.flags)?;
            }
            if wanted.acl != current.acl {
                Acl::install(acl.as_ref(), file)?;
            }
        }
        drop(current);
        if Record::capture(file, &file.metadata()?)? != wanted {
            return Err(unsupported());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs as disk;
    use tempfile::NamedTempFile;

    fn receive(r: &mut impl Read, file: &File) -> io::Result<()> {
        receive_checked(r, Destination::new(file)?, &Cancellation::default(), |_| {
            Ok(())
        })
    }

    fn encoded(file: &File) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        send(&mut bytes, file)?;
        Ok(bytes)
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn document_tracking_never_crosses_the_wire() -> io::Result<()> {
        use std::os::macos::fs::MetadataExt;
        let source = NamedTempFile::new()?;
        let dest = NamedTempFile::new()?;
        for file in [&source, &dest] {
            assert!(std::process::Command::new("/usr/bin/chflags")
                .arg(format!("{:o}", libc::UF_TRACKED))
                .arg(file.path())
                .status()?
                .success());
            assert_eq!(file.as_file().metadata()?.st_flags(), libc::UF_TRACKED);
        }
        darwin::set_flags(source.as_file(), libc::UF_HIDDEN)?;
        let mut bytes = encoded(source.as_file())?;
        assert_eq!(bytes[8..12], libc::UF_HIDDEN.to_be_bytes());
        receive(&mut bytes.as_slice(), dest.as_file())?;
        let expected = libc::UF_TRACKED | libc::UF_HIDDEN;
        assert_eq!(dest.as_file().metadata()?.st_flags(), expected);
        for flag in [
            libc::UF_TRACKED,
            libc::UF_COMPRESSED,
            libc::UF_IMMUTABLE,
            libc::UF_APPEND,
        ] {
            bytes[8..12].copy_from_slice(&flag.to_be_bytes());
            assert!(receive(&mut bytes.as_slice(), dest.as_file()).is_err());
            assert_eq!(dest.as_file().metadata()?.st_flags(), expected);
        }
        Ok(())
    }

    #[test]
    fn plain_digest_matches_streamed_empty_record() -> io::Result<()> {
        let file = NamedTempFile::new()?;
        let mut hash = xxhash_rust::xxh3::Xxh3Default::new();
        hash.update(&encoded(file.as_file())?);
        assert_eq!(plain_digest(), hash.digest128());
        Ok(())
    }

    fn get(file: &File, name: &str) -> io::Result<Vec<u8>> {
        let mut buf = vec![0; fs::fgetxattr_query(file, name)?.max(1)];
        let n = fs::fgetxattr(file, name, &mut buf[..])?;
        buf.truncate(n);
        Ok(buf)
    }

    #[test]
    fn two_records_preserve_order_boundaries_and_pinned_destination() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let source = NamedTempFile::new_in(root.path())?;
        let dest = NamedTempFile::new_in(root.path())?;
        let flags = fs::XattrFlags::empty();
        fs::fsetxattr(&source, "user.whisk", b"\0new\xff", flags)?;
        fs::fsetxattr(&source, "user.empty", b"", flags)?;
        fs::fsetxattr(&dest, "user.extra", b"remove", flags)?;
        let mut bytes = encoded(source.as_file())?;
        let first = bytes.len();
        fs::fremovexattr(&source, "user.empty")?;
        fs::fsetxattr(&source, "user.whisk", b"second", flags)?;
        send(&mut bytes, source.as_file())?;
        bytes.extend_from_slice(b"OKAY");
        let alias = root.path().join("moved");
        disk::rename(dest.path(), &alias)?;
        disk::write(dest.path(), b"replacement")?;
        let mut stream = bytes.as_slice();
        receive(&mut stream, dest.as_file())?;
        assert_eq!(stream.len(), bytes.len() - first);
        assert_eq!(get(dest.as_file(), "user.whisk")?, b"\0new\xff");
        assert!(get(dest.as_file(), "user.empty")?.is_empty());
        assert!(fs::getxattr_query(&alias, "user.extra").is_err());
        receive(&mut stream, dest.as_file())?;
        assert_eq!(stream, b"OKAY");
        assert_eq!(get(dest.as_file(), "user.whisk")?, b"second");
        assert_eq!(encoded(dest.as_file())?, encoded(source.as_file())?);
        assert!(fs::getxattr_query(dest.path(), "user.whisk").is_err());
        disk::remove_file(alias)?;
        Ok(())
    }

    #[test]
    fn truncation_wrong_kind_and_multi_link_destinations_never_change_attributes() -> io::Result<()>
    {
        let root = tempfile::tempdir()?;
        let src = NamedTempFile::new_in(root.path())?;
        let dst = NamedTempFile::new_in(root.path())?;
        fs::fsetxattr(&src, "user.key", b"new", fs::XattrFlags::empty())?;
        fs::fsetxattr(&dst, "user.key", b"old", fs::XattrFlags::empty())?;
        let bytes = encoded(src.as_file())?;
        for end in 0..bytes.len() {
            assert!(
                receive(&mut &bytes[..end], dst.as_file()).is_err(),
                "prefix {end}"
            );
        }
        assert!(receive(&mut bytes.as_slice(), &File::open(root.path())?).is_err());
        disk::hard_link(dst.path(), root.path().join("alias"))?;
        assert!(receive(&mut bytes.as_slice(), dst.as_file()).is_err());
        assert_eq!(get(dst.as_file(), "user.key")?, b"old");
        Ok(())
    }

    // Build records independently of the writer to check the wire layout.
    fn frame(names: &[u8], values: &[u8]) -> Vec<u8> {
        let mut data = b"MTA1\x01\0\0\0\0\0\0\0\0\0\0\0".to_vec();
        data.extend_from_slice(&(names.len() as u32).to_be_bytes());
        data.extend_from_slice(&(values.len() as u32).to_be_bytes());
        data.extend_from_slice(names);
        data.extend_from_slice(values);
        data.extend_from_slice(b"MEND");
        data
    }

    #[test]
    fn rejects_untrusted_lengths_names_flags_and_bad_end_markers() -> io::Result<()> {
        let file = NamedTempFile::new()?;
        let dest = file.as_file();
        let good = frame(b"user.test\0", b"\0\0\0\x01x");
        receive(&mut good.as_slice(), dest)?;
        assert_eq!(get(dest, "user.test")?, b"x");
        for index in [0, 5, 6, 8, 16, 20, 24 + 10, good.len() - 1] {
            let mut bad = good.clone();
            bad[index] = 255;
            assert!(receive(&mut bad.as_slice(), dest).is_err(), "byte {index}");
        }
        for bad in [
            frame(b"user.test\0", b"\0\0\0\0x"),
            frame(b"user.test\0", b"\0\0\0\x02x"),
            frame(b"user.test", &[0; 4]),
            frame(b"user.test\0user.test\0", &[0; 8]),
            frame(b"user.z\0user.a\0", &[0; 8]),
            frame(b"\0", &[0; 4]),
            frame(b"com.apple.ResourceFork\0", &[0; 4]),
            frame(b"com.apple.provenance\0", &[0; 4]),
            frame(b"com.apple.decmpfs\0", &[0; 4]),
            frame(b"com.apple.system.Security\0", &[0; 4]),
        ] {
            assert!(receive(&mut bad.as_slice(), dest).is_err());
        }
        assert_eq!(get(dest, "user.test")?, b"x");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_rejects_non_user_namespaces_and_darwin_sections() -> io::Result<()> {
        let dest = NamedTempFile::new()?;
        for name in [
            b"security.capability\0".as_slice(),
            b"system.posix_acl_access\0",
        ] {
            assert!(receive(&mut frame(name, &[0; 4]).as_slice(), dest.as_file()).is_err());
        }
        for index in [5, 7, 11, 15] {
            let mut bytes = frame(&[], &[]);
            bytes[index] = 1;
            assert_eq!(
                receive(&mut bytes.as_slice(), dest.as_file())
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::Unsupported
            );
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn host_provenance_is_excluded_but_quarantine_is_portable() -> io::Result<()> {
        let source = NamedTempFile::new()?;
        let dest = NamedTempFile::new()?;
        let other = NamedTempFile::new()?;
        // The same empty portable record regardless of the creating process.
        assert!(encoded(source.as_file())? == frame(&[], &[]));
        let marked = metadata::parse_names(b"com.apple.provenance\0com.apple.quarantine\0")?;
        let unmarked = metadata::parse_names(b"com.apple.quarantine\0")?;
        assert_eq!(marked, unmarked);
        assert!(metadata::parse_names(b"com.apple.provenance\0")?.is_empty());
        let key = "com.apple.quarantine";
        fs::fsetxattr(
            &source,
            key,
            b"0081;66000000;WhiskTest;",
            fs::XattrFlags::empty(),
        )?;
        let quarantine = get(source.as_file(), key)?;
        assert!(!metadata::equivalent(source.as_file(), dest.as_file())?);
        let bytes = encoded(source.as_file())?;
        assert_eq!(bytes[5], 0);
        assert!(!bytes
            .windows(b"com.apple.provenance".len())
            .any(|w| w == b"com.apple.provenance"));
        receive(&mut bytes.as_slice(), dest.as_file())?;
        metadata::apply(source.as_file(), other.as_file())?;
        for file in [dest.as_file(), other.as_file()] {
            assert_eq!(get(file, key)?, quarantine);
            assert!(metadata::equivalent(source.as_file(), file)?);
            assert!(encoded(file)? == bytes);
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn malformed_acl_and_embedded_provenance_are_rejected_before_writes() -> io::Result<()> {
        let dest = NamedTempFile::new()?;
        fs::fsetxattr(&dest, "user.keep", b"original", fs::XattrFlags::empty())?;
        let before = encoded(dest.as_file())?;
        let mut bytes = frame(&[], &[]);
        bytes[5] = 65;
        bytes.splice(24..24, [0x55; 64]);
        assert!(receive(&mut bytes.as_slice(), dest.as_file()).is_err());
        for count in [1, 129, u32::MAX] {
            let mut bytes = frame(&[], &[]);
            bytes[7] = 44;
            let mut acl = [0; 44];
            acl[..4].copy_from_slice(&0x012cc16d_u32.to_be_bytes());
            acl[36..40].copy_from_slice(&count.to_be_bytes());
            bytes.splice(24..24, acl);
            assert!(receive(&mut bytes.as_slice(), dest.as_file()).is_err());
        }
        assert_eq!(encoded(dest.as_file())?, before);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn fork_streams_in_chunks_and_truncation_keeps_the_old_fork() -> io::Result<()> {
        struct Sink(Vec<u8>);
        impl Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                assert!(bytes.len() <= darwin::CHUNK);
                self.0.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                panic!("unexpected metadata flush")
            }
        }
        let src = NamedTempFile::new()?;
        let dst = NamedTempFile::new()?;
        let fork = (0..900_001).map(|i| (i % 251) as u8).collect::<Vec<_>>();
        let flags = fs::XattrFlags::empty();
        fs::fsetxattr(&src, darwin::FORK, &fork, flags)?;
        fs::fsetxattr(&dst, darwin::FORK, b"old", flags)?;
        let mut out = Sink(Vec::new());
        send(&mut out, src.as_file())?;
        let bytes = out.0;
        for end in [bytes.len() / 2, bytes.len() - 1] {
            assert!(receive(&mut &bytes[..end], dst.as_file()).is_err());
            assert_eq!(get(dst.as_file(), darwin::FORK)?, b"old");
        }
        receive(&mut bytes.as_slice(), dst.as_file())?;
        assert!(get(dst.as_file(), darwin::FORK)? == fork);
        fs::fremovexattr(&src, darwin::FORK)?;
        fs::fsetxattr(&src, darwin::FORK, b"short", flags)?;
        receive(&mut encoded(src.as_file())?.as_slice(), dst.as_file())?;
        assert_eq!(get(dst.as_file(), darwin::FORK)?, b"short");
        fs::fremovexattr(&src, darwin::FORK)?;
        receive(&mut encoded(src.as_file())?.as_slice(), dst.as_file())?;
        assert_eq!(
            fs::fgetxattr_query(&dst, darwin::FORK),
            Err(rustix::io::Errno::NOATTR)
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn acl_flags_and_attributes_survive_files_directories_and_literal_links() -> io::Result<()> {
        use std::os::macos::fs::MetadataExt;
        use std::os::unix::fs::symlink;
        use std::process::Command;
        let root = tempfile::tempdir()?;
        let pin = File::open(root.path())?;
        for name in ["src", "dst"] {
            disk::create_dir(root.path().join(name))?;
            disk::write(root.path().join(format!("{name}-file")), b"data")?;
            symlink("missing", root.path().join(format!("{name}-link")))?;
        }
        for suffix in ["", "-file", "-link"] {
            let from = root.path().join(format!("src{suffix}"));
            let to = root.path().join(format!("dst{suffix}"));
            let rule = if suffix.is_empty() {
                "everyone allow readattr,file_inherit,directory_inherit"
            } else {
                "everyone allow readattr"
            };
            assert!(Command::new("/bin/chmod")
                .args(["-h", "+a", rule])
                .arg(&from)
                .status()?
                .success());
            assert!(Command::new("/usr/bin/chflags")
                .args(["-h", "hidden,nodump"])
                .arg(&from)
                .status()?
                .success());
            fs::lsetxattr(&from, "user.key", b"value", fs::XattrFlags::empty())?;
            let open = |path: &std::path::Path| -> io::Result<File> {
                let name = path.file_name().unwrap();
                if suffix == "-link" {
                    let stamp = crate::sync::scan::lookup(&pin, name)?;
                    crate::sync::stage::open_link(&pin, name, &stamp)
                } else {
                    File::open(path)
                }
            };
            let (src, dst) = (open(&from)?, open(&to)?);
            let clean = encoded(&dst)?;
            receive(&mut encoded(&src)?.as_slice(), &dst)?;
            assert_eq!(get(&dst, "user.key")?, b"value");
            assert_eq!(
                dst.metadata()?.st_flags(),
                libc::UF_NODUMP | libc::UF_HIDDEN
            );
            let acl = |path: &std::path::Path| -> io::Result<Vec<String>> {
                let out = Command::new("/bin/ls").arg("-lde").arg(path).output()?;
                assert!(out.status.success());
                Ok(String::from_utf8(out.stdout)
                    .unwrap()
                    .lines()
                    .skip(1)
                    .map(str::to_owned)
                    .collect())
            };
            assert_eq!(acl(&from)?.len(), 1);
            assert_eq!(acl(&from)?, acl(&to)?);
            receive(&mut clean.as_slice(), &dst)?;
            assert!(acl(&to)?.is_empty());
            assert_eq!(dst.metadata()?.st_flags(), 0);
        }
        Ok(())
    }
}
