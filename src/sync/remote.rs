//! One remote endpoint per job. The receiver owns the review, approval,
//! private slots, and journal. Its source is a read-only, pinned peer.
//!
//! Call `Endpoint::compare(&request, &cancel)` on a worker. Present the
//! `RemoteReview` using `summary`, `rows`, and `page`. Consume the review with
//! `approve_copy(&request)` or `approve_sync(&request, consent)`. Record the
//! `RemoteApproved::id()` before `execute(&request, recovery)`; the latter
//! returns the destination's `CopyOutcome`. Recovery paths are on the receiver.
mod attrs;
mod browse;
pub use browse::{BrowseItem, PreviewRequest};
mod codec;
pub(super) mod payload;
mod source;

use super::compare::{Comparator, Comparison};
use super::scan::{Kind, Root, Siblings, Stamp};
use super::*;
use crate::ssh::engine::Connection;
pub use crate::ssh::engine::Route;
use crate::ssh::wire;
use crate::Transport;
use codec::*;
pub(super) use source::{Source, Version};
use std::ffi::OsStr;
use std::fs::File;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Arc, Mutex};

const BATCH: usize = 128;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Direction {
    Push,
    Pull,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Endpoint {
    pub host: String,
    /// A pinned login requires a numeric SSH host. Never reconnect a lost master.
    pub control: Option<PathBuf>,
    /// Matching Whisk executable supplied by the embedding application.
    pub helper: PathBuf,
    pub route: Route,
    pub direction: Direction,
}

#[derive(Clone)]
pub(super) struct Channel(Arc<Mutex<Option<Connection>>>);

impl std::fmt::Debug for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SSH session")
    }
}

impl Channel {
    fn with<T>(&self, f: impl FnOnce(&mut Connection) -> io::Result<T>) -> io::Result<T> {
        let mut guard = self.0.lock().map_err(|_| invalid())?;
        f(guard.as_mut().ok_or_else(invalid)?)
    }

    fn check(&self, tag: &[u8; 4], data: &[u8]) -> io::Result<()> {
        self.with(|io| {
            send(io, tag, data)?;
            expect(io, b"OKAY")
        })
    }

    fn finish(self) -> io::Result<()> {
        let connection = self
            .0
            .lock()
            .map_err(|_| invalid())?
            .take()
            .ok_or_else(invalid)?;
        connection.finish()
    }
}

struct Job {
    channel: Channel,
    cancel: Cancellation,
    request: Request,
    transport: Transport,
}

impl Job {
    fn current(&self, current: &Request) -> io::Result<()> {
        self.cancel.check()?;
        if self.request != *current
            || self.request.source.as_os_str() != current.source.as_os_str()
            || self.request.destination.as_os_str() != current.destination.as_os_str()
        {
            return Err(io::Error::other("remote request changed after comparison"));
        }
        Ok(())
    }
}

enum Plan {
    Pull(Box<Review>),
    Push(Box<source::Reader>, store::Store, Summary),
}

pub struct RemoteReview {
    job: Job,
    plan: Plan,
}

enum Approval {
    Pull(Box<ApprovedCopy>),
    Push(Box<source::Reader>, store::Store),
}

pub struct RemoteApproved {
    job: Job,
    id: String,
    approval: Approval,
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

