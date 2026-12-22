//! Stream data extents straight into the receiver's exclusive transaction
//! slot. A successful send ends with a fresh source version check on SSH.
use super::*;
use rustix::fs::{self, Mode, OFlags};
use std::ops::Range;
use std::os::unix::fs::FileExt;
use xxhash_rust::xxh3::Xxh3Default;

fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "remote metadata is not representable",
    )
}

pub(in crate::sync) fn metadata_file(
    dir: &File,
    name: &OsStr,
    stamp: &Stamp,
) -> io::Result<Option<File>> {
    let file = match stamp.kind {
        Kind::File => scan::open_regular(dir, name, stamp)?,
        Kind::Dir => scan::open_directory(dir, name, (stamp.dev, stamp.ino))?,
        #[cfg(target_os = "macos")]
        Kind::Link => stage::open_link(dir, name, stamp)?,
        #[cfg(target_os = "linux")]
        Kind::Link => {
            stage::check_link_attrs(dir, name)?;
            return Ok(None);
        }
        _ => return Err(unsupported()),
    };
    Ok(Some(file))
}

pub(super) fn send_metadata(
    io: &mut Connection,
    dir: &File,
    name: &OsStr,
    stamp: &Stamp,
    cancel: &Cancellation,
) -> io::Result<()> {
    if let Some(file) = metadata_file(dir, name, stamp)? {
        send(io, b"ATTR", &[])?;
        attrs::send(io, &file)?;
        if stamp.kind == Kind::File {
            scan::check_regular(dir, name, &file, stamp)?;
        }
    } else {
        send(io, b"NONE", &[])?;
    }
    if !scan::source_present(dir, name, stamp)? {
        return Err(invalid());
    }
    cancel.check()?;
    send(io, b"OKAY", &[])
}

pub(super) fn receive_metadata(
    io: &mut impl io::Read,
    destination: Option<attrs::Destination<'_>>,
    cancel: &Cancellation,
) -> io::Result<()> {
    match (&tag(io)?, destination) {
        (b"ATTR", Some(dst)) => attrs::receive_checked(io, dst, cancel, |r| expect(r, b"OKAY")),
        (b"NONE", None) => {
            expect(io, b"OKAY")?;
            cancel.check()
        }
        _ => Err(unsupported()),
    }
}

// No extent map is retained, even for a very fragmented file.
pub(super) fn extents(
    file: &File,
    size: u64,
    mut visit: impl FnMut(Range<u64>) -> io::Result<()>,
) -> io::Result<()> {
    if size == 0 {
        return Ok(());
    }
    let (mut hole, mut allocated) = stage::layout(file, size, &file.metadata()?)?;
    if hole > 0 {
        allocated -= hole;
        visit(0..hole)?;
    }
    while hole < size {
        let Some(range) = stage::next_extent(file, hole, size)? else {
            break;
        };
        allocated = allocated
            .checked_sub(range.end - range.start)
            .ok_or_else(invalid)?;
        hole = range.end;
        visit(range)?;
    }
    Ok(())
}

struct Input<F>(F);
impl<F: FnMut(&mut [u8]) -> io::Result<usize>> io::Read for Input<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (self.0)(buf)
    }
}

struct Output<F>(F);
impl<F: FnMut(&[u8]) -> io::Result<()>> Write for Output<F> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (self.0)(buf)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// Both endpoints use this block size. A sender announces a span only
// after reading its first block. Each subsequent block has one continuation
// byte on the data stream, so a source truncate needn't pad the remaining
// file or leave the receiver waiting for the rest of a declared extent.
pub(super) const BLOCK: usize = 1024 * 1024;

#[derive(Debug)]
pub(super) struct ShortSpan;

impl std::fmt::Display for ShortSpan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("source shortened during transfer")
    }
}
impl std::error::Error for ShortSpan {}

pub(super) fn short_span(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|cause| cause.is::<ShortSpan>())
}

