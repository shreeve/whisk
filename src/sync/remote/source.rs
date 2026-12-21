//! Source-side RPCs are relative to a single pinned descriptor. A non-root
//! parent must have appeared in a completed listing of its own parent.
use super::*;
use crate::job::{Phase, Progress};
use crate::ssh::wire;
use payload::Staged;
use std::collections::{HashMap, HashSet};
use std::os::unix::fs::FileExt;

type Authorize<'a> = dyn FnMut(&Path, &Stamp) -> io::Result<()> + 'a;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(in crate::sync) enum Version {
    Missing,
    Present,
    Edited,
}

impl Version {
    pub(in crate::sync) fn strict(self) -> io::Result<bool> {
        match self {
            Self::Missing => Ok(false),
            Self::Present => Ok(true),
            Self::Edited => Err(io::Error::other("regular file edited during copy")),
        }
    }
}

// The peer can start replying as soon as it sees the first DATA. Bound the
// entire write, including tags and record lengths, before waiting for replies.
fn data_commands(data: &mut Vec<u8>, requests: &[(&Path, &Stamp, usize)]) -> io::Result<usize> {
    data.clear();
    let mut count = 0;
    for &(path, stamp, _) in requests.iter().take(BATCH) {
        let start = data.len();
        data.extend_from_slice(b"DATA");
        put_entry(data, path, stamp)?;
        if data.len() > 32 * 1024 {
            data.truncate(start);
            if start == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "oversized DATA request",
                ));
            }
            break;
        }
        count += 1;
    }
    Ok(count)
}

// Claim a request, its result slot, and its complete response under the
// same lock. A failed parser ends the stream. All completed writes remain
// addressable in request order even if a later worker finishes first.
fn receive_small(
    io: &mut Connection,
    requests: &[(&Path, &Stamp, usize)],
    stage: (&File, Option<&tree::Branch>),
    verify: bool,
    cancel: &Cancellation,
    results: &mut [Staged],
) -> io::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let stopped = AtomicBool::new(false);
    let queue = Mutex::new((Some(io), requests.iter().zip(results)));
    let receive = || -> io::Result<()> {
        #[cfg(target_os = "macos")]
        let _policy = scan::inhibit_hydration()?;
        let mut small = payload::Small::default();
        loop {
            let mut guard = queue.lock().map_err(|_| invalid())?;
            if stopped.load(Ordering::Acquire) {
                return Ok(());
            }
            let (reader, jobs) = &mut *guard;
            let Some(io) = reader.take() else {
                return Ok(());
            };
            let Some((&(path, stamp, index), output)) = jobs.next() else {
                return Ok(());
            };
            cancel.check()?;
            let reply = small.receive(io, path, stamp, verify, cancel)?;
            *reader = Some(io);
            // Keep at most one large attribute block or fork in flight.
            if !reply.1.as_ref().is_some_and(|frame| frame.attrs.large()) {
                drop(guard);
            }
            let (dir, slot) = tree::slot(stage.0, stage.1, path, index)?;
            *output = small.install(reply, stamp, &dir, &slot, cancel)?;
        }
    };
    let run = || {
        let result = receive();
        if result.is_err() {
            stopped.store(true, Ordering::Release);
        }
        result
    };
    std::thread::scope(|scope| {
        let mut workers = Vec::with_capacity(3);
        for _ in 0..3 {
            workers.push(std::thread::Builder::new().spawn_scoped(scope, run)?);
        }
        let mut status = run();
        for worker in workers {
            let result = worker
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("receiver worker panicked")));
            status = status.and(result);
        }
        status
    })
}

pub(super) struct Reader {
    root: Root,
    directories: tree::Tree,
    open: Option<(File, Stamp, PathBuf)>,
    compare: Comparator,
    buffer: Vec<u8>,
}

