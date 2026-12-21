//! Optional byte-for-byte verification before publication. Reopen both names
//! independently of the copy path, including when staging used a clone.
use super::scan::{self, Stamp};
use crate::job::Cancellation;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;
use xxhash_rust::xxh3::Xxh3Default;

/// Only a confirmed disappearance of the reviewed source is a skip.
pub(super) fn content(
    source: (&File, &OsStr, &Stamp),
    stage: (&File, &OsStr, &Stamp),
    cancel: &Cancellation,
    buffer: &mut [u8],
) -> io::Result<Option<u128>> {
    cancel.check()?;
    let (parent, name, reviewed) = source;
    let (dir, slot, staged) = stage;
    let (left, right) = buffer.split_at_mut(buffer.len() / 2);
    if left.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "verification requires at least two buffer bytes",
        ));
    }
    if reviewed.size != staged.size || (reviewed.dev, reviewed.ino) == (staged.dev, staged.ino) {
        return Err(io::Error::other(format!("invalid stage for {name:?}")));
    }
    let mut output = scan::open_regular(dir, slot, staged)?;
    let mut input = match scan::open_regular(parent, name, reviewed) {
        Ok(file) => file,
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && !scan::source_present(parent, name, reviewed)? =>
        {
            return Ok(None)
        }
        Err(e) => return Err(e),
    };

    let mut remaining = reviewed.size;
    let mut digest = Xxh3Default::new();
    while remaining > 0 {
        cancel.check()?;
        let n = remaining.min(left.len() as u64) as usize;
        input.read_exact(&mut left[..n])?;
        cancel.check()?;
        output.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("staged content differs from {name:?}"),
            ));
        }
        digest.update(&left[..n]);
        remaining -= n as u64;
    }
    cancel.check()?;
    if input.read(&mut [0])? != 0 || output.read(&mut [0])? != 0 {
        return Err(io::Error::other(format!("unexpected data beyond {name:?}")));
    }
    scan::check_regular(dir, slot, &output, staged)?;
    Ok(scan::source_after_read(parent, name, &input, reviewed)?.then(|| digest.digest128()))
}

// Rename changes ctime, so a writer can edit the newly visible name and
// restore mtime before the first post-rename stat. Check the installed bytes.
pub(super) fn published(
    parent: &File,
    name: &OsStr,
    expected: &Stamp,
    digest: u128,
    cancel: &Cancellation,
    buffer: &mut [u8],
) -> io::Result<()> {
    let mut file = scan::open_regular(parent, name, expected)?;
    let mut actual = Xxh3Default::new();
    let mut remaining = expected.size;
    while remaining != 0 {
        cancel.check()?;
        let n = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..n])?;
        actual.update(&buffer[..n]);
        remaining -= n as u64;
    }
    scan::check_regular(parent, name, &file, expected)?;
    if actual.digest128() != digest {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("published content differs: {name:?}"),
        ));
    }
    Ok(())
}

// Independent rereads after publication. The caller has already matched
// each journal record to the approved row and captured the final ctime.
pub(super) struct Reread {
    pub path: PathBuf,
    pub expected: Stamp,
    pub digest: u128,
}

