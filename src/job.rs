//! State shared only by workers belonging to one job.
use std::io;
use std::net::{Shutdown, TcpStream};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, Weak,
};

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
}

#[derive(Debug, Default)]
struct State {
    cancelled: AtomicBool,
    progress: Mutex<Progress>,
    sockets: Mutex<Vec<Weak<TcpStream>>>,
}

/// Cancellation is one-way. Give each new job its own token and clone it
/// for the controller and workers. No signals or process-wide state are needed.
#[derive(Clone, Debug, Default)]
pub struct Cancellation(Arc<State>);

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

    pub(crate) fn report(&self, snapshot: Progress) {
        *self.0.progress.lock().unwrap_or_else(|e| e.into_inner()) = snapshot;
    }

    pub(crate) fn advance(&self, bytes: usize) {
        let mut p = self.0.progress.lock().unwrap_or_else(|e| e.into_inner());
        p.processed = p.processed.saturating_add(bytes as u64).min(p.bytes);
    }
}