// Reuse the copy core's recycling pipe to overlap the two ends of long
// spans. Each input is length limited so a short final block cannot consume
// the next control frame on an SSH-only transfer.
pub(super) fn transfer(
    range: Range<u64>,
    slots: usize,
    pool: &mut crate::ring::Pool,
    buffer: &mut [u8],
    cancel: &Cancellation,
    mut read: impl FnMut(u64, &mut [u8]) -> io::Result<()> + Send,
    mut write: impl FnMut(u64, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut pos = range.start;
    if range.end - pos < 8 * 1024 * 1024 {
        while pos < range.end {
            cancel.check()?;
            let len = (range.end - pos).min(buffer.len() as u64) as usize;
            read(pos, &mut buffer[..len])?;
            write(pos, &buffer[..len])?;
            cancel.advance(len);
            pos += len as u64;
        }
        return Ok(());
    }
    let (tx, rx) = pool.pipe(slots, BLOCK);
    std::thread::scope(|scope| {
        let producer = std::thread::Builder::new().spawn_scoped(scope, move || {
            #[cfg(target_os = "macos")]
            let _policy = scan::inhibit_hydration()?;
            let mut offset = range.start;
            tx.pump_reuse(
                Input(|buf: &mut [u8]| {
                    if cancel.check().is_err() {
                        return Err(io::ErrorKind::ConnectionAborted.into());
                    }
                    let n = (range.end - offset).min(buf.len() as u64) as usize;
                    if n > 0 {
                        read(offset, &mut buf[..n])?;
                        offset += n as u64;
                    }
                    Ok(n)
                }),
                pool,
            )
        })?;
        let result = rx.drain(
            Output(|buf: &[u8]| {
                if cancel.check().is_err() {
                    return Err(io::ErrorKind::ConnectionAborted.into());
                }
                write(pos, buf)?;
                cancel.advance(buf.len());
                pos += buf.len() as u64;
                Ok(())
            }),
            |_, _| {},
        );
        let sent = producer
            .join()
            .map_err(|_| io::Error::other("remote reader panicked"))?;
        cancel.check()?;
        result?;
        sent?;
        if pos != range.end {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    })
}

pub(super) fn write(
    io: &mut Connection,
    dir: &File,
    name: &OsStr,
    stamp: &Stamp,
    verify: bool,
    buffer: &mut [u8],
    cancel: &Cancellation,
) -> io::Result<()> {
    if stamp.kind != Kind::File {
        send(io, b"ITEM", &[])?;
        return send_metadata(io, dir, name, stamp, cancel);
    }
    // Retry here, in the original DATA response. A second request could
    // otherwise replay a reviewed name or reorder a pipelined batch.
    let mut revised = None;
    loop {
        let current = revised.as_ref().unwrap_or(stamp);
        match write_regular(io, dir, name, current, verify, buffer, cancel) {
            Err(e) => {
                let Some(live) = scan::edit(&e, current) else {
                    return Err(e);
                };
                if revised.is_some() || live.size != stamp.size {
                    return send(io, b"EDIT", &[]);
                }
                let mut data = Vec::new();
                put_entry(&mut data, Path::new(name), live)?;
                send(io, b"REDO", &data)?;
                revised = Some(live.clone());
            }
            result => return result,
        }
    }
}

fn write_regular(
    io: &mut Connection,
    dir: &File,
    name: &OsStr,
    stamp: &Stamp,
    verify: bool,
    buffer: &mut [u8],
    cancel: &Cancellation,
) -> io::Result<()> {
    let input = match scan::open_regular(dir, name, stamp) {
        Ok(file) => file,
        Err(e)
            if e.kind() == io::ErrorKind::NotFound && !scan::source_present(dir, name, stamp)? =>
        {
            return send(io, b"GONE", &[]);
        }
        Err(e) => return Err(e),
    };
    let mut pool = std::mem::take(&mut io.pool);
    let complete = stage::with_close(input, |file| {
        io.write_all(b"ITEM")?;
        let spans = extents(file, stamp.size, |range| {
            let mut header = [0; 16];
            header[..8].copy_from_slice(&range.start.to_be_bytes());
            header[8..].copy_from_slice(&range.end.to_be_bytes());
            let mut started = false;
            let result = transfer(
                range,
                8,
                &mut pool,
                buffer,
                cancel,
                |pos, data| match file.read_exact_at(data, pos) {
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                        Err(io::Error::other(ShortSpan))
                    }
                    result => result,
                },
                |_, data| {
                    if started {
                        io.send(&[1])?;
                    } else {
                        send(io, b"SPAN", &header)?;
                        started = true;
                    }
                    io.send(data)
                },
            );
            if started && result.as_ref().is_err_and(short_span) {
                io.send(&[0])?;
            }
            result
        });
        if let Err(e) = spans {
            if short_span(&e) && !scan::source_after_read(dir, name, file, stamp)? {
                return Ok(false);
            }
            return Err(e);
        }
        if !scan::source_after_read(dir, name, file, stamp)? {
            return Ok(false);
        }
        let digest = if verify {
            // The extent pump has joined. Reuse its scratch space for an
            // independent reread, including holes, starting at byte zero.
            let digest = compare::digest_with(
                buffer,
                |buf, off| file.read_at(buf, off),
                0..stamp.size,
                cancel,
            );
            let digest = match digest {
                Err(e) if e.kind() != io::ErrorKind::UnexpectedEof => return Err(e),
                result => result,
            };
            if !scan::source_after_read(dir, name, file, stamp)? {
                return Ok(false);
            }
            Some(digest?)
        } else {
            None
        };
        // Reuse the checked data descriptor for metadata. Coalesce the small
        // control writes, while keeping large attribute values streaming.
        let mut out = io::BufWriter::with_capacity(4096, &mut *io);
        if let Some(value) = digest {
            out.write_all(b"VRFY")?;
            out.write_all(&value.to_be_bytes())?;
        } else {
            out.write_all(b"SENT")?;
        }
        out.write_all(b"ATTR")?;
        attrs::send(&mut out, file)?;
        out.flush()?;
        scan::source_after_read(dir, name, file, stamp)
    })?;
    io.pool = pool;
    cancel.check()?;
    send(io, if complete { b"OKAY" } else { b"GONE" }, &[])
}

fn layout(hash: &mut Xxh3Default, span: &Range<u64>) {
    hash.update(&span.start.to_be_bytes());
    hash.update(&span.end.to_be_bytes());
}

#[derive(Default)]
pub(in crate::sync) struct Staged {
    pub destination: Option<Stamp>,
    pub digest: Option<u128>,
    pub revision: Option<Stamp>,
    pub edited: bool,
}

// All of these tags occur at complete frame boundaries. A short span or
// incomplete attribute block is a transport failure and cannot trigger retry.
enum Change {
    Missing,
    Edited,
    Retry,
}

fn change(tag: &[u8; 4]) -> io::Result<Change> {
    match tag {
        b"GONE" => Ok(Change::Missing),
        b"EDIT" => Ok(Change::Edited),
        b"REDO" => Ok(Change::Retry),
        _ => Err(invalid()),
    }
}

pub(super) struct Frame {
    end: u64,
    holes: stage::Holes,
    spans: Xxh3Default,
    digest: Option<u128>,
    pub(super) attrs: attrs::Incoming,
}

// Both streaming and buffered staging consume exactly the same frames.
// The caller chooses whether each extent goes to a descriptor or memory.
fn receive_body(
    io: &mut Connection,
    stamp: &Stamp,
    verify: bool,
    cancel: &Cancellation,
    buffer: &mut [u8],
    streaming: Option<&File>,
    write: impl FnMut(u64, &[u8]) -> io::Result<()>,
) -> io::Result<Result<Frame, Change>> {
    let mut pool = std::mem::take(&mut io.pool);
    let mut write = write;
    let result = (|| -> io::Result<_> {
        let mut end = 0;
        let mut holes = stage::Holes::default();
        let mut spans = Xxh3Default::new();
        let digest = loop {
            cancel.check()?;
            match &tag(io)? {
                b"SPAN" => {
                    let range = number(io)?..number(io)?;
                    if range.start < end || range.end <= range.start || range.end > stamp.size {
                        return Err(invalid());
                    }
                    layout(&mut spans, &range);
                    holes.record(end, range.start)?;
                    end = range.end;
                    let start = range.start;
                    let received = transfer(
                        range,
                        64,
                        &mut pool,
                        buffer,
                        cancel,
                        |pos, data| {
                            if pos != start {
                                let mut next = [0];
                                io.receive(&mut next)?;
                                match next[0] {
                                    0 => return Err(io::Error::other(ShortSpan)),
                                    1 => (),
                                    _ => return Err(invalid()),
                                }
                            }
                            io.receive(data)
                        },
                        &mut write,
                    );
                    if received.as_ref().is_err_and(short_span) {
                        return Ok(Err(change(&tag(io)?)?));
                    }
                    received?;
                }
                b"SENT" if !verify => break None,
                b"VRFY" if verify => break Some(u128::from_be_bytes(crate::ssh::wire::read(io)?)),
                other => return Ok(Err(change(other)?)),
            }
        };
        holes.record(end, stamp.size)?;
        Ok(Ok((end, holes, spans, digest)))
    })();
    io.pool = pool;
    let (end, holes, spans, digest) = match result? {
        Ok(value) => value,
        Err(why) => return Ok(Err(why)),
    };
    let pinned = streaming.map(attrs::Destination::new).transpose()?;
    expect(io, b"ATTR")?;
    let attrs = attrs::Incoming::regular(io)?;
    let end_tag = tag(io)?;
    if &end_tag != b"OKAY" {
        return Ok(Err(change(&end_tag)?));
    }
    if let Some(dst) = pinned {
        dst.check()?;
    }
    Ok(Ok(Frame {
        end,
        holes,
        spans,
        digest,
        attrs,
    }))
}

fn regular(
    stamp: &Stamp,
    dir: &File,
    slot: &OsStr,
    cancel: &Cancellation,
    buffer: &mut [u8],
    receive: impl FnOnce(&File, &mut [u8]) -> io::Result<Result<Frame, Change>>,
) -> io::Result<Result<(Stamp, Option<u128>), Change>> {
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let output = fs::openat(dir, slot, flags, Mode::from_raw_mode(0o600))?;
    let result = stage::with_private_file(dir, slot, output.into(), |file| {
        let Frame {
            end,
            holes,
            spans,
            digest,
            attrs,
        } = match receive(file, buffer)? {
            Ok(value) => value,
            Err(why) => {
                let partial = scan::metadata(fs::fstat(file)?)?;
                stage::remove_slot(dir, slot, &partial)?;
                return Ok(Err(why));
            }
        };
        // pwrite extends the file and preserves internal holes. Only a
        // trailing hole needs an explicit length, including all-hole files.
        if end != stamp.size {
            file.set_len(stamp.size)?;
        }
        if holes.finish(file, cancel)? {
            let mut check = Xxh3Default::new();
            extents(file, stamp.size, |span| {
                cancel.check()?;
                layout(&mut check, &span);
                Ok(())
            })?;
            if spans.digest128() != check.digest128() {
                return Err(unsupported());
            }
        }
        attrs.apply(attrs::Destination::new(file)?, cancel)?;
        stage::set_mode_time(file, stamp)?;
        let actual = scan::lookup(dir, slot)?;
        scan::check_regular(dir, slot, file, &actual)?;
        if actual.size != stamp.size || actual.links != 1 {
            return Err(invalid());
        }
        Ok(Ok((actual, digest)))
    })?;
    let (actual, digest) = match result {
        Ok(ready) => ready,
        Err(why) => return Ok(Err(why)),
    };
    if let Some(value) = digest {
        if let Err(stop) = verify::published(dir, slot, &actual, value, cancel, buffer) {
            if stop.kind() == io::ErrorKind::Interrupted {
                stage::remove_slot(dir, slot, &actual)?;
            }
            return Err(stop);
        }
    }
    Ok(Ok((actual, digest)))
}

pub(super) fn read(
    io: &mut Connection,
    path: &Path,
    stamp: &Stamp,
    dir: &File,
    slot: &OsStr,
    verify: bool,
    cancel: &Cancellation,
) -> io::Result<Staged> {
    scan::check_name(slot)?;
    let mut buffer = Vec::new();
    let (staged, value) = parse(io, path, stamp, |io, current| {
        if current.kind != Kind::File {
            return Ok(Ok((non_regular(io, current, dir, slot, cancel)?, None)));
        }
        buffer.resize(BLOCK.min(current.size as usize).max(1), 0);
        regular(current, dir, slot, cancel, &mut buffer, |file, buf| {
            receive_body(io, current, verify, cancel, buf, Some(file), |pos, data| {
                file.write_all_at(data, pos)
            })
        })
    })?;
    let Some((actual, digest)) = value else {
        return Ok(staged);
    };
    complete(staged, stamp, dir, slot, actual, digest)
}

fn parse<T>(
    io: &mut Connection,
    path: &Path,
    stamp: &Stamp,
    mut item: impl FnMut(&mut Connection, &Stamp) -> io::Result<Result<T, Change>>,
) -> io::Result<(Staged, Option<T>)> {
    if stamp.privileged_mode() {
        return Err(unsupported());
    }
    let mut staged = Staged::default();
    loop {
        let current = staged.revision.as_ref().unwrap_or(stamp);
        let why = match &tag(io)? {
            b"ITEM" => match item(io, current)? {
                Ok(result) => return Ok((staged, Some(result))),
                Err(why) => why,
            },
            other => change(other)?,
        };
        match why {
            Change::Missing => return Ok((staged, None)),
            Change::Edited if stamp.kind == Kind::File && stamp.links == 1 => {
                staged.edited = true;
                return Ok((staged, None));
            }
            Change::Retry
                if staged.revision.is_none() && stamp.kind == Kind::File && stamp.links == 1 =>
            {
                let (name, next) = entry(io)?;
                if Some(name.as_os_str()) != path.file_name()
                    || next == *stamp
                    || next
                        != (Stamp {
                            mtime: next.mtime,
                            ctime: next.ctime,
                            ..stamp.clone()
                        })
                {
                    return Err(invalid());
                }
                staged.revision = Some(next);
            }
            _ => return Err(invalid()),
        }
    }
}

fn complete(
    mut staged: Staged,
    stamp: &Stamp,
    dir: &File,
    slot: &OsStr,
    actual: Stamp,
    digest: Option<u128>,
) -> io::Result<Staged> {
    let stamp = staged.revision.as_ref().unwrap_or(stamp);
    if actual.kind != stamp.kind
        || scan::lookup(dir, slot)? != actual
        || (stamp.kind != Kind::Dir && (actual.mode, actual.mtime) != (stamp.mode, stamp.mtime))
    {
        return Err(io::Error::other("remote stage metadata mismatch"));
    }
    staged.destination = Some(actual);
    staged.digest = digest;
    Ok(staged)
}

// The ordered reader holds at most one complete file per worker. Keep
// offsets, including holes, separate from the contiguous scratch buffer.
pub(super) const SMALL: usize = 65536;

#[derive(Default)]
pub(super) struct Small {
    data: Vec<u8>,
    ranges: Vec<Range<usize>>,
    scratch: Vec<u8>,
}

impl Small {
    pub(super) fn fits(stamp: &Stamp) -> bool {
        stamp.kind == Kind::File && stamp.size <= SMALL as u64
    }

    pub(super) fn receive(
        &mut self,
        io: &mut Connection,
        path: &Path,
        stamp: &Stamp,
        verify: bool,
        cancel: &Cancellation,
    ) -> io::Result<(Staged, Option<Frame>)> {
        if !Self::fits(stamp) {
            return Err(invalid());
        }
        self.scratch.resize((stamp.size as usize).max(1), 0);
        self.data.resize(stamp.size as usize, 0);
        parse(io, path, stamp, |io, current| {
            self.ranges.clear();
            receive_body(
                io,
                current,
                verify,
                cancel,
                &mut self.scratch,
                None,
                |pos, bytes| {
                    let range = pos as usize..pos as usize + bytes.len();
                    self.data[range.clone()].copy_from_slice(bytes);
                    self.ranges.push(range);
                    Ok(())
                },
            )
        })
    }

    pub(super) fn install(
        &mut self,
        reply: (Staged, Option<Frame>),
        stamp: &Stamp,
        dir: &File,
        slot: &OsStr,
        cancel: &Cancellation,
    ) -> io::Result<Staged> {
        let (staged, frame) = reply;
        let Some(frame) = frame else {
            return Ok(staged);
        };
        cancel.check()?;
        scan::check_name(slot)?;
        let current = staged.revision.as_ref().unwrap_or(stamp);
        let (actual, digest) =
            regular(current, dir, slot, cancel, &mut self.scratch, |file, _| {
                for range in &self.ranges {
                    cancel.check()?;
                    file.write_all_at(&self.data[range.clone()], range.start as u64)?;
                }
                Ok(Ok(frame))
            })?
            .map_err(|_| invalid())?;
        complete(staged, stamp, dir, slot, actual, digest)
    }
}

fn non_regular(
    io: &mut Connection,
    stamp: &Stamp,
    dir: &File,
    slot: &OsStr,
    cancel: &Cancellation,
) -> io::Result<Stamp> {
    // Finish the potentially blocking reply before creating any private name.
    // An interrupted connection cannot supply a stamp for the cleanup pass.
    cancel.check()?;
    let incoming = match &tag(io)? {
        b"ATTR" => Some(attrs::Incoming::non_regular(io, stamp.kind)?),
        #[cfg(target_os = "linux")]
        b"NONE" if stamp.kind == Kind::Link => None,
        _ => return Err(unsupported()),
    };
    expect(io, b"OKAY")?;
    cancel.check()?;
    install_non_regular(incoming, stamp, dir, slot, cancel)
}

pub(super) fn install_non_regular(
    incoming: Option<attrs::Incoming>,
    stamp: &Stamp,
    dir: &File,
    slot: &OsStr,
    cancel: &Cancellation,
) -> io::Result<Stamp> {
    let install = |file: Option<&File>, created: &Stamp| {
        let result = match (incoming, file) {
            (Some(attrs), Some(file)) => attrs.apply(attrs::Destination::new(file)?, cancel),
            (None, None) => Ok(()),
            _ => Err(unsupported()),
        };
        // apply can observe cancellation between creation and the first
        // metadata write. Remove only an unchanged, exclusively created slot.
        if result
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::Interrupted)
        {
            stage::remove_slot(dir, slot, created)?;
        }
        result
    };
    match stamp.kind {
        Kind::Dir => {
            let (file, actual) = tree::new_directory(dir, slot, stamp)?;
            install(Some(&file), &actual)?;
            let live = scan::lookup(dir, slot)?;
            if (live.dev, live.ino, live.mode) != (actual.dev, actual.ino, actual.mode) {
                return Err(invalid());
            }
            Ok(live)
        }
        Kind::Link if stamp.links == 1 => {
            use rustix::fs::{AtFlags, Timestamps, UTIME_OMIT};
            fs::symlinkat(stamp.target.as_deref().ok_or_else(invalid)?, dir, slot)?;
            let original = scan::lookup(dir, slot)?;
            if original.kind != Kind::Link || original.links != 1 || original.target != stamp.target
            {
                return Err(invalid());
            }
            let file = metadata_file(dir, slot, &original)?;
            install(file.as_ref(), &original)?;
            #[cfg(target_os = "macos")]
            if scan::lookup(dir, slot)?.mode != stamp.mode {
                fs::chmodat(
                    dir,
                    slot,
                    Mode::from_raw_mode(stamp.mode as u16),
                    AtFlags::SYMLINK_NOFOLLOW,
                )?;
            }
            let mut times = Timestamps {
                last_access: Default::default(),
                last_modification: Default::default(),
            };
            times.last_access.tv_nsec = UTIME_OMIT;
            times.last_modification.tv_sec = stamp.mtime.0;
            times.last_modification.tv_nsec = stamp.mtime.1 as _;
            fs::utimensat(dir, slot, &times, AtFlags::SYMLINK_NOFOLLOW)?;
            let actual = scan::lookup(dir, slot)?;
            if actual.links != 1 || actual.target != stamp.target {
                return Err(invalid());
            }
            if (actual.dev, actual.ino) != (original.dev, original.ino) {
                return Err(invalid());
            }
            Ok(actual)
        }
        _ => Err(unsupported()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use tempfile::NamedTempFile;

    #[cfg(target_os = "macos")]
    #[test]
    fn cancelled_setgid_metadata_removes_the_probed_slot() -> io::Result<()> {
        use std::os::unix::fs::{fchown, MetadataExt};
        let tmp = tempfile::tempdir()?;
        let root = File::open(tmp.path())?;
        // Darwin inherits the parent's group. Trigger the setgid probe when
        // the test account belongs to another group as well.
        let groups = std::process::Command::new("/usr/bin/id")
            .arg("-G")
            .output()?;
        assert!(groups.status.success());
        // SAFETY: getegid takes no arguments.
        let primary = unsafe { libc::getegid() };
        if let Some(group) = String::from_utf8_lossy(&groups.stdout)
            .split_whitespace()
            .map(|s| s.parse::<u32>().unwrap())
            .find(|&g| g != primary)
        {
            fchown(&root, None, Some(group))?;
            assert_eq!(root.metadata()?.gid(), group);
        }
        let mut stamp = scan::metadata(fs::fstat(&root)?)?;
        stamp.mode = 0o2700;
        let mut data = Vec::new();
        attrs::send(&mut data, &root)?;
        let incoming = attrs::Incoming::non_regular(&mut data.as_slice(), Kind::Dir)?;
        let cancel = Cancellation::default();
        cancel.cancel();
        let error = install_non_regular(Some(incoming), &stamp, &root, OsStr::new("slot"), &cancel)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted, "{error}");
        assert_eq!(std::fs::read_dir(tmp.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn interrupted_metadata_leaves_no_unrecorded_private_slot() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = File::open(tmp.path())?;
        std::fs::create_dir(tmp.path().join("folder"))?;
        std::os::unix::fs::symlink("../absent//literal", tmp.path().join("link"))?;
        for name in ["folder", "link"] {
            let name = OsStr::new(name);
            let stamp = scan::lookup(&root, name)?;
            let mut data = Vec::new();
            if let Some(file) = metadata_file(&root, name, &stamp)? {
                data.extend_from_slice(b"ATTR");
                attrs::send(&mut data, &file)?;
            } else {
                data.extend_from_slice(b"NONE");
            }
            for tail in [b"OKA".as_slice(), b"GONE", b"FAIL\0\0\0\x05stale"] {
                let reply = [data.as_slice(), tail].concat();
                let mut input = Connection::fixture(io::Cursor::new(reply));
                non_regular(
                    &mut input,
                    &stamp,
                    &root,
                    OsStr::new("slot"),
                    &Cancellation::default(),
                )
                .unwrap_err();
                assert_eq!(
                    scan::lookup(&root, OsStr::new("slot")).unwrap_err().kind(),
                    io::ErrorKind::NotFound
                );
                assert_eq!(scan::lookup(&root, name)?, stamp);
            }
            for cancel_at_ack in [true, false] {
                let cancel = Cancellation::default();
                let token = cancel.clone();
                let mut ack = b"OKAY".as_slice();
                let tail = Input(move |buf: &mut [u8]| {
                    if !cancel_at_ack {
                        return Ok(0);
                    }
                    token.cancel();
                    ack.read(buf)
                });
                let mut input = Connection::fixture(io::Cursor::new(data.clone()).chain(tail));
                let err = non_regular(&mut input, &stamp, &root, OsStr::new("slot"), &cancel)
                    .unwrap_err();
                let expected = if cancel_at_ack {
                    io::ErrorKind::Interrupted
                } else {
                    io::ErrorKind::UnexpectedEof
                };
                assert_eq!(err.kind(), expected);
                assert_eq!(
                    std::fs::symlink_metadata(tmp.path().join("slot"))
                        .unwrap_err()
                        .kind(),
                    io::ErrorKind::NotFound
                );
                assert_eq!(scan::lookup(&root, name)?, stamp);
            }
        }
        Ok(())
    }

    #[test]
    fn incomplete_metadata_reply_preserves_live_destination() -> io::Result<()> {
        let src = NamedTempFile::new()?;
        let dst = NamedTempFile::new()?;
        fs::fsetxattr(&dst, "user.keep", b"old", fs::XattrFlags::empty())?;
        let mut reply = b"ATTR".to_vec();
        attrs::send(&mut reply, src.as_file())?;
        for tail in [b"".as_slice(), b"OKA", b"FAIL\0\0\0\x05stale", b"GONE"] {
            let input = [reply.as_slice(), tail].concat();
            let pinned = attrs::Destination::new(dst.as_file())?;
            assert!(receive_metadata(
                &mut input.as_slice(),
                Some(pinned),
                &Cancellation::default()
            )
            .is_err());
            let mut value = [0; 3];
            assert_eq!(fs::fgetxattr(&dst, "user.keep", &mut value[..])?, 3);
            assert_eq!(&value, b"old");
        }
        Ok(())
    }

    #[test]
    fn final_metadata_ack_rechecks_cancellation_and_destination() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let src = NamedTempFile::new_in(root.path())?;
        let mut reply = b"ATTR".to_vec();
        attrs::send(&mut reply, src.as_file())?;
        for change in ["cancel", "link", "edit"] {
            let dst = NamedTempFile::new_in(root.path())?;
            fs::fsetxattr(&dst, "user.keep", b"old", fs::XattrFlags::empty())?;
            let pinned = attrs::Destination::new(dst.as_file())?;
            let cancel = Cancellation::default();
            let mut ack = b"OKAY".as_slice();
            let mut input = reply.as_slice().chain(Input(|buf: &mut [u8]| {
                match change {
                    "cancel" => cancel.cancel(),
                    "link" => std::fs::hard_link(dst.path(), root.path().join("alias"))?,
                    "edit" => dst.as_file().write_all_at(b"changed", 0)?,
                    _ => unreachable!(),
                }
                ack.read(buf)
            }));
            let err = receive_metadata(&mut input, Some(pinned), &cancel).unwrap_err();
            if change == "cancel" {
                assert_eq!(err.kind(), io::ErrorKind::Interrupted);
            }
            assert!(ack.is_empty());
            let mut value = [0; 3];
            assert_eq!(fs::fgetxattr(&dst, "user.keep", &mut value[..])?, 3);
            assert_eq!(&value, b"old");
        }
        Ok(())
    }
}