pub(super) fn reread(
    jobs: &mut Vec<Reread>,
    tree: &super::tree::Tree,
    root: &scan::Root,
    cancel: &Cancellation,
    buffers: &mut Vec<Vec<u8>>,
) -> io::Result<()> {
    let run = |chunk: &[Reread], buffer: &mut [u8]| -> io::Result<()> {
        for job in chunk {
            cancel.check()?;
            let parent = tree.parent(root, &job.path)?;
            published(
                &parent,
                job.path.file_name().unwrap(),
                &job.expected,
                job.digest,
                cancel,
                buffer,
            )?;
        }
        Ok(())
    };
    if jobs.len() < 32 {
        run(jobs, &mut buffers[0])?;
    } else {
        buffers.resize_with(4, || vec![0; 65_536]);
        std::thread::scope(|scope| -> io::Result<()> {
            let width = jobs.len().div_ceil(4);
            let mut chunks = jobs.chunks(width).zip(buffers);
            let (first, scratch) = chunks.next().unwrap();
            let mut workers = Vec::with_capacity(3);
            for (chunk, buffer) in chunks {
                workers.push(std::thread::Builder::new().spawn_scoped(scope, move || {
                    #[cfg(target_os = "macos")]
                    let _policy = scan::inhibit_hydration()?;
                    run(chunk, buffer)
                })?);
            }
            run(first, scratch)?;
            for worker in workers {
                worker
                    .join()
                    .map_err(|_| io::Error::other("verification worker panicked"))??;
            }
            Ok(())
        })?;
    }
    jobs.clear();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn reread_checks_every_worker_and_the_short_final_batch() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = scan::Root::open(&temp.path().canonicalize()?)?;
        let tree = super::super::tree::Tree::default();
        let mut jobs = Vec::new();
        for i in 0..128 {
            let path = i.to_string();
            fs::write(temp.path().join(&path), path.as_bytes())?;
            jobs.push(Reread {
                expected: scan::lookup(&root.fd, OsStr::new(&path))?,
                digest: xxhash_rust::xxh3::xxh3_128(path.as_bytes()),
                path: path.into(),
            });
        }
        let mut buffers = vec![vec![0; 1024]];
        let cancel = Cancellation::default();
        for i in [0, 32, 64, 127] {
            jobs[i].digest ^= 1;
            let error = reread(&mut jobs, &tree, &root, &cancel, &mut buffers).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            jobs[i].digest ^= 1;
        }
        reread(&mut jobs, &tree, &root, &cancel, &mut buffers)?;
        assert!(jobs.is_empty());
        jobs.push(Reread {
            path: "0".into(),
            expected: scan::lookup(&root.fd, OsStr::new("0"))?,
            digest: xxhash_rust::xxh3::xxh3_128(b"1"),
        });
        let error = reread(&mut jobs, &tree, &root, &cancel, &mut buffers).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        cancel.cancel();
        let error = reread(&mut jobs, &tree, &root, &cancel, &mut buffers).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        Ok(())
    }

    #[test]
    fn compares_every_byte_including_a_partial_last_chunk() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = File::open(temp.path())?;
        let name = OsStr::new("input");
        let slot = OsStr::new("0");
        let cancel = Cancellation::default();
        for bytes in [b"".as_slice(), b"abcdefgh"] {
            fs::write(temp.path().join(name), bytes)?;
            let reviewed = scan::lookup(&dir, name)?;
            let verify = |data: &[u8]| {
                fs::write(temp.path().join(slot), data)?;
                // A fresh stage stamp forces detection by the reread itself.
                let staged = scan::lookup(&dir, slot)?;
                content(
                    (&dir, name, &reviewed),
                    (&dir, slot, &staged),
                    &cancel,
                    &mut [0; 7],
                )
            };
            assert_eq!(verify(bytes)?, Some(xxhash_rust::xxh3::xxh3_128(bytes)));
            for index in 0..bytes.len() {
                let mut changed = bytes.to_vec();
                changed[index] ^= 1;
                assert_eq!(
                    verify(&changed).unwrap_err().kind(),
                    io::ErrorKind::InvalidData
                );
            }
            assert!(verify(b"extra").is_err());
        }
        Ok(())
    }

    #[test]
    fn only_a_missing_source_is_a_skip() -> io::Result<()> {
        for missing in ["input", "0"] {
            let temp = tempfile::tempdir()?;
            let dir = File::open(temp.path())?;
            let name = OsStr::new("input");
            let slot = OsStr::new("0");
            for file in ["input", "0", "other"] {
                fs::write(temp.path().join(file), b"same")?;
            }
            let reviewed = scan::lookup(&dir, name)?;
            let staged = scan::lookup(&dir, slot)?;
            let cancel = Cancellation::default();
            let verify = |buffer: &mut [u8]| {
                content(
                    (&dir, name, &reviewed),
                    (&dir, slot, &staged),
                    &cancel,
                    buffer,
                )
            };
            assert_eq!(
                verify(&mut [0]).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
            let mut buffer = [0; 2];
            let path = temp.path().join(missing);
            fs::remove_file(&path)?;
            if missing == "input" {
                assert!(verify(&mut buffer)?.is_none());
            } else {
                assert_eq!(
                    verify(&mut buffer).unwrap_err().kind(),
                    io::ErrorKind::NotFound
                );
            }
            symlink("other", &path)?;
            assert!(verify(&mut buffer).is_err());
            fs::rename(temp.path().join("other"), path)?;
            assert!(verify(&mut buffer).is_err());
            cancel.cancel();
            assert_eq!(
                verify(&mut buffer).unwrap_err().kind(),
                io::ErrorKind::Interrupted
            );
        }
        Ok(())
    }
}
