//! Transfer controller for a staged copy. Only the endpoints handle payload bytes.
mod ffi;
pub mod job;
pub mod plan;
#[cfg(feature = "profile-sync")]
pub mod profile;
mod receiver;
pub mod ring;
pub mod sender;
mod ssh;
pub mod sync;
#[doc(hidden)]
pub use ssh::{engine_helper, helper};

/// C declarations compiled into this build, for the PairSync packaging check.
#[doc(hidden)]
pub const ENGINE_HEADER: &[u8] = include_bytes!("../include/whisk.h");

use plan::{Filters, Placement, Plan};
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub path: PathBuf,
    pub kind: &'static str,
}

impl Skipped {
    const PIPE: &'static str = "named pipe";
    const SOCKET: &'static str = "Unix socket";
    const CHARACTER: &'static str = "character device";
    const BLOCK: &'static str = "block device";
    const OTHER: &'static str = "special file";
    const CONFLICT: &'static str = "conflict";
    const CONFLICT_ALIAS: &'static str = "conflict alias";
    const DENIED: &'static str = "permission denied";
    const GONE: &'static str = "no longer there";
    const EXISTS: &'static str = "already at the destination";
    // Metadata only. Whisk never opens or creates any of these objects.
    fn from_header(path: &Path, tag: u8) -> Option<Self> {
        let kind = match tag {
            b'6' => Self::PIPE,
            b'Q' => Self::SOCKET,
            b'3' => Self::CHARACTER,
            b'4' => Self::BLOCK,
            _ => return None,
        };
        Some(Self {
            path: path.to_owned(),
            kind,
        })
    }
}