    pub fn compare(&self, request: &Request, cancel: &Cancellation) -> io::Result<RemoteReview> {
        cancel.check()?;
        #[cfg(target_os = "macos")]
        let _policy = scan::inhibit_hydration()?;
        if !request.source.is_absolute() || !request.destination.is_absolute() {
            return Err(io::Error::other("remote sync requires absolute roots"));
        }
        let mut io = self.connect(cancel)?;
        let transport = io.transport()?;
        cancel.check()?;
        put_request(&mut io, self.direction, request)?;
        let channel = Channel(Arc::new(Mutex::new(Some(io))));
        let plan = match self.direction {
            Direction::Pull => {
                let source = Source::open(channel.clone(), request)?;
                Plan::Pull(Box::new(plan::build_from(request, cancel, source)?))
            }
            Direction::Push => channel.with(|io| {
                let mut reader = source::Reader::open(request, io)?;
                if &reader.serve(io, request, cancel, None)? != b"PLAN" {
                    return Err(invalid());
                }
                let summary = summary(io)?;
                let count = number(io)?;
                let mut store = store::Store::new();
                let root = Root::open(&request.source)?;
                for _ in 0..count {
                    cancel.check()?;
                    let item = get_record(io)?;
                    tree::validate(&item.row.path)?;
                    store.push(item, || {
                        let tmp = std::env::temp_dir().canonicalize()?;
                        Root::open(&tmp)?.require_outside(&root)?;
                        tempfile::tempfile_in(tmp)
                    })?;
                }
                expect(io, b"SEAL")?;
                store.finish()?;
                Ok(Plan::Push(Box::new(reader), store, summary))
            })?,
        };
        cancel.check()?;
        Ok(RemoteReview {
            job: Job {
                channel,
                cancel: cancel.clone(),
                request: request.clone(),
                transport,
            },
            plan,
        })
    }

    pub(crate) fn recovery_path(
        &self,
        destination: &Path,
        cancel: &Cancellation,
    ) -> io::Result<PathBuf> {
        if self.direction != Direction::Push || !destination.is_absolute() {
            return Err(invalid());
        }
        let mut data = Vec::new();
        put_path(&mut data, destination)?;
        let mut io = self.connect(cancel)?;
        send(&mut io, b"HOME", &data)?;
        expect(&mut io, b"PATH")?;
        let storage = path(&mut io)?;
        io.finish()?;
        Ok(storage)
    }

    fn journal_request(
        &self,
        command: &[u8; 4],
        destination: &Path,
        recovery: &Path,
        id: &str,
        cancel: &Cancellation,
    ) -> io::Result<Connection> {
        if !destination.is_absolute() || !recovery.is_absolute() {
            return Err(io::Error::other("remote recovery requires absolute paths"));
        }
        let mut data = Vec::new();
        put_path(&mut data, destination)?;
        put_path(&mut data, recovery)?;
        put_path(&mut data, Path::new(id))?;
        let mut io = self.connect(cancel)?;
        send(&mut io, command, &data)?;
        Ok(io)
    }

    /// Read a receipt after a lost acknowledgment. This never resumes a job.
    pub fn inspect_copy(
        &self,
        destination: &Path,
        recovery: &Path,
        id: &str,
    ) -> io::Result<CopyOutcome> {
        self.inspect_copy_with_cancel(destination, recovery, id, &Cancellation::default())
    }

    pub fn inspect_copy_with_cancel(
        &self,
        destination: &Path,
        recovery: &Path,
        id: &str,
        cancel: &Cancellation,
    ) -> io::Result<CopyOutcome> {
        cancel.check()?;
        if self.direction == Direction::Pull {
            return super::inspect_copy(destination, recovery, id);
        }
        let mut io = self.journal_request(b"INFO", destination, recovery, id, cancel)?;
        expect(&mut io, b"DONE")?;
        let result = codec::outcome(&mut io)?;
        io.finish()?;
        Ok(result)
    }

    /// Release the receiver's interlock only for the exact interrupted state
    /// returned by `inspect_copy`. Preserve private slots and visible entries.
    pub fn acknowledge_interrupted_copy(
        &self,
        destination: &Path,
        recovery: &Path,
        id: &str,
        inspected: &CopyOutcome,
    ) -> io::Result<()> {
        self.acknowledge_interrupted_copy_with_cancel(
            destination,
            recovery,
            id,
            inspected,
            &Cancellation::default(),
        )
    }