// Boot identity is used only for detecting loopback aliases. A matching
// boot requires a second descriptor lookup and a physical ancestry check.
fn boot() -> io::Result<OsString> {
    #[cfg(target_os = "linux")]
    let value = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?
        .trim()
        .to_owned();
    #[cfg(target_os = "macos")]
    let value = {
        let mut value = [0u8; 64];
        let mut len = value.len();
        // SAFETY: the name is terminated; sysctl writes at most len bytes.
        if unsafe {
            libc::sysctlbyname(
                b"kern.bootsessionuuid\0".as_ptr().cast(),
                value.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        std::str::from_utf8(&value[..len])
            .map_err(io::Error::other)?
            .trim_end_matches('\0')
            .to_owned()
    };
    if value.len() != 36 {
        return Err(invalid());
    }
    Ok(value.into())
}

// Borrow the approved names once per phase. A linear scan per file makes
// version checks quadratic on large explicit selections.
struct ScopeIndex<'a> {
    selected: Option<HashSet<&'a OsStr>>,
    excluded: HashSet<&'a OsStr>,
}

impl<'a> ScopeIndex<'a> {
    fn new(req: &'a Request) -> Self {
        Self {
            selected: match &req.scope {
                Scope::All => None,
                Scope::Selected(names) => Some(names.iter().map(OsString::as_os_str).collect()),
            },
            excluded: req.excluded.iter().map(OsString::as_os_str).collect(),
        }
    }
    fn check(&self, path: &Path) -> io::Result<()> {
        tree::validate(path)?;
        if let Some(names) = &self.selected {
            if !names.contains(path.iter().next().ok_or_else(invalid)?) {
                return Err(invalid());
            }
        }
        if !self.excluded.is_empty() && path.iter().any(|n| self.excluded.contains(n)) {
            return Err(invalid());
        }
        Ok(())
    }
}

// Each endpoint computes the same ordered batch. Keep large reads sequential
// and overlap independent descriptor and metadata work within small batches.
fn hashes(
    comparator: &mut Comparator,
    dir: &File,
    jobs: &[(&OsStr, &Stamp)],
    round: usize,
    local_stamps: bool,
    cancel: &Cancellation,
) -> io::Result<Vec<u128>> {
    let mut results = vec![0; jobs.len()];
    let run = |c: &mut Comparator, inputs: &[(&OsStr, &Stamp)], output: &mut [u128]| {
        for (&(name, stamp), value) in inputs.iter().zip(output) {
            cancel.check()?;
            if round == 3 {
                // Only a local listing can supply the negative hint.
                *value = if local_stamps && stamp.plain {
                    if stamp.kind != Kind::File || scan::lookup(dir, name)? != *stamp {
                        return Err(invalid());
                    }
                    attrs::plain_digest()
                } else {
                    metadata_digest(dir, name, stamp, cancel)?
                };
            } else {
                let (range, _) = compare::rounds(stamp.size).nth(round).ok_or_else(invalid)?;
                let file = scan::open_regular(dir, name, stamp)?;
                *value = c.digest(|buf, off| file.read_at(buf, off), range, cancel)?;
                scan::check_regular(dir, name, &file, stamp)?;
            }
        }
        Ok(())
    };
    if jobs.len() < 32 || (round != 3 && jobs.iter().any(|(_, s)| s.size > 1024 * 1024)) {
        run(comparator, jobs, &mut results)?;
    } else {
        std::thread::scope(|scope| -> io::Result<()> {
            let width = jobs.len().div_ceil(4);
            let mut chunks = jobs.chunks(width).zip(results.chunks_mut(width));
            let (first, out) = chunks.next().unwrap();
            let mut workers = Vec::with_capacity(3);
            for (inputs, output) in chunks {
                workers.push(std::thread::Builder::new().spawn_scoped(scope, move || {
                    #[cfg(target_os = "macos")]
                    let _policy = scan::inhibit_hydration()?;
                    run(&mut Comparator::default(), inputs, output)
                })?);
            }
            run(comparator, first, out)?;
            for worker in workers {
                worker
                    .join()
                    .map_err(|_| io::Error::other("peer comparison worker panicked"))??;
            }
            Ok(())
        })?;
    }
    Ok(results)
}

fn metadata_digest(
    dir: &File,
    name: &OsStr,
    stamp: &Stamp,
    cancel: &Cancellation,
) -> io::Result<u128> {
    use xxhash_rust::xxh3::Xxh3Default;
    struct Digest<'a>(Xxh3Default, &'a Cancellation);
    impl Write for Digest<'_> {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if self.1.check().is_err() {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            self.0.update(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut digest = Digest(Xxh3Default::new(), cancel);
    cancel.check()?;
    if let Some(file) = payload::metadata_file(dir, name, stamp)? {
        attrs::send(&mut digest, &file)?;
        if stamp.kind == Kind::File {
            // check_regular already revalidates both the descriptor and name.
            scan::check_regular(dir, name, &file, stamp)?;
            return Ok(digest.0.digest128());
        }
    }
    if scan::lookup(dir, name)? != *stamp {
        return Err(invalid());
    }
    Ok(digest.0.digest128())
}

impl Reader {
    pub(super) fn open(req: &Request, io: &mut Connection) -> io::Result<Self> {
        let root = Root::open(&req.source)?;
        let mut data = vec![plan::precise_times(&root.fd).into()];
        wire::path(&mut data, &boot()?)?;
        put_entry(&mut data, &req.source, &root.initial)?;
        send(io, b"ROOT", &data)?;
        Ok(Self {
            root,
            directories: tree::Tree::default(),
            open: None,
            compare: Comparator::default(),
            buffer: vec![0; payload::BLOCK],
        })
    }