#[derive(Debug)]
pub struct Report {
    pub skipped: Vec<Skipped>,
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

fn validate_source(src: &Path) -> io::Result<&Path> {
    // Inspect the final component without following a symlink via a trailing slash.
    let stripped = src.components().as_path();
    let metadata = fs::symlink_metadata(stripped)
        .map_err(|e| io::Error::new(e.kind(), format!("source {src:?}: {e}")))?;
    if (src.as_os_str().as_bytes().ends_with(b"/") || src.as_os_str().as_bytes().ends_with(b"/."))
        && !metadata.is_dir()
    {
        return Err(io::Error::other(format!(
            "source {src:?} must be a directory with a trailing slash"
        )));
    }
    Ok(stripped)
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
    require_absent(&target)?;
    Ok(target)
}

fn require_absent(target: &Path) -> io::Result<()> {
    match fs::symlink_metadata(target) {
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("destination already exists: {target:?}"),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn resolve_source(path: &Path, filters: &Filters) -> io::Result<PathBuf> {
    if filters.roots.is_empty() {
        let path = validate_source(path)?;
        // Canonicalizing the leaf would follow a root symlink, even a broken one.
        if fs::symlink_metadata(path)?.is_symlink() {
            return Ok(path.to_owned());
        }
        return path.canonicalize();
    }
    for path in filters.roots.values() {
        validate_source(path)?;
    }
    // Only the children of the synthetic root have backing paths.
    Ok(PathBuf::from("."))
}

struct Destination<'a> {
    path: PathBuf,
    into_existing: bool,
    filters: &'a Filters,
}

impl<'a> Destination<'a> {
    fn new(dst: &Path, basename: &OsStr, filters: &'a Filters) -> io::Result<Self> {
        if !filters.roots.is_empty() {
            match fs::metadata(dst) {
                Ok(meta) if meta.is_dir() => {
                    let path = dst.canonicalize()?;
                    for name in filters.roots.keys() {
                        require_absent(&path.join(name))?;
                    }
                    return Ok(Self {
                        path,
                        into_existing: true,
                        filters,
                    });
                }
                Ok(_) => {
                    return Err(io::Error::other(
                        "multiple sources require a destination directory",
                    ))
                }
                Err(e)
                    if e.kind() == io::ErrorKind::NotFound
                        && !dst.as_os_str().as_bytes().ends_with(b"/") => {}
                Err(e) => {
                    return Err(io::Error::new(
                        e.kind(),
                        format!("destination {dst:?}: {e}"),
                    ))
                }
            }
        }
        Ok(Self {
            path: target_path(dst, basename)?,
            into_existing: false,
            filters,
        })
    }

    fn parent(&self) -> &Path {
        if self.into_existing {
            &self.path
        } else {
            self.path.parent().unwrap()
        }
    }

    fn staging(&self) -> io::Result<tempfile::TempDir> {
        tempfile::Builder::new()
            .prefix(".whisk-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(self.parent())
    }

    fn commit(&self, stage: &Path, received: &receiver::Prepared) -> io::Result<()> {
        check_cancelled()?;
        let root = stage.join(ROOT);
        let batch = !self.filters.roots.is_empty();
        if received.entries == received.skipped.len() as u64 + u64::from(batch) {
            return Ok(());
        }
        let skipped: std::collections::HashSet<_> = received
            .skipped
            .iter()
            .filter(|item| item.path.parent() == Some(Path::new(ROOT)))
            .filter_map(|item| item.path.file_name())
            .collect();
        if self.into_existing {
            // Catch conflicts that appeared during transfer before publishing any item.
            for name in self.filters.roots.keys() {
                require_absent(&self.path.join(name))?;
            }
        }
        let result = received.finish_directories().and_then(|_| {
            if self.into_existing {
                for name in self.filters.roots.keys() {
                    if skipped.contains(name.as_os_str()) {
                        continue;
                    }
                    publish(&root.join(name), &self.path.join(name))?;
                }
                Ok(())
            } else {
                publish(&root, &self.path)
            }
        });
        if result.is_err() {
            received.allow_cleanup();
        }
        result
    }
}

fn local_paths(plan: &Plan) -> io::Result<(PathBuf, Destination<'_>)> {
    let source = resolve_source(&plan.source.path, &plan.filters)?;
    let target = Destination::new(
        &plan.destination.path,
        source.file_name().unwrap_or_default(),
        &plan.filters,
    )?;
    let mut directories = std::collections::HashSet::new();
    for path in plan.sources() {
        let metadata = fs::symlink_metadata(path.components().as_path())?;
        if metadata.is_dir() {
            directories.insert((metadata.dev(), metadata.ino()));
        }
    }
    if !directories.is_empty() {
        for path in target.parent().ancestors() {
            let ancestor = fs::metadata(path)?;
            if directories.contains(&(ancestor.dev(), ancestor.ino())) {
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
    let mut report = match plan.placement() {
        Placement::Local => {
            route(Transport::Local);
            copy_local(plan, WRITERS, BLOCKS, progress)
        }
        Placement::Push | Placement::Pull => ssh::copy(plan, route, progress),
        Placement::RemoteToRemote => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "remote-to-remote copies are not implemented",
        )),
    }?;
    if !plan.filters.roots.is_empty() {
        report.entries -= 1; // The enclosing archive directory is synthetic.
    }
    report.entries -= report.skipped.len() as u64;
    for item in &mut report.skipped {
        let relative = item.path.strip_prefix(ROOT).unwrap();
        item.path = if relative.as_os_str().is_empty() {
            plan.source.path.clone()
        } else {
            relative.to_owned()
        };
    }
    Ok(report)
}

const ENCODER: Encoder = Encoder {
    jobs: 8,
    batch: 32,
    nanos: true,
};

fn copy_local(
    plan: &Plan,
    writers: usize,
    blocks: usize,
    progress: impl FnMut(u64),
) -> io::Result<Report> {
    let (source, target) = local_paths(plan)?;
    let stage = target.staging()?;
    let input = Source::for_copy(&source, stage.path(), &plan.filters);
    let (mut tx, mut rx) = ring::pipe(blocks, MIB);
    let (sent, received, peak, sender_wait, receiver_wait, bytes) =
        thread::scope(|scope| -> io::Result<_> {
            let sender = scope.spawn(move || {
                let result = ENCODER.send(&input, &mut tx);
                (result, tx.peak, tx.wait.time)
            });
            let prepared =
                receiver::receive(&mut rx, stage.path(), writers, &plan.filters, progress);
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
    target.commit(stage.path(), &received)?;
    Ok(Report {
        skipped: received.skipped,
        target: target.path,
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