    pub fn acknowledge_interrupted_copy_with_cancel(
        &self,
        destination: &Path,
        recovery: &Path,
        id: &str,
        inspected: &CopyOutcome,
        cancel: &Cancellation,
    ) -> io::Result<()> {
        cancel.check()?;
        if self.direction == Direction::Pull {
            return super::acknowledge_interrupted_copy(destination, recovery, id, inspected);
        }
        let mut io = self.journal_request(b"ACK!", destination, recovery, id, cancel)?;
        put_outcome(&mut io, inspected)?;
        expect(&mut io, b"OKAY")?;
        io.finish()
    }
}

impl RemoteReview {
    fn store(&self) -> &store::Store {
        match &self.plan {
            Plan::Pull(review) => &review.records,
            Plan::Push(_, store, _) => store,
        }
    }

    pub fn summary(&self) -> &Summary {
        match &self.plan {
            Plan::Pull(review) => review.summary(),
            Plan::Push(_, _, summary) => summary,
        }
    }

    pub fn transport(&self) -> Transport {
        self.job.transport
    }
    pub fn len(&self) -> usize {
        self.store().len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn spilled(&self) -> bool {
        self.store().spilled()
    }

    pub fn page(&self, offset: usize, limit: usize) -> io::Result<Vec<Row>> {
        Ok(self
            .store()
            .page(offset, limit.min(1024))?
            .into_iter()
            .map(|r| r.row)
            .collect())
    }

    pub fn rows(&self) -> impl Iterator<Item = io::Result<Row>> + '_ {
        records(self.store()).map(|r| r.map(|item| item.row))
    }

    pub fn approve_copy(self, current: &Request) -> io::Result<RemoteApproved> {
        self.approve(current, None)
    }

    pub fn approve_sync(
        self,
        current: &Request,
        consent: SyncAuthorization,
    ) -> io::Result<RemoteApproved> {
        self.approve(current, Some(consent))
    }

    fn approve(
        self,
        current: &Request,
        consent: Option<SyncAuthorization>,
    ) -> io::Result<RemoteApproved> {
        self.job.current(current)?;
        let (id, approval) = match self.plan {
            Plan::Pull(review) => {
                let approved = approve(*review, current, consent)?;
                (approved.id().to_owned(), Approval::Pull(Box::new(approved)))
            }
            Plan::Push(reader, store, _) => {
                let id = self.job.channel.with(|io| {
                    if let Some(auth) = consent {
                        let mut data = vec![auth.quiescent.into(), auth.confirm_empty.into()];
                        data.extend_from_slice(&(auth.deletions as u64).to_be_bytes());
                        send(io, b"AUTH", &data)?;
                    } else {
                        send(io, b"COPY", &[])?;
                    }
                    expect(io, b"JOB!")?;
                    let bytes = wire::read::<32>(io)?;
                    if !bytes.iter().all(u8::is_ascii_hexdigit) {
                        return Err(invalid());
                    }
                    String::from_utf8(bytes.to_vec()).map_err(io::Error::other)
                })?;
                (id, Approval::Push(reader, store))
            }
        };
        self.job.cancel.check()?;
        Ok(RemoteApproved {
            job: self.job,
            id,
            approval,
        })
    }
}

fn approve(
    review: Review,
    request: &Request,
    consent: Option<SyncAuthorization>,
) -> io::Result<ApprovedCopy> {
    match consent {
        Some(consent) => review.approve_sync(request, consent),
        None => review.approve_copy(request),
    }
}