    fn list(
        &mut self,
        io: &mut Connection,
        scope: &ScopeIndex<'_>,
        cancel: &Cancellation,
        loopback: Option<&Path>,
    ) -> io::Result<()> {
        if self.open.is_some() {
            return Err(invalid());
        }
        let (path, stamp) = entry(io)?;
        let path = if path == Path::new(".") {
            PathBuf::new()
        } else {
            scope.check(&path)?;
            let parent = self.directories.parent(&self.root, &path)?;
            if scan::lookup(&parent, path.file_name().unwrap())? != stamp {
                return Err(invalid());
            }
            path
        };
        let listing = self.root.list_sorted(&path, &stamp, cancel, &|| {
            if let Some(destination) = loopback {
                let temp = std::env::temp_dir().canonicalize()?;
                Root::open(&temp)?.require_outside(&Root::open(destination)?)?;
            }
            self.root.scratch()
        })?;
        let count = listing.entries.len() as u64;
        listing.entries.chunks(BATCH, |chunk| {
            cancel.check()?;
            let mut data = vec![chunk.len() as u8];
            for (name, child) in chunk {
                if child.kind == Kind::Dir {
                    self.directories.remember(&path.join(name), child)?;
                }
                put_entry(&mut data, Path::new(name), child)?;
            }
            send(io, b"ROWS", &data)
        })?;
        scan::check_dir(&listing.dir, &stamp)?;
        self.open = Some((listing.dir, stamp, path));
        send(io, b"LAST", &count.to_be_bytes())
    }

    fn hashes(
        &mut self,
        io: &mut Connection,
        scope: &ScopeIndex<'_>,
        cancel: &Cancellation,
    ) -> io::Result<()> {
        let (dir, stamp, path) = self.open.as_ref().ok_or_else(invalid)?;
        let [round, count] = wire::read(io)?;
        if count == 0 || count as usize > BATCH || round > 3 {
            return Err(invalid());
        }
        let mut entries = Vec::with_capacity(count as usize);
        for _ in 0..count {
            cancel.check()?;
            let index = wire::read::<1>(io)?[0];
            let (name, item) = entry(io)?;
            scan::check_name(name.as_os_str())?;
            scope.check(&path.join(&name))?;
            entries.push((index, name, item));
        }
        let jobs: Vec<_> = entries.iter().map(|(_, n, s)| (n.as_os_str(), s)).collect();
        let digests = hashes(&mut self.compare, dir, &jobs, round.into(), false, cancel)?;
        let mut data = vec![round, count];
        for ((index, _, _), digest) in entries.into_iter().zip(digests) {
            data.push(index);
            data.extend_from_slice(&digest.to_be_bytes());
        }
        scan::check_dir(dir, stamp)?;
        send(io, b"HASH", &data)
    }

