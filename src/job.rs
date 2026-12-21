//! State shared only by workers belonging to one job.
use std::io;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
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
}

/// Cancellation is one-way. Give each new job its own token and clone it
/// for the controller and workers. No signals or process-wide state are needed.
#[derive(Clone, Debug, Default)]
pub struct Cancellation(Arc<State>);

impl Cancellation {
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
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
