//! Streaming decoder for the single-root tar/PAX stream emitted by the sender.
use crate::ROOT;
use filetime::FileTime;
use std::fs::{self, File, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Component, Path, PathBuf};

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn member(path: &Path) -> io::Result<&Path> {
    if !path.starts_with(ROOT) || !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(invalid("invalid archive member path"));
    }
    Ok(path)
}

// Allow leading ../ within the tree. A later .. could backtrack through a link.
fn check_link(name: &Path, target: &Path) -> io::Result<()> {
    let mut depth = name.components().count().saturating_sub(2);
    let mut normal = false;
    for c in target.components() {
        match c {
            Component::Normal(_) => normal = true,
            Component::CurDir => {}
            Component::ParentDir if depth > 0 && !normal => depth -= 1,
            _ => return Err(invalid("unsafe symlink target")),
        }
    }
    Ok(())
}

fn pax_time(raw: &str) -> io::Result<FileTime> {
    let bad = || invalid("invalid PAX modification time");
    let unsigned = raw.strip_prefix('-').unwrap_or(raw);
    let (seconds, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if fraction.len() > 9 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let secs = seconds.parse::<u64>().map_err(|_| bad())?;
    let nanos = fraction
        .bytes()
        .fold(0i128, |n, b| n * 10 + i128::from(b - b'0'))
        * 10i128.pow(9 - fraction.len() as u32);
    let mut ns = i128::from(secs) * 1_000_000_000 + nanos;
    if raw.starts_with('-') {
        ns = -ns;
    }
    Ok(FileTime::from_unix_time(
        ns.div_euclid(1_000_000_000).try_into().map_err(|_| bad())?,
        ns.rem_euclid(1_000_000_000) as u32,
    ))
}

struct Attributes {
    mode: u32,
    modified: FileTime,
}
impl Attributes {
    fn read(entry: &mut tar::Entry<'_, impl Read>) -> io::Result<Self> {
        let mode = entry.header().mode()? & 0o777;
        if let Some(fields) = entry.pax_extensions()? {
            for field in fields {
                let field = field?;
                if field.key_bytes() == b"mtime" {
                    return Ok(Self {
                        mode,
                        modified: pax_time(field.value().map_err(|_| invalid("invalid mtime"))?)?,
                    });
                }
            }
        }
        Ok(Self {
            mode,
            modified: FileTime::from_unix_time(entry.header().mtime()? as i64, 0),
        })
    }

    fn apply(&self, path: &Path) -> io::Result<()> {
        filetime::set_file_mtime(path, self.modified)?;
        fs::set_permissions(path, Permissions::from_mode(self.mode))
    }
}

#[derive(Default)]
pub(crate) struct Prepared {
    pub entries: u64,
    pub bytes: u64,
    directories: Vec<(PathBuf, Attributes)>,
}

impl Prepared {
    // Children and links change their parent timestamps. Finalize deepest first.
    pub fn finish_directories(&self) -> io::Result<()> {
        for (path, attrs) in self.directories.iter().rev() {
            attrs.apply(path)?;
        }
        Ok(())
    }

    pub fn allow_cleanup(&self) {
        for (path, _) in &self.directories {
            let _ = fs::set_permissions(path, Permissions::from_mode(0o700));
        }
    }
}

pub(crate) fn receive(
    input: impl Read,
    stage: &Path,
    mut progress: impl FnMut(u64),
) -> io::Result<Prepared> {
    let mut archive = tar::Archive::new(input);
    let mut result = Prepared::default();
    let mut links = Vec::new();
    let mut buf = vec![0u8; 1024 * 1024];
    for item in archive.entries()? {
        let mut entry = item?;
        let name = entry.path()?.into_owned();
        let path = stage.join(member(&name)?);
        let kind = entry.header().entry_type();
        if result.entries == 0 && (name != Path::new(ROOT) || !(kind.is_dir() || kind.is_file())) {
            return Err(invalid("expected one file or directory root"));
        }
        let attrs = Attributes::read(&mut entry)?;
        if kind.is_dir() {
            fs::create_dir(&path)?;
            result.directories.push((path, attrs));
        } else if kind.is_file() {
            let mut file = File::options().write(true).create_new(true).open(&path)?;
            let mut left = entry.size();
            while left > 0 {
                let n = left.min(buf.len() as u64) as usize;
                entry.read_exact(&mut buf[..n])?;
                file.write_all(&buf[..n])?;
                result.bytes += n as u64;
                progress(result.bytes);
                left -= n as u64;
            }
            file.flush()?;
            attrs.apply(&path)?;
        } else if kind.is_hard_link() || kind.is_symlink() {
            let target = entry
                .link_name()?
                .ok_or_else(|| invalid("missing link target"))?
                .into_owned();
            if kind.is_hard_link() {
                let first = stage.join(member(&target)?);
                if !fs::symlink_metadata(&first)?.is_file() {
                    return Err(invalid("invalid hard link"));
                }
                fs::hard_link(first, path)?;
            } else {
                check_link(&name, &target).map_err(|e| {
                    io::Error::new(e.kind(), format!("{e}: {name:?} -> {target:?}"))
                })?;
                // No symlinks exist while writing files or resolving hard links.
                if !path.parent().is_some_and(Path::is_dir) {
                    return Err(invalid("missing symlink parent"));
                }
                links.push((path, target, attrs.modified));
            }
        } else {
            return Err(invalid("unsupported archive entry"));
        }
        result.entries += 1;
    }

    // The tar iterator consumes one zero block (and also accepts plain EOF).
    // Whisk requires the second block, followed by the end of this payload.
    let mut tail = archive.into_inner();
    let mut end = [0; 512];
    tail.read_exact(&mut end)?;
    if result.entries == 0 || end != [0; 512] || tail.read(&mut end[..1])? != 0 {
        return Err(invalid("invalid archive terminator"));
    }
    for (path, target, time) in links {
        symlink(target, &path)?;
        filetime::set_symlink_file_times(path, time, time)?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sender::{Encoder, Source};
    #[test]
    fn requires_complete_payload_and_both_end_blocks() {
        let src = tempfile::NamedTempFile::new().unwrap();
        fs::write(src.path(), b"payload").unwrap();
        let mut bytes = Vec::new();
        let input = Source {
            disk: src.path(),
            member: Path::new(ROOT),
            staging_name: None,
        };
        Encoder {
            jobs: 1,
            batch: 1,
            nanos: false,
        }
        .send(&input, &mut bytes)
        .unwrap();
        let check = |data: &[u8]| {
            let dir = tempfile::tempdir().unwrap();
            receive(data, dir.path(), |_| {}).is_ok()
        };
        assert!(check(&bytes));
        for size in [
            0,
            7,
            512,
            514,
            bytes.len() - 1024,
            bytes.len() - 512,
            bytes.len() - 1,
        ] {
            assert!(!check(&bytes[..size]), "accepted {size} bytes");
        }
        bytes.push(0);
        assert!(!check(&bytes));
        bytes.pop();
        bytes[1] ^= 1;
        assert!(!check(&bytes));
    }

    #[test]
    fn restrict_members_and_links_to_the_staged_root() {
        for path in [
            "/root/file",
            "root/../other",
            "sibling",
            "root/sub/../../escape",
        ] {
            assert!(member(Path::new(path)).is_err());
        }
        let link = Path::new("root/sub/link");
        assert!(check_link(link, Path::new("../file")).is_ok());
        for target in ["../../outside", "/etc", "another-link/../file"] {
            assert!(check_link(link, Path::new(target)).is_err());
        }
    }

    #[test]
    fn fractional_times_do_not_round_to_float_precision() {
        let t = pax_time("-0.125").unwrap();
        assert_eq!((t.unix_seconds(), t.nanoseconds()), (-1, 875_000_000));
        assert_eq!(pax_time("1700000000.000000001").unwrap().nanoseconds(), 1);
        assert!(pax_time("0.invalid").is_err());
    }
}
