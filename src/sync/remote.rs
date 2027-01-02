//! Compare and sync with a folder on another computer.
//!
//! Whisk runs at both ends of one SSH connection. The end with the
//! destination compares, keeps the review, and writes. The end with the
//! source only answers questions about the folder that it offered. A pull and
//! a push differ in which of the two ends the person sits at.
mod attrs;
mod browse;
mod codec;
mod listing;
mod pass;
mod source;
mod stream;

pub use crate::ssh::Route;
pub use browse::{BrowseItem, PreviewRequest};
pub(super) use listing::Far;
pub(super) use source::Source;

use super::approve::Approval;
use super::place::{Question, Renamed};
use super::scan::{Keeps, Kind, Root, Stamp};
use super::*;
use crate::awake::Awake;
use crate::job::Progress;
use crate::ssh::{wire, Connection};
use crate::{Skipped, Transport};
use codec::*;
use std::ffi::OsStr;
use std::fs::File;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Direction {
    Push,
    Pull,
}

/// Another computer, and how to reach it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Endpoint {
    pub host: String,
    /// The socket of a login that the caller already checked. It requires a
    /// numeric host, and a login that went away is never replaced.
    pub control: Option<PathBuf>,
    /// This version of the `whisk-engine` program, to send if necessary.
    pub helper: PathBuf,
    pub route: Route,
    pub direction: Direction,
}

/// The connection, shared by a review and the comparison that made it.
#[derive(Clone)]
pub(super) struct Channel(Arc<Mutex<Option<Connection>>>);

impl std::fmt::Debug for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SSH session")
    }
}

impl Channel {
    fn new(io: Connection) -> Self {
        Self(Arc::new(Mutex::new(Some(io))))
    }

    fn with<T>(&self, f: impl FnOnce(&mut Connection) -> io::Result<T>) -> io::Result<T> {
        let mut guard = self.0.lock().map_err(|_| invalid())?;
        f(guard.as_mut().ok_or_else(invalid)?)
    }

    /// Close the connection, unless a session keeps it for another job.
    fn finish(self) -> io::Result<()> {
        let Some(last) = Arc::into_inner(self.0) else {
            return Ok(());
        };
        let io = last.into_inner().map_err(|_| invalid())?;
        io.ok_or_else(invalid)?.finish()
    }
}

enum Plan {
    /// This computer has the destination, and the review.
    Pull(Box<Review>),
    /// The other computer does, and sent a copy of its review.
    Push(Box<Root>, Received),
}

/// A review made on the other computer.
struct Received {
    records: store::Store,
    summary: Summary,
    unread: Vec<Skipped>,
}

/// A connection that can answer questions about paths and run several jobs.
pub struct Session {
    channel: Channel,
    transport: Transport,
    direction: Direction,
    cancel: Cancellation,
}

pub struct RemoteReview {
    channel: Channel,
    cancel: Cancellation,
    request: Request,
    transport: Transport,
    plan: Plan,
    /// The connection has to last until the person decides.
    _awake: Awake,
}

impl Endpoint {
    fn connect(&self, cancel: &Cancellation) -> io::Result<Connection> {
        Connection::open(
            &self.host,
            self.control.as_deref(),
            &self.helper,
            self.route,
            cancel,
        )
        .or_else(|e| {
            cancel.check()?;
            Err(e)
        })
    }

    pub fn open(&self, cancel: &Cancellation) -> io::Result<Session> {
        let io = self.connect(cancel)?;
        Ok(Session {
            transport: io.transport(),
            channel: Channel::new(io),
            direction: self.direction,
            cancel: cancel.clone(),
        })
    }
}

impl Session {
    /// Ask the other computer where typed paths lead.
    pub(crate) fn find(&self, question: &Question) -> io::Result<Vec<PathBuf>> {
        let answer = self.channel.with(|io| {
            put_question(io, question)?;
            expect(io, b"HERE")?;
            paths(io)
        });
        self.cancel.check()?;
        answer
    }

    pub fn compare(&self, request: &Request) -> io::Result<RemoteReview> {
        let cancel = &self.cancel;
        cancel.check()?;
        #[cfg(target_os = "macos")]
        let _policy = scan::inhibit_hydration()?;
        raise_file_limit();
        if !request.source.is_absolute() || !request.destination.is_absolute() {
            return Err(io::Error::other("remote sync requires absolute paths"));
        }
        let awake = Awake::begin();
        let channel = self.channel.clone();
        let compared = match self.direction {
            Direction::Pull => channel
                .with(|io| put_request(io, self.direction, request))
                .and_then(|()| Source::open(channel.clone(), request))
                .and_then(|source| plan::build_from(request, cancel, source))
                .map(|review| Plan::Pull(Box::new(review))),
            Direction::Push => {
                let root = Box::new(Root::open(&request.source)?);
                channel.with(|io| {
                    put_request(io, self.direction, request)?;
                    source::offer(io, &root, request)?;
                    let command = answer(io, &root, request, cancel)?;
                    Ok(Plan::Push(root, receive_plan(io, command, cancel)?))
                })
            }
        };
        cancel.check()?;
        Ok(RemoteReview {
            channel,
            cancel: cancel.clone(),
            request: request.clone(),
            transport: self.transport,
            plan: compared?,
            _awake: awake,
        })
    }

