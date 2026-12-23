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

/// Work so far. Only a finished result means that a job is complete.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub phase: Phase,
    pub items: usize,
    pub bytes: u64,
    pub items_done: usize,
    pub bytes_done: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    /// Looking for differences. Only the number of items found is known.
    #[default]
    Preparing,
    /// Copying. Items and bytes advance together.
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
/// It also carries the job's progress back to the controller.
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

    /// Never waits for the job itself.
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
}