    pub(super) fn serve(
        &mut self,
        io: &mut Connection,
        req: &Request,
        cancel: &Cancellation,
        mut authorize: Option<&mut Authorize<'_>>,
    ) -> io::Result<[u8; 4]> {
        let scope = ScopeIndex::new(req);
        loop {
            cancel.check()?;
            let command = if !io.is_client() && authorize.is_none() && self.open.is_none() {
                let Some(command) = review_command(io)? else {
                    return Ok(*b"QUIT");
                };
                command
            } else {
                tag(io)?
            };
            cancel.check()?;
            self.root.check_identity()?;
            match &command {
                b"PROG" if io.is_client() => {
                    let phase = match wire::read::<1>(io)?[0] {
                        0 => Phase::Preparing,
                        1 if authorize.is_some() => Phase::Staging,
                        2 if authorize.is_some() => Phase::Publishing,
                        3 if authorize.is_some() => Phase::Verifying,
                        _ => return Err(invalid()),
                    };
                    let p = Progress {
                        phase,
                        entries: number(io)? as usize,
                        bytes: number(io)?,
                        processed: number(io)?,
                        published: number(io)? as usize,
                    };
                    if p.published > p.entries
                        || p.processed > p.bytes
                        || (phase == Phase::Preparing && (p.published != 0 || p.processed != 0))
                    {
                        return Err(invalid());
                    }
                    cancel.report(p);
                }
                b"LIST" | b"PAIR" if authorize.is_none() => {
                    let local = (&command == b"PAIR").then_some(req.destination.as_path());
                    self.list(io, &scope, cancel, local)?;
                }
                b"HASH" if authorize.is_none() => self.hashes(io, &scope, cancel)?,
                b"NEXT" => {
                    let (dir, stamp, _) = self.open.take().ok_or_else(invalid)?;
                    scan::check_dir(&dir, &stamp)?;
                    cancel.check()?;
                    send(io, b"OKAY", &[])?;
                }
                b"TEST" => {
                    self.root.revalidate()?;
                    cancel.check()?;
                    send(io, b"OKAY", &[])?;
                }
                b"PING" => {
                    cancel.check()?;
                    send(io, b"OKAY", &[])?;
                }
                b"MISS" if authorize.is_some() => {
                    let path = path(io)?;
                    cancel.check()?;
                    scope.check(&path)?;
                    let dir = self.directories.parent(&self.root, &path)?;
                    journal::absent(&dir, path.file_name().unwrap())?;
                    cancel.check()?;
                    send(io, b"OKAY", &[])?;
                }
                b"STAT" if authorize.is_some() => {
                    let count = wire::read::<1>(io)?[0] as usize;
                    if !(1..=BATCH).contains(&count) {
                        return Err(invalid());
                    }
                    let mut data = vec![count as u8];
                    for _ in 0..count {
                        cancel.check()?;
                        let (path, stamp) = entry(io)?;
                        cancel.check()?;
                        scope.check(&path)?;
                        let version = match self.directories.parent(&self.root, &path) {
                            Ok(dir) => {
                                match scan::source_present(&dir, path.file_name().unwrap(), &stamp)
                                {
                                    Ok(true) => Version::Present,
                                    Ok(false) => Version::Missing,
                                    Err(e) if scan::edit(&e, &stamp).is_some() => Version::Edited,
                                    Err(e) => return Err(e),
                                }
                            }
                            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                                self.root.check_identity()?;
                                Version::Missing
                            }
                            Err(e) => return Err(e),
                        };
                        data.push(version as u8);
                    }
                    self.root.check_identity()?;
                    cancel.check()?;
                    send(io, b"STAT", &data)?;
                }
                b"FULL" | b"DATA" | b"META" if authorize.is_some() => {
                    let (path, stamp) = entry(io)?;
                    cancel.check()?;
                    scope.check(&path)?;
                    if &command == b"DATA" {
                        authorize.as_mut().unwrap()(&path, &stamp)?;
                        cancel.check()?;
                    }
                    let dir = match self.directories.parent(&self.root, &path) {
                        Err(e) if &command == b"DATA" && e.kind() == io::ErrorKind::NotFound => {
                            self.root.check_identity()?;
                            send(io, b"GONE", &[])?;
                            continue;
                        }
                        result => result?,
                    };
                    let name = path.file_name().unwrap();
                    // The checked regular-file open owns the retry decision.
                    // A duplicate lookup here could abort a queued edit before it.
                    if !(&command == b"DATA" && stamp.kind == Kind::File)
                        && !scan::source_present(&dir, name, &stamp)?
                    {
                        cancel.check()?;
                        send(io, b"GONE", &[])?;
                    } else if &command == b"META" {
                        payload::send_metadata(io, &dir, name, &stamp, cancel)?;
                    } else if &command == b"FULL" {
                        let file = scan::open_regular(&dir, name, &stamp)?;
                        let digest = self.compare.digest(
                            |buf, off| file.read_at(buf, off),
                            0..stamp.size,
                            cancel,
                        )?;
                        scan::check_regular(&dir, name, &file, &stamp)?;
                        cancel.check()?;
                        send(io, b"FULL", &digest.to_be_bytes())?;
                    } else {
                        cancel.check()?;
                        payload::write(
                            io,
                            &dir,
                            name,
                            &stamp,
                            req.verify_content,
                            &mut self.buffer,
                            cancel,
                        )?;
                    }
                }
                _ if self.open.is_none() => return Ok(command),
                _ => return Err(invalid()),
            }
        }
    }
}

#[derive(Debug)]
pub(in crate::sync) enum Source {
    Local(Root),
    Peer {
        channel: Channel,
        stamp: Stamp,
        precise: bool,
        loopback: Option<Root>,
    },
}

impl Source {
    #[cfg(test)]
    pub(in crate::sync) fn fixture(stamp: Stamp, input: impl io::Read + Send + 'static) -> Self {
        Self::Peer {
            channel: Channel(Arc::new(Mutex::new(Some(Connection::fixture(input))))),
            stamp,
            precise: true,
            loopback: None,
        }
    }

    // Only a remote receiver needs to forward a snapshot to the controller.
    // Called between requests; never interleave a progress tag with DATA.
    pub(in crate::sync) fn report(&self, p: Progress) -> io::Result<()> {
        let Self::Peer { channel, .. } = self else {
            return Ok(());
        };
        channel.with(|io| {
            if io.is_client() {
                return Ok(());
            }
            let mut data = vec![p.phase as u8];
            for n in [p.entries as u64, p.bytes, p.processed, p.published as u64] {
                data.extend_from_slice(&n.to_be_bytes());
            }
            send(io, b"PROG", &data)
        })
    }

    pub(in crate::sync) fn is_remote(&self) -> bool {
        matches!(self, Self::Peer { .. })
    }

