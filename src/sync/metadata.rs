//! Metadata other than mode and times. Only operate on pinned descriptors.
use super::unsupported;
use rustix::fs;
use std::collections::BTreeSet;
use std::ffi::{CStr, CString};
use std::fs::{File, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;

// Bound untrusted size queries per worker. Resource forks stream separately.
pub(in crate::sync) const MAX_NAMES: usize = 1 << 20;
pub(in crate::sync) const MAX_VALUE: usize = 16 << 20;

pub(in crate::sync) fn names(file: &File) -> io::Result<BTreeSet<CString>> {
    with_names(file, parse_names)
}

#[cfg(target_os = "macos")]
pub(super) fn can_clone(file: &File) -> io::Result<bool> {
    // fclonefileat clones extended attributes as a group. It cannot be
    // instructed to leave this one to the destination's security policy.
    with_names(file, |bytes| {
        Ok(!bytes
            .split(|b| *b == 0)
            .any(|name| name == b"com.apple.provenance"))
    })
}

fn with_names<T>(file: &File, inspect: impl FnOnce(&[u8]) -> io::Result<T>) -> io::Result<T> {
    #[cfg(feature = "profile-sync")]
    crate::profile::count(&crate::profile::METADATA_READS, 1);
    #[cfg(feature = "profile-sync")]
    let _timer = crate::profile::Timer::start(&crate::profile::METADATA_NS);
    let mut small = [0; 256];
    let mut large;
    let bytes = match fs::flistxattr(file, &mut small[..]) {
        Ok(n) => &small[..n],
        Err(rustix::io::Errno::RANGE) => {
            let n = fs::flistxattr_query(file)?;
            if n == 0 || n > MAX_NAMES {
                return Err(unsupported("invalid or oversized attribute list"));
            }
            large = vec![0; n];
            let used = fs::flistxattr(file, &mut large[..])?;
            &large[..used]
        }
        Err(e) => return Err(e.into()),
    };
    inspect(bytes)
}

pub(in crate::sync) fn parse_names(bytes: &[u8]) -> io::Result<BTreeSet<CString>> {
    let mut result = BTreeSet::new();
    if !bytes.is_empty() {
        let list = bytes
            .strip_suffix(&[0])
            .ok_or_else(|| io::Error::other("truncated attribute list"))?;
        for name in list.split(|b| *b == 0) {
            // Darwin manages provenance independently on each host. Never
            // read its value, compare it, or include it in a mutation set.
            #[cfg(target_os = "macos")]
            if name == b"com.apple.provenance" {
                continue;
            }
            // Linux also exposes capabilities, security labels, and POSIX
            // ACLs here. Never install them through a generic xattr writer.
            #[cfg(target_os = "linux")]
            if !name.starts_with(b"user.") {
                return Err(unsupported("unsupported Linux attribute namespace"));
            }
            #[cfg(target_os = "macos")]
            if matches!(name, b"com.apple.decmpfs" | b"com.apple.system.Security") {
                return Err(unsupported("unsupported system attribute"));
            }
            if name.is_empty() || name.len() > 255 || !result.insert(CString::new(name)?) {
                return Err(io::Error::other("invalid attribute list"));
            }
        }
    }
    Ok(result)
}

fn value_size(file: &File, name: &CStr) -> io::Result<usize> {
    let size = fs::fgetxattr_query(file, name)?;
    if size > MAX_VALUE {
        return Err(unsupported("oversized extended attribute"));
    }
    Ok(size)
}

pub(in crate::sync) fn value(file: &File, name: &CStr) -> io::Result<Vec<u8>> {
    let size = value_size(file, name)?;
    let mut bytes = vec![0; size.max(1)];
    if fs::fgetxattr(file, name, &mut bytes[..])? != size {
        return Err(io::Error::other("attribute size changed"));
    }
    bytes.truncate(size);
    Ok(bytes)
}

/// Compare portable attributes, ACLs, resource forks, and safe flags.
pub(in crate::sync) fn equivalent(left: &File, right: &File) -> io::Result<bool> {
    #[cfg(feature = "profile-sync")]
    let _timer = crate::profile::Timer::start(&crate::profile::METADATA_COMPARE_NS);
    reconcile(left, right, None)
}

/// Update only differing attributes. The caller restores mode and mtime
/// afterwards (writing a resource fork can change the modification time).
pub(in crate::sync) fn apply(source: &File, dest: &File) -> io::Result<()> {
    apply_reviewed(source, dest, 1)
}

/// Only the in-place writer can authorize a fully reviewed group. Private
/// stages and symbolic links always require exactly one name.
pub(in crate::sync) fn apply_reviewed(source: &File, dest: &File, links: u64) -> io::Result<()> {
    #[cfg(feature = "profile-sync")]
    let _timer = crate::profile::Timer::start(&crate::profile::METADATA_APPLY_NS);
    let stat = dest.metadata()?;
    let source_stat = source.metadata()?;
    if !(stat.is_dir() || stat.is_file() || stat.is_symlink())
        || source_stat.file_type() != stat.file_type()
    {
        return Err(unsupported(
            "unsupported or mismatched metadata descriptors",
        ));
    }
    if !stat.is_dir()
        && (stat.nlink() == 0 || stat.nlink() != if stat.is_file() { links } else { 1 })
    {
        return Err(unsupported(
            "refusing to change metadata through a hard link",
        ));
    }
    if !reconcile(source, dest, Some((&source_stat, &stat)))? && !equivalent(source, dest)? {
        return Err(unsupported("destination did not preserve source metadata"));
    }
    Ok(())
}

// Return whether the descriptors already matched. A changed destination
// always gets a fresh comparison, including any filesystem side effects.
fn reconcile(
    source: &File,
    dest: &File,
    checked: Option<(&Metadata, &Metadata)>,
) -> io::Result<bool> {
    let update = checked.is_some();
    let wanted = names(source)?;
    let current = names(dest)?;
    #[cfg(target_os = "macos")]
    let (wanted, current, special) = {
        let (mut wanted, mut current) = (wanted, current);
        let special = darwin::Special::read(source, dest, &mut wanted, &mut current, checked)?;
        (wanted, current, special)
    };
    let mut equal = wanted == current;
    if update {
        // Reject unsupported lengths before changing the destination.
        for (file, attrs) in [(source, &wanted), (dest, &current)] {
            for name in attrs {
                value_size(file, name)?;
            }
        }
    }
    for name in &wanted {
        let bytes = value(source, name)?;
        if !current.contains(name) || value(dest, name)? != bytes {
            if !update {
                return Ok(false);
            }
            fs::fsetxattr(dest, name.as_c_str(), &bytes, fs::XattrFlags::empty())?;
            equal = false;
        }
    }
    if update {
        for name in current.difference(&wanted) {
            fs::fremovexattr(dest, name.as_c_str())?;
        }
    }
    #[cfg(target_os = "macos")]
    {
        equal &= special.reconcile(source, dest, update)?;
    }
    Ok(equal)
}

#[cfg(target_os = "macos")]
pub(in crate::sync) use darwin::safe_flags;

#[cfg(target_os = "macos")]
pub(in crate::sync) mod darwin {
    use super::*;
    use libc::{c_int, c_void};
    use std::os::fd::AsRawFd;

    pub(in crate::sync) fn check_flags(flags: u32) -> io::Result<()> {
        let blocked = flags & !(libc::UF_NODUMP | libc::UF_HIDDEN);
        if blocked != 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported or protected BSD file flags 0x{blocked:08x}"),
            ));
        }
        Ok(())
    }

    // Local document IDs and transparent storage compression belong to the
    // filesystem. Exclude both from comparisons and outgoing metadata.
    const LOCAL_FLAGS: u32 = libc::UF_TRACKED | libc::UF_COMPRESSED;

    pub(in crate::sync) fn portable_flags(file: &File, raw: u32) -> io::Result<u32> {
        let flags = raw & !LOCAL_FLAGS;
        check_flags(flags).map_err(|error| match fs::getpath(file) {
            Ok(path) => io::Error::new(error.kind(), format!("{path:?}: {error}")),
            Err(_) => error,
        })?;
        Ok(flags)
    }

    pub(in crate::sync) fn safe_flags(file: &File) -> io::Result<u32> {
        portable_flags(file, fs::fstat(file)?.st_flags)
    }

    pub(in crate::sync) fn set_flags(file: &File, flags: u32) -> io::Result<()> {
        check_flags(flags)?;
        let raw = fs::fstat(file)?.st_flags;
        let wanted = flags | (raw & LOCAL_FLAGS);
        // SAFETY: descriptor is live; only portable flags may change.
        if portable_flags(file, raw)? != flags
            && unsafe { libc::fchflags(file.as_raw_fd(), wanted) } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    // Darwin sys/acl.h. Serialize the binary ACL, including UUIDs, entry
    // order, and inheritance bits, without a name-service round trip.
    const ACL_TYPE_EXTENDED: c_int = 0x100;
    extern "C" {
        fn acl_get_fd_np(fd: c_int, kind: c_int) -> *mut c_void;
        fn acl_set_fd_np(fd: c_int, acl: *mut c_void, kind: c_int) -> c_int;
        fn acl_init(count: c_int) -> *mut c_void;
        fn acl_size(acl: *mut c_void) -> isize;
        fn acl_copy_ext(buf: *mut c_void, acl: *mut c_void, size: isize) -> isize;
        fn acl_copy_int(buf: *const c_void) -> *mut c_void;
        fn acl_free(acl: *mut c_void) -> c_int;
    }

    pub(in crate::sync) struct Acl(*mut c_void);

    impl Drop for Acl {
        fn drop(&mut self) {
            // SAFETY: sole owner of a non-null Darwin ACL allocation.
            unsafe { acl_free(self.0) };
        }
    }

    impl Acl {
        pub(in crate::sync) fn read(file: &File) -> io::Result<Option<Self>> {
            // SAFETY: file stays open for the call; Acl takes ownership.
            let raw = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
            if raw.is_null() {
                let err = io::Error::last_os_error();
                // On an open fd Darwin reports an absent ACL as ENOENT.
                if err.raw_os_error() != Some(libc::ENOENT) {
                    return Err(err);
                }
                return Ok(None);
            }
            Ok(Some(Self(raw)))
        }

        pub(in crate::sync) fn bytes(&self) -> io::Result<Vec<u8>> {
            // SAFETY: self owns the ACL and the buffer spans its exported size.
            let size = unsafe { acl_size(self.0) };
            if size <= 0 {
                return Err(io::Error::last_os_error());
            }
            let mut bytes = vec![0; size as usize];
            if unsafe { acl_copy_ext(bytes.as_mut_ptr().cast(), self.0, size) } != size {
                return Err(io::Error::other("cannot export extended ACL"));
            }
            Ok(bytes)
        }

        // Darwin kauth_filesec, as in decode below. Accept only one explicit
        // ACE for the well-known Everyone GUID, without inheritance flags.
        pub(in crate::sync) fn is_delete_guard(bytes: &[u8]) -> bool {
            const EVERYONE: u128 = 0xabcdefab_cdef_abcd_efab_cdef0000000c;
            const DENY: u32 = 2;
            const DELETE: u32 = 1 << 4;
            bytes.len() == 68
                && bytes[36..40] == 1u32.to_be_bytes()
                && bytes[40..44] == [0; 4]
                && bytes[44..60] == EVERYONE.to_be_bytes()
                && bytes[60..64] == DENY.to_be_bytes()
                && bytes[64..68] == DELETE.to_be_bytes()
        }

        pub(in crate::sync) fn decode(bytes: &[u8]) -> io::Result<Self> {
            // acl_copy_int takes no length. Validate Darwin's big-endian
            // kauth_filesec layout (sys/kauth.h) before passing it to libc.
            // The owner and group fields are not part of an extended ACL.
            const HEADER: usize = 44;
            const ENTRY: usize = 24;
            const MAX_ENTRIES: usize = 128;
            if bytes.len() < HEADER
                || bytes[..4] != 0x012cc16d_u32.to_be_bytes()
                || bytes[4..36] != [0; 32]
            {
                return Err(unsupported("invalid extended ACL header"));
            }
            let count = u32::from_be_bytes(bytes[36..40].try_into().unwrap()) as usize;
            if count > MAX_ENTRIES || bytes.len() != HEADER + count * ENTRY {
                return Err(unsupported("invalid extended ACL size"));
            }
            for entry in bytes[HEADER..].chunks_exact(ENTRY) {
                let flags = u32::from_be_bytes(entry[16..20].try_into().unwrap());
                if !matches!(flags & 0xf, 1 | 2) || flags & !0x1ff != 0 {
                    return Err(unsupported("unsupported extended ACL entry"));
                }
            }
            #[repr(align(4))]
            struct External([u8; HEADER + MAX_ENTRIES * ENTRY]);
            let mut storage = External([0; HEADER + MAX_ENTRIES * ENTRY]);
            storage.0[..bytes.len()].copy_from_slice(bytes);
            // SAFETY: aligned, initialized storage includes the full header
            // and all declared entries. The result is a separate allocation.
            let raw = unsafe { acl_copy_int(storage.0.as_ptr().cast()) };
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let acl = Self(raw);
            if acl.bytes()? != bytes {
                return Err(unsupported("extended ACL did not round-trip"));
            }
            Ok(acl)
        }

        pub(in crate::sync) fn install(acl: Option<&Self>, dest: &File) -> io::Result<()> {
            let empty;
            let acl = match acl {
                Some(a) => a,
                None => {
                    // SAFETY: Darwin accepts an empty ACL to clear inheritance.
                    let raw = unsafe { acl_init(0) };
                    if raw.is_null() {
                        return Err(io::Error::last_os_error());
                    }
                    empty = Self(raw);
                    &empty
                }
            };
            // SAFETY: both the ACL and descriptor remain live for this call.
            if unsafe { acl_set_fd_np(dest.as_raw_fd(), acl.0, ACL_TYPE_EXTENDED) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }

    pub(in crate::sync) const FORK: &str = "com.apple.ResourceFork";
    const FORK_KEY: &[u8] = b"com.apple.ResourceFork\0";
    pub(in crate::sync) const CHUNK: usize = 256 * 1024;

    pub(in crate::sync) fn fork_size(
        file: &File,
        names: &mut BTreeSet<CString>,
    ) -> io::Result<Option<usize>> {
        if !names.remove(CStr::from_bytes_with_nul(FORK_KEY).unwrap()) {
            return Ok(None);
        }
        let size = fs::fgetxattr_query(file, FORK)?;
        if size == 0 || size > u32::MAX as usize {
            return Err(unsupported(
                "resource fork exceeds Darwin offset range or is empty",
            ));
        }
        Ok(Some(size))
    }

    pub(in crate::sync) fn read_chunk(
        file: &File,
        offset: usize,
        buf: &mut [u8],
    ) -> io::Result<()> {
        // SAFETY: NUL-terminated key, checked u32 offset, writable buffer.
        let n = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                FORK_KEY.as_ptr().cast(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                offset as u32,
                0,
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if n as usize != buf.len() {
            return Err(io::Error::other("short resource fork read"));
        }
        Ok(())
    }

    fn forks_equal(source: &File, dest: &File, size: usize) -> io::Result<bool> {
        let mut a = vec![0; CHUNK.min(size)];
        let mut b = vec![0; a.len()];
        for offset in (0..size).step_by(CHUNK) {
            let n = CHUNK.min(size - offset);
            read_chunk(source, offset, &mut a[..n])?;
            read_chunk(dest, offset, &mut b[..n])?;
            if a[..n] != b[..n] {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(in crate::sync) fn write_chunk(dest: &File, offset: usize, buf: &[u8]) -> io::Result<()> {
        // SAFETY: NUL-terminated key, checked u32 offset, initialized bytes.
        if unsafe {
            libc::fsetxattr(
                dest.as_raw_fd(),
                FORK_KEY.as_ptr().cast(),
                buf.as_ptr().cast(),
                buf.len(),
                offset as u32,
                0,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn copy_fork(source: &File, dest: &File, size: usize) -> io::Result<()> {
        let mut buf = vec![0; CHUNK.min(size)];
        for offset in (0..size).step_by(CHUNK) {
            let n = CHUNK.min(size - offset);
            read_chunk(source, offset, &mut buf[..n])?;
            write_chunk(dest, offset, &buf[..n])?;
        }
        Ok(())
    }

    pub(super) struct Special {
        flags: u32,
        flags_match: bool,
        acl: Option<Acl>,
        acl_matches: bool,
        source_fork: Option<usize>,
        dest_fork: Option<usize>,
    }

    impl Special {
        pub(super) fn read(
            source: &File,
            dest: &File,
            wanted: &mut BTreeSet<CString>,
            current: &mut BTreeSet<CString>,
            checked: Option<(&Metadata, &Metadata)>,
        ) -> io::Result<Self> {
            use std::os::macos::fs::MetadataExt;
            // The writer already checked both descriptors. Reuse those
            // snapshots; read fresh flags for comparison and verification.
            let (flags, dest_flags) = match checked {
                Some((a, b)) => (
                    portable_flags(source, a.st_flags())?,
                    portable_flags(dest, b.st_flags())?,
                ),
                None => (safe_flags(source)?, safe_flags(dest)?),
            };
            let flags_match = flags == dest_flags;
            let acl = Acl::read(source)?;
            let acl_matches = acl.as_ref().map(Acl::bytes).transpose()?
                == Acl::read(dest)?.as_ref().map(Acl::bytes).transpose()?;
            Ok(Self {
                flags,
                flags_match,
                acl,
                acl_matches,
                source_fork: fork_size(source, wanted)?,
                dest_fork: fork_size(dest, current)?,
            })
        }

        pub(super) fn reconcile(
            &self,
            source: &File,
            dest: &File,
            update: bool,
        ) -> io::Result<bool> {
            let fork_matches = match (self.source_fork, self.dest_fork) {
                (None, None) => true,
                (Some(a), Some(b)) if a == b => forks_equal(source, dest, a)?,
                _ => false,
            };
            if update {
                if !fork_matches {
                    // Positional writes never truncate a longer destination.
                    if self.dest_fork > self.source_fork {
                        fs::fremovexattr(dest, FORK)?;
                    }
                    if let Some(size) = self.source_fork {
                        copy_fork(source, dest, size)?;
                    }
                }
                if !self.flags_match {
                    set_flags(dest, self.flags)?;
                }
                if !self.acl_matches {
                    Acl::install(self.acl.as_ref(), dest)?;
                }
            }
            Ok(fork_matches && self.flags_match && self.acl_matches)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs as disk;

    #[test]
    fn update_replaces_changed_attributes_and_removes_extras_on_pinned_file() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("dest");
        let moved = root.path().join("moved");
        let source = tempfile::NamedTempFile::new_in(root.path())?;
        disk::write(&path, b"dest data")?;
        let dest = File::open(&path)?;
        let flags = fs::XattrFlags::empty();
        fs::fsetxattr(&source, "user.whisk", b"a\0b", flags)?;
        fs::fsetxattr(&dest, "user.whisk", b"a\0c", flags)?;
        fs::fsetxattr(&dest, "user.extra", b"", flags)?;
        assert!(!equivalent(source.as_file(), &dest)?);
        disk::rename(&path, &moved)?;
        disk::write(&path, b"replacement")?;
        apply(source.as_file(), &dest)?;
        assert!(equivalent(source.as_file(), &dest)?);
        assert!(fs::getxattr_query(&path, "user.whisk").is_err());
        assert!(fs::getxattr_query(&moved, "user.extra").is_err());
        assert_eq!(disk::read(&moved)?, b"dest data");
        let mut buf = [0; 3];
        assert_eq!(fs::getxattr(&moved, "user.whisk", &mut buf[..])?, 3);
        assert_eq!(&buf, b"a\0b");
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn detects_late_fork_difference_then_replaces_shortens_and_removes() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let source = tempfile::NamedTempFile::new_in(root.path())?;
        let dest = tempfile::NamedTempFile::new_in(root.path())?;
        let (source, dest) = (File::open(source.path())?, File::open(dest.path())?);
        let key = "com.apple.ResourceFork";
        let flags = fs::XattrFlags::empty();
        let mut bytes = vec![42; 700_000];
        fs::fsetxattr(&dest, key, &bytes, flags)?;
        bytes[699_999] = 37;
        fs::fsetxattr(&source, key, &bytes, flags)?;
        assert!(!equivalent(&source, &dest)?);
        apply(&source, &dest)?;
        let mut actual = vec![0; bytes.len()];
        assert_eq!(fs::fgetxattr(&dest, key, &mut actual[..])?, bytes.len());
        assert!(actual == bytes);
        fs::fremovexattr(&source, key)?;
        fs::fsetxattr(&source, key, b"short", flags)?;
        apply(&source, &dest)?;
        assert_eq!(fs::fgetxattr_query(&dest, key)?, 5);
        fs::fremovexattr(&source, key)?;
        apply(&source, &dest)?;
        assert_eq!(
            fs::fgetxattr_query(&dest, key),
            Err(rustix::io::Errno::NOATTR)
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn apply_clears_unwanted_acl_and_flags_and_preserves_mode() -> io::Result<()> {
        use std::process::Command;
        let root = tempfile::tempdir()?;
        let source = tempfile::NamedTempFile::new_in(root.path())?;
        let dest = tempfile::NamedTempFile::new_in(root.path())?;
        let mode = dest.as_file().metadata()?.mode();
        assert!(Command::new("/bin/chmod")
            .args(["+a", "everyone allow readattr"])
            .arg(dest.path())
            .status()?
            .success());
        assert!(Command::new("/usr/bin/chflags")
            .arg("hidden")
            .arg(dest.path())
            .status()?
            .success());
        let (source, dest) = (source.as_file(), dest.as_file());
        assert!(!equivalent(source, dest)?);
        apply(source, dest)?;
        assert_eq!(safe_flags(dest)?, 0);
        assert_eq!(dest.metadata()?.mode(), mode);
        assert!(equivalent(source, dest)?);
        Ok(())
    }
}