    /// Copy a selection to names that are free at the destination, in one pass
    /// and without a review. Anything left out is listed.
    pub fn copy(&self, request: &Request) -> io::Result<(Outcome, Transport)> {
        if request.mode != Mode::Copy || request.scope == Scope::All {
            return Err(io::Error::other("Copy needs a selection"));
        }
        // The computer with the destination makes room for a new name.
        let renamed = match self.direction {
            Direction::Push => None,
            Direction::Pull => Renamed::begin(request)?,
        };
        let copy = |request: &Request| self.compare(request)?.run(request, Approval::New);
        let outcome = match renamed {
            None => copy(request),
            Some((inner, renamed)) => renamed.finish(copy(&inner)),
        };
        Ok((outcome?, self.transport))
    }
}

impl RemoteReview {
    fn store(&self) -> &store::Store {
        match &self.plan {
            Plan::Pull(review) => &review.records,
            Plan::Push(_, received) => &received.records,
        }
    }

    pub fn summary(&self) -> &Summary {
        match &self.plan {
            Plan::Pull(review) => review.summary(),
            Plan::Push(_, received) => &received.summary,
        }
    }

    pub fn transport(&self) -> Transport {
        self.transport
    }

    pub fn len(&self) -> usize {
        self.store().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn page(&self, offset: usize, limit: usize) -> io::Result<Vec<Row>> {
        super::page(self.store(), offset, limit)
    }

    pub fn rows(&self) -> impl Iterator<Item = io::Result<Row>> + '_ {
        records(self.store()).map(|r| r.map(|item| item.row))
    }

    pub fn skipped(&self) -> impl Iterator<Item = io::Result<crate::Skipped>> + '_ {
        super::skipped(self.store(), self.unread())
    }

    fn unread(&self) -> &[Skipped] {
        match &self.plan {
            Plan::Pull(review) => &review.unread,
            Plan::Push(_, received) => &received.unread,
        }
    }

    /// The same review without its conflicts. Those items stay as they are.
    pub fn skip_conflicts(mut self, current: &Request, conflicts: usize) -> io::Result<Self> {
        self.request.confirm(current, &self.cancel)?;
        if conflicts == 0 || conflicts != self.summary().conflicts {
            return Err(io::Error::other("conflict count does not match the review"));
        }
        self.plan = match self.plan {
            Plan::Pull(review) => Plan::Pull(Box::new(review.skip_conflicts(current, conflicts)?)),
            Plan::Push(root, ..) => self.channel.with(|io| {
                send(io, b"SKIP", &(conflicts as u64).to_be_bytes())?;
                let command = Some(tag(io)?);
                Ok(Plan::Push(root, receive_plan(io, command, &self.cancel)?))
            })?,
        };
        Ok(self)
    }

    /// Apply this review in one pass. An item that has changed since is copied
    /// as it is now, or left alone and listed.
    pub fn apply(self, current: &Request, consent: Consent) -> io::Result<Outcome> {
        self.run(current, Approval::Sync(consent))
    }

    fn run(self, current: &Request, approval: Approval) -> io::Result<Outcome> {
        self.request.confirm(current, &self.cancel)?;
        #[cfg(target_os = "macos")]
        let _policy = scan::inhibit_hydration()?;
        let cancel = &self.cancel;
        let plan = self.plan;
        let outcome = self.channel.with(|io| match plan {
            Plan::Pull(review) => {
                let approved = review.approve(current, approval)?;
                send(io, b"PASS", &[])?;
                pass::receive(&approved, io)
            }
            Plan::Push(
                root,
                Received {
                    records: store,
                    summary,
                    ..
                },
            ) => {
                let mut count = 0;
                for item in records(&store) {
                    let action = item?.row.action;
                    count += usize::from(!matches!(
                        action,
                        Action::Keep | Action::Protect | Action::Skip
                    ));
                }
                put_approval(io, approval, &summary)?;
                pass::send(&root, io, current, cancel, (count, summary.bytes_to_copy))?;
                expect(io, b"DONE")?;
                codec::outcome(io)
            }
        });
        cancel.check()?;
        let outcome = outcome?;
        self.channel.finish()?;
        Ok(outcome)
    }
}

/// Answer the receiver's comparison, until it asks for something else. It
/// closes the connection when the person leaves the review.
fn answer(
    io: &mut Connection,
    root: &Root,
    req: &Request,
    cancel: &Cancellation,
) -> io::Result<Option<[u8; 4]>> {
    loop {
        cancel.check()?;
        let command = review_command(io)?;
        match command.as_ref().map(|c| &c[..]) {
            Some(b"PROG") => progress(io, cancel)?,
            Some(b"TREE") => listing::serve(root, io, req, cancel)?,
            Some(b"PING") => {
                root.still_there()?;
                send(io, b"OKAY", &[])?;
            }
            _ => return Ok(command),
        }
    }
}

