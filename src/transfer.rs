//! Compare, copy, and sync, wherever the two folders are.
//!
//! This is what a front end uses. Without a peer both folders are on this
//! computer. With one, the peer has the source or the destination.
use crate::job::Cancellation;
use crate::sync::remote::{self, Direction, Endpoint, RemoteReview};
use crate::sync::{self, Consent, Outcome, Place, Purpose, Question, Request, Row, Summary};
use crate::{Skipped, Transport};
use std::io;
use std::path::PathBuf;

/// Everything that a sync would do. Nothing has changed yet.
pub enum Review {
    Local(Box<sync::Review>),
    Remote(Box<RemoteReview>),
}

/// The way to both folders. A command keeps one for paths that a person typed
/// and for several copies in a row. An app that lists folders itself needs only
/// [`compare`] and [`copy`].
///
/// It connects when it first needs the other computer.
pub struct Session {
    peer: Option<Endpoint>,
    connection: Option<remote::Session>,
    cancel: Cancellation,
    /// Empty folders that stand in for a missing destination.
    held: Vec<tempfile::TempDir>,
}

impl Session {
    pub fn new(peer: Option<Endpoint>, cancel: &Cancellation) -> Self {
        Self {
            peer,
            connection: None,
            cancel: cancel.clone(),
            held: Vec::new(),
        }
    }

    /// `None` if both folders are on this computer.
    fn connect(&mut self) -> io::Result<Option<&remote::Session>> {
        if let (Some(peer), None) = (&self.peer, &self.connection) {
            self.connection = Some(peer.open(&self.cancel)?);
        }
        Ok(self.connection.as_ref())
    }

    fn find(&mut self, question: Question) -> io::Result<Vec<PathBuf>> {
        let side = match question {
            Question::Destination(..) => Direction::Push,
            _ => Direction::Pull,
        };
        if self.peer.as_ref().is_some_and(|p| p.direction == side) {
            if let Some(connection) = self.connect()? {
                return connection.find(&question);
            }
        }
        question.answer(&mut self.held)
    }

    /// Items to copy, each with its folder spelled out.
    pub fn items(&mut self, typed: Vec<PathBuf>) -> io::Result<Vec<PathBuf>> {
        self.find(Question::Items(typed))
    }

    /// A folder to sync from.
    pub fn folder(&mut self, typed: PathBuf) -> io::Result<PathBuf> {
        let found = self.find(Question::Folder(typed))?;
        found.into_iter().next().ok_or_else(unanswered)
    }

    /// The folder to write to. Unless this is a preview, make it if necessary.
    pub fn destination(&mut self, typed: PathBuf, purpose: Purpose) -> io::Result<Place> {
        let found = self.find(Question::Destination(typed, purpose))?;
        let mut found = found.into_iter();
        Ok(Place {
            folder: found.next().ok_or_else(unanswered)?,
            rename: found.next().map(PathBuf::into_os_string),
        })
    }

    pub fn compare(&mut self, request: &Request) -> io::Result<Review> {
        Ok(match self.connect()? {
            Some(connection) => Review::Remote(Box::new(connection.compare(request)?)),
            None => Review::Local(Box::new(request.compare(&self.cancel)?)),
        })
    }

    pub fn copy(&mut self, request: &Request) -> io::Result<(Outcome, Transport)> {
        match self.connect()? {
            Some(connection) => connection.copy(request),
            None => Ok((request.copy(&self.cancel)?, Transport::Local)),
        }
    }
}

fn unanswered() -> io::Error {
    io::Error::other("the other computer did not find the folder")
}

/// Compare the two folders without changing anything.
pub fn compare(
    request: &Request,
    peer: Option<&Endpoint>,
    cancel: &Cancellation,
) -> io::Result<Review> {
    Session::new(peer.cloned(), cancel).compare(request)
}

/// Copy a selection to names that are free at the destination. There is
/// nothing to review, because nothing is ever replaced.
pub fn copy(
    request: &Request,
    peer: Option<&Endpoint>,
    cancel: &Cancellation,
) -> io::Result<(Outcome, Transport)> {
    Session::new(peer.cloned(), cancel).copy(request)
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

    /// Whether something that a person would expect cannot be copied.
    pub fn needs_attention(&self) -> bool {
        match self {
            Self::Local(r) => r.needs_attention(),
            Self::Remote(r) => r.needs_attention(),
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
