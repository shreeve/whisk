//! Local controller for a staged copy. Only the endpoints handle payload bytes.
pub mod plan;
mod receiver;
pub mod ring;
pub mod sender;

use plan::{Placement, Plan};
use rustix::fs::{renameat_with, RenameFlags, CWD};
use sender::{Encoder, Source};
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

const ROOT: &str = "root";
const BLOCKS: usize = 16;
const MIB: usize = 1024 * 1024;

#[derive(Debug)]
pub struct Report {
    pub target: PathBuf,
    pub entries: u64,
    pub bytes: u64,
    pub stream_bytes: u64,
    pub peak: usize,
    pub capacity: usize,
    pub sender_wait: Duration,
    pub receiver_wait: Duration,
}

fn local_paths(plan: &Plan) -> io::Result<(PathBuf, PathBuf)> {
    let src = &plan.source.path;
    let dst = &plan.destination.path;
    // Inspect the final component without following a symlink via a trailing slash.
    let stripped = src.components().as_path();
    let metadata = fs::symlink_metadata(stripped)
        .map_err(|e| io::Error::new(e.kind(), format!("source {src:?}: {e}")))?;
    if !(metadata.is_dir() || metadata.is_file()) {
        return Err(io::Error::other(
            "source must be a regular file or directory",
        ));
    }
    if (plan.source.trailing_slash || src.as_os_str().as_bytes().ends_with(b"/."))
        && !metadata.is_dir()
    {
        return Err(io::Error::other(
            "source must be a directory with a trailing slash",
        ));
    }
    let source = stripped.canonicalize()?;
    let (parent, name) = if plan.destination.trailing_slash {
        (
            dst.as_path(),
            source
                .file_name()
                .ok_or_else(|| io::Error::other("source has no basename"))?,
        )
    } else {
        if dst.as_os_str().as_bytes().ends_with(b"/.") {
            return Err(io::Error::other("destination already exists"));
        }
        let name = dst
            .file_name()
            .ok_or_else(|| io::Error::other("expected a new destination name"))?;
        (
            dst.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
            name,
        )
    };
    let parent = parent
        .canonicalize()
        .map_err(|e| io::Error::new(e.kind(), format!("destination parent {parent:?}: {e}")))?;
    if !parent.is_dir() {
        return Err(io::Error::other("destination parent must be a directory"));
    }
    let target = parent.join(name);
    match fs::symlink_metadata(&target) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("destination already exists: {target:?}"),
            ))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if metadata.is_dir() {
        for path in parent.ancestors() {
            let ancestor = fs::metadata(path)?;
            if (ancestor.dev(), ancestor.ino()) == (metadata.dev(), metadata.ino()) {
                return Err(io::Error::other("destination is inside the source"));
            }
        }
    }
    Ok((source, target))
}

// This is the authoritative conflict check, including races during the copy.
fn publish(staged: &Path, target: &Path) -> io::Result<()> {
    renameat_with(CWD, staged, CWD, target, RenameFlags::NOREPLACE).map_err(|e| {
        io::Error::new(
            io::Error::from(e).kind(),
            format!("cannot publish {target:?}: {e}"),
        )
    })
}

pub fn copy(plan: &Plan, progress: impl FnMut(u64)) -> io::Result<Report> {
    if plan.placement() != Placement::Local {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "remote copies are not implemented (use ./ for a local name containing a colon)",
        ));
    }
    let (source, target) = local_paths(plan)?;
    let stage = tempfile::Builder::new()
        .prefix(".whisk-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(target.parent().unwrap())?;
    let input = Source {
        disk: &source,
        member: Path::new(ROOT),
        staging_name: stage.path().file_name(),
    };
    let (mut tx, mut rx) = ring::pipe(BLOCKS, MIB);
    let (sent, received, peak, sender_wait, receiver_wait, bytes) =
        thread::scope(|scope| -> io::Result<_> {
            let sender = scope.spawn(move || {
                let result = Encoder {
                    jobs: 8,
                    batch: 32,
                    nanos: true,
                }
                .send(&input, &mut tx);
                (result, tx.peak, tx.wait.time)
            });
            let prepared = receiver::receive(&mut rx, stage.path(), progress);
            let (wait, bytes) = (rx.wait.time, rx.bytes);
            // Unblock a full producer on any receiver failure before joining it.
            drop(rx);
            let (sent, peak, sender_wait) = sender
                .join()
                .map_err(|_| io::Error::other("sender panicked"))?;
            if let Err(e) = &sent {
                if e.kind() == io::ErrorKind::BrokenPipe && prepared.is_err() {
                    return Err(prepared.err().unwrap());
                }
            }
            Ok((sent?, prepared?, peak, sender_wait, wait, bytes))
        })?;
    if sent.entries != received.entries || sent.bytes != bytes {
        return Err(io::Error::other(
            "incomplete transfer: endpoint counts differ",
        ));
    }
    if let Err(err) = received
        .finish_directories()
        .and_then(|_| publish(&stage.path().join(ROOT), &target))
    {
        received.allow_cleanup();
        return Err(err);
    }
    Ok(Report {
        target,
        entries: sent.entries,
        bytes: received.bytes,
        stream_bytes: sent.bytes,
        peak,
        capacity: BLOCKS,
        sender_wait,
        receiver_wait,
    })
}
