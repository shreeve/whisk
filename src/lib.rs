//! Transfer controller for a staged copy. Only the endpoints handle payload bytes.
pub mod plan;
mod receiver;
pub mod ring;
pub mod sender;
mod ssh;
#[doc(hidden)]
pub use ssh::helper;

use plan::{Placement, Plan};
use rustix::fs::{renameat_with, RenameFlags, CWD};
use sender::{Encoder, Source};
use std::ffi::OsStr;
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, OnceLock,
};
use std::thread;

static CANCELLED: OnceLock<Arc<AtomicBool>> = OnceLock::new();

/// Called by the CLI when a GUI may stop it. Let staging guards and SSH
/// sessions unwind on SIGTERM instead of abandoning a partial transfer.
pub fn enable_cancellation() -> io::Result<()> {
    let flag = CANCELLED.get_or_init(|| Arc::new(AtomicBool::new(false)));
    signal_hook::flag::register(signal_hook::consts::SIGTERM, flag.clone())?;
    Ok(())
}

fn check_cancelled() -> io::Result<()> {
    if CANCELLED.get().is_some_and(|c| c.load(Ordering::Relaxed)) {
        Err(io::Error::other("Copy stopped"))
    } else {
        Ok(())
    }
}

use std::time::Duration;

const ROOT: &str = "root";
const BLOCKS: usize = 16;
const WRITERS: usize = 4;
const MIB: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Local,
    Ssh(usize),
    Direct,
    Thunderbolt(std::net::IpAddr, std::net::IpAddr),
}

#[derive(Debug)]
pub struct Report {
    pub target: PathBuf,
    pub entries: u64,
    pub bytes: u64,
    pub stream_bytes: u64,
    pub transport: Transport,
    pub peak: usize,
    pub capacity: usize,
    pub sender_wait: Duration,
    pub receiver_wait: Duration,
}

fn source_path(src: &Path) -> io::Result<PathBuf> {
    // Inspect the final component without following a symlink via a trailing slash.
    let stripped = src.components().as_path();
    let metadata = fs::symlink_metadata(stripped)
        .map_err(|e| io::Error::new(e.kind(), format!("source {src:?}: {e}")))?;
    if !(metadata.is_dir() || metadata.is_file()) {
        return Err(io::Error::other(
            "source must be a regular file or directory",
        ));
    }
    if (src.as_os_str().as_bytes().ends_with(b"/") || src.as_os_str().as_bytes().ends_with(b"/."))
        && !metadata.is_dir()
    {
        return Err(io::Error::other(
            "source must be a directory with a trailing slash",
        ));
    }
    stripped.canonicalize()
}

fn target_path(dst: &Path, basename: &OsStr) -> io::Result<PathBuf> {
    let (parent, name) = if dst.as_os_str().as_bytes().ends_with(b"/") {
        // The source can be remote. Never join an unchecked peer-supplied path.
        if Path::new(basename).file_name() != Some(basename) {
            return Err(io::Error::other("invalid source basename"));
        }
        (dst, basename)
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
    Ok(target)
}

fn local_paths(plan: &Plan) -> io::Result<(PathBuf, PathBuf)> {
    let source = source_path(&plan.source.path)?;
    let target = target_path(
        &plan.destination.path,
        source.file_name().unwrap_or_default(),
    )?;
    let metadata = fs::metadata(&source)?;
    if metadata.is_dir() {
        for path in target.parent().unwrap().ancestors() {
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
    copy_with_route(plan, |_| {}, progress)
}

pub fn copy_with_route(
    plan: &Plan,
    route: impl FnOnce(Transport),
    progress: impl FnMut(u64),
) -> io::Result<Report> {
    check_cancelled()?;
    match plan.placement() {
        Placement::Local => {
            route(Transport::Local);
            copy_local(plan, WRITERS, BLOCKS, progress)
        }
        Placement::Push | Placement::Pull => ssh::copy(plan, route, progress),
        Placement::RemoteToRemote => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "remote-to-remote copies are not implemented",
        )),
    }
}

const ENCODER: Encoder = Encoder {
    jobs: 8,
    batch: 32,
    nanos: true,
};

fn staging(target: &Path) -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(".whisk-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(target.parent().unwrap())
}

fn commit(stage: &Path, target: &Path, received: &receiver::Prepared) -> io::Result<()> {
    check_cancelled()?;
    let result = received
        .finish_directories()
        .and_then(|_| publish(&stage.join(ROOT), target));
    if result.is_err() {
        received.allow_cleanup();
    }
    result
}

fn copy_local(
    plan: &Plan,
    writers: usize,
    blocks: usize,
    progress: impl FnMut(u64),
) -> io::Result<Report> {
    let (source, target) = local_paths(plan)?;
    let stage = staging(&target)?;
    let input = Source::for_copy(&source, stage.path(), &plan.filters);
    let (mut tx, mut rx) = ring::pipe(blocks, MIB);
    let (sent, received, peak, sender_wait, receiver_wait, bytes) =
        thread::scope(|scope| -> io::Result<_> {
            let sender = scope.spawn(move || {
                let result = ENCODER.send(&input, &mut tx);
                (result, tx.peak, tx.wait.time)
            });
            let prepared = receiver::receive(
                &mut rx,
                stage.path(),
                writers,
                plan.filters.unsafe_links,
                progress,
            );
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
    commit(stage.path(), &target, &received)?;
    Ok(Report {
        target,
        entries: sent.entries,
        bytes: received.bytes,
        stream_bytes: sent.bytes,
        transport: Transport::Local,
        peak,
        capacity: blocks,
        sender_wait,
        receiver_wait,
    })
}
