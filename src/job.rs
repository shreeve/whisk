//! State shared only by workers belonging to one job.
use std::io;
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, Weak,
};
use std::time::{Duration, Instant};

/// A folder that takes this long is worth naming.
const SLOW: Duration = Duration::from_secs(2);

/// Logical work on this job. Only a verified receipt indicates success.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub phase: Phase,
    pub entries: usize,
    pub bytes: u64,
    pub processed: u64,
    pub published: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    #[default]
    Preparing,
    Staging,
    Publishing,
    Verifying,
    Streaming,
    /// One pass over a local sync. Items and bytes advance together.
    Syncing,
}

#[derive(Debug, Default)]
struct State {
    cancelled: AtomicBool,
    progress: Mutex<Progress>,
    reading: Mutex<Option<(PathBuf, Instant)>>,
    sockets: Mutex<Vec<Weak<TcpStream>>>,
}

/// Cancellation is one-way. Give each new job its own token and clone it
/// for the controller and workers. No signals or process-wide state are needed.
#[derive(Clone, Debug, Default)]
pub struct Cancellation(Arc<State>);

#[test]
fn only_a_slow_folder_is_named() {
    let cancel = Cancellation::default();
    cancel.reading(Some(Path::new("Library/Cloud")));
    assert_eq!(cancel.waiting(), None);
    std::thread::sleep(SLOW);
    assert_eq!(cancel.waiting(), Some("Library/Cloud".into()));
    cancel.reading(None);
    assert_eq!(cancel.waiting(), None);
}

#[test]
fn streaming_progress_can_outpace_the_last_receiver_snapshot() {
    let cancel = Cancellation::default();
    // A second page with a long file can arrive inside the 100 ms
    // reporting interval. The prior page's budget must not stall the UI.
    cancel.report(Progress {
        phase: Phase::Streaming,
        bytes: 8,
        processed: 8,
        ..Progress::default()
    });
    cancel.advance(1_048_576);
    assert_eq!(cancel.progress().processed, 1_048_584);
    assert!(cancel.progress().bytes >= cancel.progress().processed);
    cancel.report(Progress {
        phase: Phase::Staging,
        bytes: 16,
        ..Progress::default()
    });
    cancel.advance(24);
    assert_eq!(cancel.progress().processed, 16);
}

impl Cancellation {
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
        let mut sockets = self.0.sockets.lock().unwrap_or_else(|e| e.into_inner());
        for socket in sockets.drain(..).filter_map(|s| s.upgrade()) {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    /// Registration and cancellation serialize so that a racing connection
    /// either fails here or is shut down. Never keep a completed socket alive.
    pub(crate) fn watch(&self, socket: &Arc<TcpStream>) -> io::Result<()> {
        let mut sockets = self.0.sockets.lock().unwrap_or_else(|e| e.into_inner());
        self.check()?;
        sockets.retain(|s| s.strong_count() != 0);
        sockets.push(Arc::downgrade(socket));
        Ok(())
    }

    pub fn check(&self) -> io::Result<()> {
        if self.0.cancelled.load(Ordering::Relaxed) {
            Err(io::Error::new(io::ErrorKind::Interrupted, "job cancelled"))
        } else {
            Ok(())
        }
    }

    /// Does not acquire the review or execution lock.
    pub fn progress(&self) -> Progress {
        *self.0.progress.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Note the folder that a comparison needs next, or that it needs no more.
    pub(crate) fn reading(&self, folder: Option<&Path>) {
        *self.0.reading.lock().unwrap_or_else(|e| e.into_inner()) =
            folder.map(|p| (p.to_owned(), Instant::now()));
    }

    /// The folder holding up the comparison, relative to both roots.
    pub fn waiting(&self) -> Option<PathBuf> {
        let reading = self.0.reading.lock().unwrap_or_else(|e| e.into_inner());
        let (path, since) = reading.as_ref()?;
        (since.elapsed() >= SLOW).then(|| path.clone())
    }

    pub(crate) fn report(&self, snapshot: Progress) {
        *self.0.progress.lock().unwrap_or_else(|e| e.into_inner()) = snapshot;
    }

    pub(crate) fn advance(&self, bytes: usize) {
        let mut p = self.0.progress.lock().unwrap_or_else(|e| e.into_inner());
        let advanced = p.processed.saturating_add(bytes as u64);
        if p.phase == Phase::Streaming {
            // The sender can be a page ahead of a throttled PROG frame.
            // The next receiver snapshot accounts for retries and withdrawals.
            p.bytes = p.bytes.max(advanced);
        }
        p.processed = advanced.min(p.bytes);
    }
}