    pub(in crate::sync) fn scratch(&self, destination: &Root) -> io::Result<File> {
        let path = std::env::temp_dir().canonicalize()?;
        let parent = Root::open(&path)?;
        self.require_outside(&parent)?;
        parent.require_outside(destination)?;
        tempfile::tempfile_in(path)
    }

    pub(in crate::sync) fn apply_metadata(
        &self,
        path: &Path,
        stamp: &Stamp,
        destination: &File,
        destination_links: u64,
        cancel: &Cancellation,
    ) -> io::Result<()> {
        // The source may have additional names outside the selection.
        let pinned = attrs::Destination::reviewed(destination, destination_links)?;
        let mut data = Vec::new();
        put_entry(&mut data, path, stamp)?;
        self.channel()?.with(|io| {
            cancel.check()?;
            send(io, b"META", &data)?;
            payload::receive_metadata(io, Some(pinned), cancel)
        })
    }

    pub(super) fn open(channel: Channel, req: &Request) -> io::Result<Self> {
        let (precise, local, stamp) = channel.with(|io| {
            expect(io, b"ROOT")?;
            let precise = flag(io)?;
            let local = path(io)?.as_os_str() == boot()?;
            let (path, stamp) = entry(io)?;
            if path.as_os_str() != req.source.as_os_str() || stamp.kind != Kind::Dir {
                return Err(invalid());
            }
            Ok((precise, local, stamp))
        })?;
        let loopback = if local {
            let root = Root::open(&req.source)?;
            if root.initial != stamp {
                return Err(io::Error::other("cannot verify loopback source"));
            }
            Some(root)
        } else {
            None
        };
        Ok(Self::Peer {
            channel,
            stamp,
            precise,
            loopback,
        })
    }

    pub(in crate::sync) fn local(&self) -> io::Result<&Root> {
        match self {
            Self::Local(root) => Ok(root),
            _ => Err(invalid()),
        }
    }

    fn channel(&self) -> io::Result<&Channel> {
        match self {
            Self::Peer { channel, .. } => Ok(channel),
            _ => Err(invalid()),
        }
    }

    pub(in crate::sync) fn pin(&self) -> io::Result<Self> {
        Ok(match self {
            Self::Local(root) => Self::Local(root.pin()?),
            Self::Peer {
                channel,
                stamp,
                precise,
                loopback,
            } => Self::Peer {
                channel: channel.clone(),
                stamp: stamp.clone(),
                precise: *precise,
                loopback: loopback.as_ref().map(Root::pin).transpose()?,
            },
        })
    }

    pub(in crate::sync) fn initial(&self) -> &Stamp {
        match self {
            Self::Local(root) => &root.initial,
            Self::Peer { stamp, .. } => stamp,
        }
    }

    pub(in crate::sync) fn precise(&self) -> bool {
        match self {
            Self::Local(root) => plan::precise_times(&root.fd),
            Self::Peer { precise, .. } => *precise,
        }
    }

    pub(in crate::sync) fn check_pair(&self, other: &Root) -> io::Result<()> {
        match self {
            Self::Local(root)
            | Self::Peer {
                loopback: Some(root),
                ..
            } => root.check_pair(other),
            Self::Peer { .. } => Ok(()),
        }
    }

    pub(in crate::sync) fn require_outside(&self, other: &Root) -> io::Result<()> {
        match self {
            Self::Local(root)
            | Self::Peer {
                loopback: Some(root),
                ..
            } => other.require_outside(root),
            Self::Peer { .. } => Ok(()),
        }
    }

    pub(in crate::sync) fn check_identity(&self) -> io::Result<()> {
        match self {
            Self::Local(root) => root.check_identity(),
            Self::Peer { channel, .. } => channel.check(b"PING", &[]),
        }
    }

    pub(in crate::sync) fn revalidate(&self) -> io::Result<()> {
        match self {
            Self::Local(root) => root.revalidate(),
            Self::Peer { channel, .. } => channel.check(b"TEST", &[]),
        }
    }

