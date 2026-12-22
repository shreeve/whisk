//! Compare, copy, and sync, wherever the two folders are.
//!
//! This is what a front end uses. Without a peer both folders are on this
//! computer. With one, the peer has the source or the destination.
use crate::job::Cancellation;
use crate::sync::remote::{Endpoint, RemoteReview};
use crate::sync::{self, Consent, Outcome, Request, Row, Summary};
use crate::{Skipped, Transport};
use std::io;

/// Everything that a sync would do. Nothing has changed yet.
pub enum Review {
    Local(Box<sync::Review>),
    Remote(Box<RemoteReview>),
}

/// Compare the two folders without changing anything.
pub fn compare(
    request: &Request,
    peer: Option<&Endpoint>,
    cancel: &Cancellation,
) -> io::Result<Review> {
    Ok(match peer {
        None => Review::Local(Box::new(request.compare(cancel)?)),
        Some(peer) => Review::Remote(Box::new(peer.compare(request, cancel)?)),
    })
}

/// Copy a selection to names that are free at the destination. There is
/// nothing to review, because nothing is ever replaced.
pub fn copy(
    request: &Request,
    peer: Option<&Endpoint>,
    cancel: &Cancellation,
) -> io::Result<(Outcome, Transport)> {
    match peer {
        None => Ok((request.copy(cancel)?, Transport::Local)),
        Some(peer) => peer.copy(request, cancel),
    }
}

impl Review {
    pub fn summary(&self) -> &Summary {
        match self {
            Self::Local(r) => r.summary(),
            Self::Remote(r) => r.summary(),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Local(r) => r.len(),
            Self::Remote(r) => r.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn page(&self, offset: usize, limit: usize) -> io::Result<Vec<Row>> {
        match self {
            Self::Local(r) => r.page(offset, limit),
            Self::Remote(r) => r.page(offset, limit),
        }
    }

    pub fn rows(&self) -> Box<dyn Iterator<Item = io::Result<Row>> + '_> {
        match self {
            Self::Local(r) => Box::new(r.rows()),
            Self::Remote(r) => Box::new(r.rows()),
        }
    }

    /// What this review leaves out, and why.
    pub fn skipped(&self) -> Box<dyn Iterator<Item = io::Result<Skipped>> + '_> {
        match self {
            Self::Local(r) => Box::new(r.skipped()),
            Self::Remote(r) => Box::new(r.skipped()),
        }
    }

    pub fn transport(&self) -> Transport {
        match self {
            Self::Local(_) => Transport::Local,
            Self::Remote(r) => r.transport(),
        }
    }

    /// The same review without its conflicts. Those items stay as they are.
    pub fn skip_conflicts(self, current: &Request, conflicts: usize) -> io::Result<Self> {
        Ok(match self {
            Self::Local(r) => Self::Local(Box::new(r.skip_conflicts(current, conflicts)?)),
            Self::Remote(r) => Self::Remote(Box::new(r.skip_conflicts(current, conflicts)?)),
        })
    }

    /// Make the destination match, as reviewed. An item that has changed since
    /// is copied as it is now, or left alone and listed.
    pub fn apply(self, current: &Request, consent: Consent) -> io::Result<Outcome> {
        match self {
            Self::Local(r) => r.apply(current, consent),
            Self::Remote(r) => r.apply(current, consent),
        }
    }
}