impl RemoteApproved {
    pub(crate) fn prepare_recovery(&self) -> io::Result<PathBuf> {
        self.job.cancel.check()?;
        if !matches!(self.approval, Approval::Push(..)) {
            return Err(invalid());
        }
        self.job.channel.with(|io| {
            send(io, b"HOME", &[])?;
            expect(io, b"PATH")?;
            path(io)
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn execute(self, current: &Request, recovery: &Path) -> io::Result<CopyOutcome> {
        self.job.current(current).map_err(unpublished)?;
        if !recovery.is_absolute() {
            return Err(unpublished(io::Error::other(
                "expected absolute recovery directory",
            )));
        }
        #[cfg(target_os = "macos")]
        let _policy = scan::inhibit_hydration().map_err(unpublished)?;
        let channel = self.job.channel;
        let cancel = &self.job.cancel;
        let outcome = match self.approval {
            Approval::Pull(approved) => {
                channel.check(b"EXEC", &[]).map_err(unpublished)?;
                let result = approved.execute(current, recovery)?;
                channel.check(b"STOP", &[])?;
                result
            }
            Approval::Push(mut reader, store) => channel.with(|io| {
                let mut data = self.id.as_bytes().to_vec();
                put_path(&mut data, recovery)?;
                send(io, b"EXEC", &data)?;
                // The writer prepares hard-link leaders ahead of the rest of
                // each file batch. Within each class requests stay in review
                // order, so four forward-only cursors suffice even after spill.
                let mut cursors = std::array::from_fn::<_, 4, _>(|_| records(&store));
                let mut authorize = |path: &Path, stamp: &Stamp| {
                    let index = match stamp.kind {
                        Kind::Dir => 0,
                        Kind::File if stamp.links > 1 => 1,
                        Kind::File => 2,
                        Kind::Link => 3,
                        _ => return Err(invalid()),
                    };
                    for item in cursors[index].by_ref() {
                        cancel.check()?;
                        let item = item?;
                        if mutation::private_slot(&item)
                            && item.row.path.as_os_str() == path.as_os_str()
                            && item.source.as_ref() == Some(stamp)
                        {
                            return Ok(());
                        }
                    }
                    Err(invalid())
                };
                match &reader.serve(io, current, cancel, Some(&mut authorize))? {
                    b"DONE" => codec::outcome(io),
                    b"NONE" => Err(unpublished_reply(io, &self.id)?),
                    _ => Err(invalid()),
                }
            })?,
        };
        channel.finish()?;
        if !outcome.complete() {
            return Err(io::Error::other("receiver did not confirm publication"));
        }
        Ok(outcome)
    }
}

// Only a complete reply for this EXEC can retire the controller's locator.
fn unpublished_reply(io: &mut impl io::Read, id: &str) -> io::Result<io::Error> {
    if wire::read::<32>(io)? != id.as_bytes() {
        return Err(invalid());
    }
    let cancelled = flag(io)?;
    let detail = wire::failure(io)?;
    Ok(unpublished(if cancelled {
        io::Error::new(io::ErrorKind::Interrupted, detail)
    } else {
        detail
    }))
}

#[test]
fn a_clean_stop_requires_the_complete_matching_reply() {
    let id = "a".repeat(32);
    let mut reply = id.as_bytes().to_vec();
    reply.push(1);
    wire::path(&mut reply, OsStr::new("job cancelled")).unwrap();
    for n in 0..reply.len() {
        assert!(unpublished_reply(&mut &reply[..n], &id).is_err());
    }
    assert!(unpublished_reply(&mut &reply[..], &"b".repeat(32)).is_err());
    let e = unpublished_reply(&mut &reply[..], &id).unwrap();
    assert!(is_unpublished(&e));
    assert_eq!(e.kind(), io::ErrorKind::Interrupted);
    assert!(e.to_string().contains("job cancelled"));
}

fn receiver(channel: &Channel, req: &Request, cancel: &Cancellation) -> io::Result<()> {
    let source = Source::open(channel.clone(), req)?;
    let review = plan::build_from(req, cancel, source)?;
    let consent = channel.with(|io| {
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
        io.write_all(&data)?;
        send(io, b"SEAL", &[])?;
        let Some(command) = review_command(io)? else {
            return Ok(None);
        };
        match &command {
            b"COPY" => Ok(Some(None)),
            b"AUTH" => Ok(Some(Some(SyncAuthorization {
                quiescent: flag(io)?,
                confirm_empty: flag(io)?,
                deletions: number(io)? as usize,
            }))),
            _ => Err(invalid()),
        }
    })?;
    let Some(consent) = consent else {
        return Ok(());
    };
    let approved = approve(review, req, consent)?;
    let recovery = channel.with(|io| {
        send(io, b"JOB!", approved.id().as_bytes())?;
        let prepared = match &tag(io)? {
            b"HOME" => {
                let storage = approved.prepare_recovery()?;
                send_path(io, &storage)?;
                expect(io, b"EXEC")?;
                Some(storage)
            }
            b"EXEC" => None,
            _ => return Err(invalid()),
        };
        if wire::read::<32>(io)? != approved.id().as_bytes() {
            return Err(invalid());
        }
        let storage = path(io)?;
        if prepared.is_some_and(|p| p.as_os_str() != storage.as_os_str()) {
            return Err(invalid());
        }
        Ok(storage)
    })?;
    let id = approved.id().to_owned();
    match approved.execute(req, &recovery) {
        Ok(outcome) => channel.with(|io| put_outcome(io, &outcome)),
        Err(e) if is_unpublished(&e) => channel.with(|io| {
            let mut data = id.into_bytes();
            data.push(u8::from(e.kind() == io::ErrorKind::Interrupted));
            wire::path(&mut data, OsStr::new(&e.to_string()))?;
            send(io, b"NONE", &data)
        }),
        Err(e) => Err(e),
    }
}

fn send_path(io: &mut Connection, storage: &Path) -> io::Result<()> {
    let mut data = Vec::new();
    put_path(&mut data, storage)?;
    send(io, b"PATH", &data)
}

fn serve(channel: &Channel) -> io::Result<()> {
    let cancel = Cancellation::default();
    let command = channel.with(tag)?;
    if &command == b"HOME" {
        return channel.with(|io| {
            let dst = path(io)?;
            if !dst.is_absolute() {
                return Err(invalid());
            }
            let storage = journal::peer_storage(&dst, &Root::open(&dst)?, None)?;
            send_path(io, &storage)
        });
    }
    if matches!(&command, b"BROW" | b"LOOK") {
        return channel.with(|io| browse::serve(io, &command, &cancel));
    }
    if matches!(&command, b"INFO" | b"ACK!") {
        return channel.with(|io| {
            let dst = path(io)?;
            let recovery = path(io)?;
            let id = path(io)?;
            let id = id.to_str().ok_or_else(invalid)?;
            if !dst.is_absolute() || !recovery.is_absolute() {
                return Err(invalid());
            }
            if &command == b"INFO" {
                return put_outcome(io, &super::inspect_copy(&dst, &recovery, id)?);
            }
            expect(io, b"DONE")?;
            let inspected = codec::outcome(io)?;
            super::acknowledge_interrupted_copy(&dst, &recovery, id, &inspected)?;
            send(io, b"OKAY", &[])
        });
    }
    if &command != b"SYNC" {
        return Err(invalid());
    }
    let (direction, req) = channel.with(request)?;
    if !req.source.is_absolute() || !req.destination.is_absolute() {
        return Err(invalid());
    }
    match direction {
        Direction::Push => receiver(channel, &req, &cancel),
        Direction::Pull => channel.with(|io| {
            let mut reader = source::Reader::open(&req, io)?;
            match &reader.serve(io, &req, &cancel, None)? {
                b"QUIT" => return Ok(()),
                b"EXEC" => (),
                _ => return Err(invalid()),
            }
            send(io, b"OKAY", &[])?;
            if &reader.serve(io, &req, &cancel, Some(&mut |_, _| Ok(())))? != b"STOP" {
                return Err(invalid());
            }
            send(io, b"OKAY", &[])
        }),
    }
}

pub(crate) fn peer() -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let _policy = scan::inhibit_hydration()?;
    let channel = Channel(Arc::new(Mutex::new(Some(Connection::accept()?))));
    if let Err(e) = serve(&channel) {
        let _ = channel.with(|io| wire::fail(io, &e));
        return Err(e);
    }
    channel.finish()
}