    pub(in crate::sync) fn list(
        &self,
        path: &Path,
        stamp: &Stamp,
        cancel: &Cancellation,
        destination: &Root,
    ) -> io::Result<(Option<File>, Siblings)> {
        let scratch = || self.scratch(destination);
        if let Self::Local(root) = self {
            let listing = root.list_sorted(path, stamp, cancel, &scratch)?;
            return Ok((Some(listing.dir), listing.entries));
        }
        let mut data = Vec::new();
        put_entry(
            &mut data,
            if path.as_os_str().is_empty() {
                Path::new(".")
            } else {
                path
            },
            stamp,
        )?;
        self.channel()?.with(|io| {
            let local = matches!(
                self,
                Self::Peer {
                    loopback: Some(_),
                    ..
                }
            );
            send(io, if local { b"PAIR" } else { b"LIST" }, &data)?;
            let mut entries = Siblings::default();
            loop {
                cancel.check()?;
                match &tag(io)? {
                    b"ROWS" => {
                        let count = wire::read::<1>(io)?[0] as usize;
                        if !(1..=BATCH).contains(&count) {
                            return Err(invalid());
                        }
                        for _ in 0..count {
                            let (path, item) = entry(io)?;
                            let name = path.into_os_string();
                            scan::check_name(&name)?;
                            if item.dev != self.initial().dev
                                || entries
                                    .last_name()
                                    .is_some_and(|previous| previous >= &name)
                            {
                                return Err(invalid());
                            }
                            entries.push(name, item, &scratch, cancel)?;
                        }
                    }
                    b"LAST" if number(io)? == entries.len() as u64 => {
                        entries.finish(&scratch, cancel)?;
                        return Ok((None, entries));
                    }
                    _ => return Err(invalid()),
                }
            }
        })
    }

    pub(in crate::sync) fn end_list(&self) -> io::Result<()> {
        self.channel()?.check(b"NEXT", &[])
    }

    // Each request contains at most BATCH exact versions. Compute destination
    // digests while the peer reads its matching ranges. A mismatch retires the
    // candidate immediately; indexes, counts, and rounds must agree in order.
    pub(in crate::sync) fn comparisons(
        &self,
        candidates: &[(&OsStr, &Stamp, &Stamp)],
        attributes: &[(&OsStr, &Stamp, &Stamp)],
        dst: &File,
        cancel: &Cancellation,
    ) -> io::Result<HashMap<OsString, Comparison>> {
        let mut results = HashMap::new();
        let mut comparator = None;
        for batch in candidates.chunks(BATCH) {
            let comparator = comparator.get_or_insert_with(Comparator::default);
            let mut active = (0..batch.len()).collect::<Vec<_>>();
            let mut totals = [0u64; BATCH];
            for round in 0..3 {
                cancel.check()?;
                if active.is_empty() {
                    break;
                }
                let header = [round as u8, active.len() as u8];
                let mut data = header.to_vec();
                for &i in &active {
                    let (name, src, _) = batch[i];
                    data.push(i as u8);
                    put_entry(&mut data, Path::new(name), src)?;
                }
                active = self.channel()?.with(|io| {
                    send(io, b"HASH", &data)?;
                    let jobs: Vec<_> = active
                        .iter()
                        .map(|&i| {
                            let (name, _, dest) = batch[i];
                            (name, dest)
                        })
                        .collect();
                    let digests = hashes(comparator, dst, &jobs, round, true, cancel)?;
                    expect(io, b"HASH")?;
                    if wire::read::<2>(io)? != header {
                        return Err(invalid());
                    }
                    let mut survivors = Vec::new();
                    for (&i, digest) in active.iter().zip(digests) {
                        if wire::read::<1>(io)?[0] as usize != i {
                            return Err(invalid());
                        }
                        let (name, src, _) = batch[i];
                        let (range, mismatch) =
                            compare::rounds(src.size).nth(round).ok_or_else(invalid)?;
                        totals[i] += range.end - range.start;
                        let equal = digest == u128::from_be_bytes(wire::read(io)?);
                        if equal && mismatch != Reason::ContentMismatch {
                            survivors.push(i);
                        } else {
                            let decision = if equal {
                                Reason::ContentEqual
                            } else {
                                mismatch
                            };
                            results.insert(
                                name.to_owned(),
                                Comparison {
                                    decision,
                                    bytes_per_side: totals[i],
                                    metadata_changed: false,
                                },
                            );
                        }
                    }
                    Ok(survivors)
                })?;
            }
            if !active.is_empty() {
                return Err(invalid());
            }
        }
        // Compare extended metadata only for survivors. Quick/empty matches
        // skip all data ranges and still participate in this round.
        let mut pending = attributes.iter().copied();
        let mut batch = Vec::with_capacity(attributes.len().min(BATCH));
        while pending.len() != 0 {
            batch.clear();
            for (name, src, dest) in pending.by_ref() {
                cancel.check()?;
                if results
                    .get(name)
                    .is_some_and(|r| r.decision != Reason::ContentEqual)
                {
                    continue;
                }
                batch.push((name, src, dest));
                if batch.len() == BATCH {
                    break;
                }
            }
            if batch.is_empty() {
                break;
            }
            let header = [3, batch.len() as u8];
            let mut data = header.to_vec();
            for (i, &(name, src, _)) in batch.iter().enumerate() {
                data.push(i as u8);
                put_entry(&mut data, Path::new(name), src)?;
            }
            self.channel()?.with(|io| {
                send(io, b"HASH", &data)?;
                let jobs: Vec<_> = batch.iter().map(|&(name, _, dest)| (name, dest)).collect();
                let digests = hashes(
                    comparator.get_or_insert_with(Comparator::default),
                    dst,
                    &jobs,
                    3,
                    true,
                    cancel,
                )?;
                expect(io, b"HASH")?;
                if wire::read::<2>(io)? != header {
                    return Err(invalid());
                }
                for (i, &(name, _, _)) in batch.iter().enumerate() {
                    if wire::read::<1>(io)? != [i as u8] {
                        return Err(invalid());
                    }
                    if digests[i] != u128::from_be_bytes(wire::read(io)?) {
                        results
                            .entry(name.to_owned())
                            .or_insert(Comparison {
                                decision: Reason::ContentEqual,
                                bytes_per_side: 0,
                                metadata_changed: false,
                            })
                            .metadata_changed = true;
                    }
                }
                Ok(())
            })?;
        }
        Ok(results)
    }