fn progress(io: &mut Connection, cancel: &Cancellation) -> io::Result<()> {
    cancel.report(Progress {
        items: number(io)? as usize,
        ..Progress::default()
    });
    Ok(())
}

fn send_plan(io: &mut Connection, review: &Review) -> io::Result<()> {
    let mut data = Vec::new();
    put_summary(&mut data, review.summary());
    data.extend_from_slice(&(review.len() as u64).to_be_bytes());
    send(io, b"PLAN", &data)?;
    data.clear();
    for item in records(&review.records) {
        store::encode(&mut data, &item?)?;
        if data.len() >= 64 * 1024 {
            io.write_all(&data)?;
            data.clear();
        }
    }
    put_skipped(&mut data, &review.unread)?;
    io.write_all(&data)?;
    send(io, b"SEAL", &[])
}

fn receive_plan(
    io: &mut Connection,
    command: Option<[u8; 4]>,
    cancel: &Cancellation,
) -> io::Result<Received> {
    if command != Some(*b"PLAN") {
        return Err(invalid());
    }
    let summary = summary(io)?;
    let mut records = store::Store::new();
    for _ in 0..number(io)? {
        cancel.check()?;
        let item = get_record(io)?;
        scan::check_path(&item.row.path)?;
        records.push(item, tempfile::tempfile)?;
    }
    let unread = codec::skipped(io)?;
    expect(io, b"SEAL")?;
    records.finish()?;
    Ok(Received {
        records,
        summary,
        unread,
    })
}

/// The other end of a push. Compare, show the review, and apply it if asked.
fn receive(channel: &Channel, req: &Request, cancel: &Cancellation) -> io::Result<()> {
    let outcome = match Renamed::begin(req)? {
        None => review(channel, req, cancel)?,
        Some((inner, renamed)) => {
            let result = review(channel, &inner, cancel);
            let left = result.as_ref().is_ok_and(Option::is_none);
            let outcome = renamed.finish(result.map(Option::unwrap_or_default))?;
            (!left).then_some(outcome)
        }
    };
    match outcome {
        None => Ok(()),
        Some(outcome) => channel.with(|io| put_outcome(io, &outcome)),
    }
}

/// `None` if the person left the review.
fn review(channel: &Channel, req: &Request, cancel: &Cancellation) -> io::Result<Option<Outcome>> {
    let source = Source::open(channel.clone(), req)?;
    let mut review = plan::build_from(req, cancel, source)?;
    loop {
        let command = channel.with(|io| {
            send_plan(io, &review)?;
            review_command(io)
        })?;
        match command.as_ref().map(|c| &c[..]) {
            None => return Ok(None),
            Some(b"SKIP") => {
                let conflicts = channel.with(number)? as usize;
                review = review.skip_conflicts(req, conflicts)?;
            }
            Some(b"PASS") => {
                let approval = channel.with(|io| get_approval(io, review.summary()))?;
                let approved = review.approve(req, approval)?;
                return channel.with(|io| pass::receive(&approved, io)).map(Some);
            }
            _ => return Err(invalid()),
        }
    }
}

/// Answer until the other end closes the connection.
fn respond(channel: &Channel) -> io::Result<()> {
    let cancel = Cancellation::default();
    let mut held = Vec::new();
    while let Some(command) = channel.with(review_command)? {
        match &command {
            b"BROW" | b"LOOK" => channel.with(|io| browse::serve(io, &command, &cancel))?,
            b"FIND" => channel.with(|io| {
                let mut data = Vec::new();
                put_paths(&mut data, &question(io)?.answer(&mut held)?)?;
                send(io, b"HERE", &data)
            })?,
            b"SYNC" => sync(channel, &cancel)?,
            _ => return Err(invalid()),
        }
    }
    Ok(())
}

fn sync(channel: &Channel, cancel: &Cancellation) -> io::Result<()> {
    let _awake = Awake::begin();
    let (direction, req) = channel.with(request)?;
    if !req.source.is_absolute() || !req.destination.is_absolute() {
        return Err(invalid());
    }
    if direction == Direction::Push {
        return receive(channel, &req, cancel);
    }
    channel.with(|io| {
        let root = Root::open(&req.source)?;
        source::offer(io, &root, &req)?;
        match answer(io, &root, &req, cancel)?.as_ref().map(|c| &c[..]) {
            None => Ok(()),
            Some(b"PASS") => pass::send(&root, io, &req, cancel, (0, 0)),
            _ => Err(invalid()),
        }
    })
}

/// Run the other end, as `whisk-engine` does when SSH starts it.
pub(crate) fn serve() -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let _policy = scan::inhibit_hydration()?;
    raise_file_limit();
    let channel = Channel::new(Connection::accept()?);
    if let Err(e) = respond(&channel) {
        let _ = channel.with(|io| wire::fail(io, &e));
        return Err(e);
    }
    channel.finish()
}