    pub(in crate::sync) fn present(&self, path: &Path, stamp: &Stamp) -> io::Result<bool> {
        self.present_batch(&[(path, stamp)])?[0].strict()
    }

    pub(in crate::sync) fn present_batch(
        &self,
        paths: &[(&Path, &Stamp)],
    ) -> io::Result<Vec<Version>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        if paths.len() > BATCH {
            return Err(invalid());
        }
        let mut data = vec![paths.len() as u8];
        for &(path, stamp) in paths {
            put_entry(&mut data, path, stamp)?;
        }
        self.channel()?.with(|io| {
            send(io, b"STAT", &data)?;
            expect(io, b"STAT")?;
            if wire::read::<1>(io)?[0] as usize != paths.len() {
                return Err(invalid());
            }
            paths
                .iter()
                .map(|(_, stamp)| match wire::read::<1>(io)?[0] {
                    0 => Ok(Version::Missing),
                    1 => Ok(Version::Present),
                    2 if stamp.kind == Kind::File && stamp.links == 1 => Ok(Version::Edited),
                    _ => Err(invalid()),
                })
                .collect()
        })
    }

    pub(in crate::sync) fn digest(&self, path: &Path, stamp: &Stamp) -> io::Result<u128> {
        let mut data = Vec::new();
        put_entry(&mut data, path, stamp)?;
        self.channel()?.with(|io| {
            send(io, b"FULL", &data)?;
            expect(io, b"FULL")?;
            Ok(u128::from_be_bytes(wire::read(io)?))
        })
    }

    pub(in crate::sync) fn absent(&self, path: &Path) -> io::Result<()> {
        let mut data = Vec::new();
        put_path(&mut data, path)?;
        self.channel()?.check(b"MISS", &data)
    }

    pub(in crate::sync) fn stage_batch(
        &self,
        mut requests: &[(&Path, &Stamp, usize)],
        stage: (&File, Option<&tree::Branch>),
        verify: bool,
        cancel: &Cancellation,
        results: &mut Vec<Staged>,
    ) -> io::Result<()> {
        let mut data = Vec::new();
        self.channel()?.with(|io| {
            while !requests.is_empty() {
                cancel.check()?;
                let count = data_commands(&mut data, requests)?;
                io.write_all(&data)?;
                io.flush()?;
                if count >= 32
                    && requests[..count]
                        .iter()
                        .all(|(_, s, _)| s.kind == Kind::File && s.size <= payload::SMALL as u64)
                {
                    let start = results.len();
                    results.resize_with(start + count, Staged::default);
                    receive_small(
                        io,
                        &requests[..count],
                        stage,
                        verify,
                        cancel,
                        &mut results[start..],
                    )?;
                    requests = &requests[count..];
                    continue;
                }
                for &(path, stamp, index) in &requests[..count] {
                    cancel.check()?;
                    let (dir, slot) = tree::slot(stage.0, stage.1, path, index)?;
                    results.push(payload::read(io, path, stamp, &dir, &slot, verify, cancel)?);
                }
                requests = &requests[count..];
            }
            Ok(())
        })
    }

    pub(in crate::sync) fn stage(
        &self,
        path: &Path,
        stamp: &Stamp,
        stage: &File,
        slot: &OsStr,
        verify: bool,
        cancel: &Cancellation,
    ) -> io::Result<Staged> {
        let mut data = Vec::new();
        put_entry(&mut data, path, stamp)?;
        self.channel()?.with(|io| {
            send(io, b"DATA", &data)?;
            payload::read(io, path, stamp, stage, slot, verify, cancel)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receiver_failure_accounts_for_every_completed_slot() -> io::Result<()> {
        use std::io::{Cursor, Read};
        struct Cancel(Cancellation);
        impl Read for Cancel {
            fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
                self.0.cancel();
                b"ITEM".as_slice().read(data)
            }
        }
        let source = tempfile::NamedTempFile::new()?;
        source.as_file().write_all_at(b"x", 0)?;
        let stamp = scan::metadata(rustix::fs::fstat(source.as_file())?)?;
        let requests: Vec<_> = (0..128)
            .map(|i| (Path::new("file"), &stamp, 2 * i))
            .collect();
        for failure in ["truncated", "cancel", "occupied"] {
            let temp = tempfile::tempdir()?;
            let dir = File::open(temp.path())?;
            let mut replies = Vec::new();
            let cancel = Cancellation::default();
            for index in 0..128 {
                if index == 67 {
                    match failure {
                        "occupied" => std::fs::write(temp.path().join("134"), b"preserve")?,
                        "truncated" => {
                            replies.extend_from_slice(b"ITEMSPA");
                            break;
                        }
                        "cancel" => break,
                        _ => unreachable!(),
                    }
                }
                replies.extend_from_slice(b"ITEMSPAN");
                replies.extend_from_slice(&0u64.to_be_bytes());
                replies.extend_from_slice(&1u64.to_be_bytes());
                replies.push(index as u8);
                replies.extend_from_slice(b"SENTATTR");
                attrs::send(&mut replies, source.as_file())?;
                replies.extend_from_slice(b"OKAY");
            }
            let input = Cursor::new(replies);
            let mut io = if failure == "cancel" {
                Connection::fixture(input.chain(Cancel(cancel.clone())))
            } else {
                Connection::fixture(input)
            };
            let mut results: Vec<_> = requests.iter().map(|_| Staged::default()).collect();
            let err = receive_small(
                &mut io,
                &requests,
                (&dir, None),
                false,
                &cancel,
                &mut results,
            )
            .unwrap_err();
            match failure {
                "truncated" => assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof),
                "cancel" => assert_eq!(err.kind(), io::ErrorKind::Interrupted),
                "occupied" => assert_eq!(err.kind(), io::ErrorKind::AlreadyExists),
                _ => unreachable!(),
            }
            assert!(results[67].destination.is_none());
            let mut completed = 0;
            for (index, result) in results.iter().enumerate() {
                if let Some(expected) = &result.destination {
                    let slot = (2 * index).to_string();
                    assert_eq!(std::fs::read(temp.path().join(&slot))?, [index as u8]);
                    stage::remove_slot(&dir, OsStr::new(&slot), expected)?;
                    completed += 1;
                }
            }
            assert!(completed >= 64);
            if failure == "occupied" {
                assert_eq!(std::fs::read(temp.path().join("134"))?, b"preserve");
            }
            assert_eq!(
                tree::count_children(&dir)?,
                usize::from(failure == "occupied")
            );
        }
        Ok(())
    }

    #[test]
    fn selection_is_literal_and_protects_exclusions_at_every_depth() {
        let names = (0..10_000)
            .map(|i| OsString::from(format!("item-{i}")))
            .collect();
        let mut request = Request::new("/source", "/destination", Scope::Selected(names));
        request.excluded.push("private".into());
        let scope = ScopeIndex::new(&request);
        for i in 0..10_000 {
            scope
                .check(Path::new(&format!("item-{i}/sub/file")))
                .unwrap();
        }
        for path in [
            "item-10000",
            "item-0/sub/private/a",
            "item-1/../item-2",
            "/item-1",
            "Item-1",
        ] {
            assert!(scope.check(Path::new(path)).is_err());
        }
    }

    #[test]
    fn data_commands_split_on_count_and_encoded_bytes() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = Root::open(&temp.path().canonicalize()?)?;
        let mut data = Vec::new();
        let short = [(Path::new("a"), &root.initial, 1); 129];
        assert_eq!(data_commands(&mut data, &short)?, 128);
        let names: Vec<_> = (0..128)
            .map(|i| PathBuf::from(format!("{i:0200}")))
            .collect();
        let requests: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(i, path)| (path.as_path(), &root.initial, i * 2))
            .collect();
        let mut remaining = requests.as_slice();
        let mut batches = 0;
        while !remaining.is_empty() {
            let count = data_commands(&mut data, remaining)?;
            assert!((1..=128).contains(&count));
            assert!(data.len() <= 32 * 1024);
            let mut input = data.as_slice();
            for &(path, stamp, _) in &remaining[..count] {
                expect(&mut input, b"DATA")?;
                assert_eq!(entry(&mut input)?, (path.to_owned(), stamp.clone()));
            }
            assert!(input.is_empty());
            remaining = &remaining[count..];
            batches += 1;
        }
        assert_eq!(batches, 2);
        let long = "x".repeat(32 * 1024);
        assert!(data_commands(&mut data, &[(Path::new(&long), &root.initial, 0)]).is_err());
        assert!(data.is_empty());
        Ok(())
    }
}
