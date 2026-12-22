//! The private peer is version matched. Review blocks use the same codec as
//! the spill file, with the byte order checked during job setup.
use super::*;
use crate::ssh::wire;
use std::io::{Read, Write};

pub(super) fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid engine message")
}

pub(super) fn send(w: &mut impl Write, tag: &[u8; 4], data: &[u8]) -> io::Result<()> {
    #[cfg(feature = "profile-sync")]
    {
        use crate::profile as p;
        match tag {
            b"STAT" => p::count(&p::STAT, 1),
            b"MISS" => p::count(&p::MISS, 1),
            b"NEXT" => p::count(&p::NEXT, 1),
            b"HASH" => p::count(&p::HASH, 1),
            b"DATA" => p::count(&p::DATA, 1),
            b"LIST" | b"PAIR" => p::count(&p::LIST, 1),
            b"META" => p::count(&p::META, 1),
            _ => (),
        }
    }
    // A per-name version check should wake the SSH process only once.
    if data.is_empty() {
        w.write_all(tag)?;
    } else if data.len() <= 508 {
        let mut block = [0; 512];
        block[..4].copy_from_slice(tag);
        block[4..4 + data.len()].copy_from_slice(data);
        w.write_all(&block[..4 + data.len()])?;
    } else {
        w.write_all(tag)?;
        w.write_all(data)?;
    }
    w.flush()
}

pub(super) fn tag(r: &mut impl Read) -> io::Result<[u8; 4]> {
    match wire::read(r)? {
        t if &t == b"FAIL" => Err(wire::failure(r)?),
        t => Ok(t),
    }
}

// Dropping an unapproved review closes the command stream. EOF is only a
// dismissal at this boundary. Even a single byte requires a complete tag.
pub(super) fn review_command(r: &mut impl Read) -> io::Result<Option<[u8; 4]>> {
    let mut cmd = [0; 4];
    if r.read(&mut cmd[..1])? == 0 {
        return Ok(None);
    }
    r.read_exact(&mut cmd[1..])?;
    if &cmd == b"FAIL" {
        return Err(wire::failure(r)?);
    }
    Ok(Some(cmd))
}

#[test]
fn only_clean_eof_dismisses_a_review() {
    assert_eq!(review_command(&mut &b""[..]).unwrap(), None);
    for n in 1..4 {
        assert!(review_command(&mut &b"EXEC"[..n]).is_err());
    }
    assert_eq!(review_command(&mut &b"EXEC"[..]).unwrap(), Some(*b"EXEC"));
}

pub(super) fn expect(r: &mut impl Read, expected: &[u8; 4]) -> io::Result<()> {
    if &tag(r)? != expected {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn number(r: &mut impl Read) -> io::Result<u64> {
    Ok(u64::from_be_bytes(wire::read(r)?))
}

pub(super) fn flag(r: &mut impl Read) -> io::Result<bool> {
    match wire::read::<1>(r)? {
        [0] => Ok(false),
        [1] => Ok(true),
        _ => Err(invalid()),
    }
}

pub(super) fn put_path(w: &mut impl Write, path: &Path) -> io::Result<()> {
    wire::path(w, path.as_os_str())
}

pub(super) fn path(r: &mut impl Read) -> io::Result<PathBuf> {
    let path = wire::get_path(r)?;
    if path.as_os_str().as_bytes().contains(&0) {
        return Err(invalid());
    }
    Ok(path)
}

pub(super) fn get_record(r: &mut impl Read) -> io::Result<Record> {
    let len = u32::from_ne_bytes(wire::read(r)?) as usize;
    if len > 256 * 1024 {
        return Err(invalid());
    }
    let mut data = vec![0; len];
    r.read_exact(&mut data)?;
    let record = store::decode(&data)?;
    if record.digest.is_some() {
        return Err(invalid());
    }
    for stamp in [&record.source, &record.destination].into_iter().flatten() {
        if stamp.links == 0
            || stamp.mode & !0o7777 != 0
            || stamp
                .target
                .as_ref()
                .is_some_and(|t| t.is_empty() || t.as_bytes().contains(&0))
        {
            return Err(invalid());
        }
    }
    Ok(record)
}

pub(super) fn put_entry(data: &mut Vec<u8>, path: &Path, stamp: &Stamp) -> io::Result<()> {
    store::encode(
        data,
        &Record {
            digest: None,
            row: Row {
                path: path.to_owned(),
                action: Action::Add,
                reason: Reason::SourceOnly,
                bytes_to_copy: 0,
                bytes_read_per_side: 0,
            },
            source: Some(stamp.clone()),
            destination: None,
        },
    )
}

/// One listed item. The device is the same for a whole tree.
pub(super) fn put_stamp(data: &mut Vec<u8>, s: &Stamp) -> io::Result<()> {
    data.push(s.kind as u8 | u8::from(s.plain) << 7);
    data.extend_from_slice(&s.mode.to_be_bytes());
    for n in [s.ino, s.links, s.size] {
        data.extend_from_slice(&n.to_be_bytes());
    }
    for (seconds, nanos) in [s.mtime, s.ctime] {
        data.extend_from_slice(&seconds.to_be_bytes());
        data.extend_from_slice(&(nanos as u32).to_be_bytes());
    }
    if s.kind == Kind::Link {
        wire::path(data, s.target.as_deref().ok_or_else(invalid)?)?;
    }
    Ok(())
}

pub(super) fn get_stamp(r: &mut impl Read, dev: u64) -> io::Result<Stamp> {
    let fixed = wire::read::<53>(r)?;
    let mut data = &fixed[..];
    let code = wire::read::<1>(&mut data)?[0];
    let kind = [
        Kind::Dir,
        Kind::File,
        Kind::Link,
        Kind::Pipe,
        Kind::Socket,
        Kind::Character,
        Kind::Block,
        Kind::Special,
    ]
    .into_iter()
    .find(|&k| k as u8 == code & 0x7f)
    .ok_or_else(invalid)?;
    let mode = u32::from_be_bytes(wire::read(&mut data)?);
    let (ino, links, size) = (number(&mut data)?, number(&mut data)?, number(&mut data)?);
    let mut time = || -> io::Result<(i64, i64)> {
        let seconds = i64::from_be_bytes(wire::read(&mut data)?);
        Ok((seconds, u32::from_be_bytes(wire::read(&mut data)?).into()))
    };
    let (mtime, ctime) = (time()?, time()?);
    let target = match kind {
        Kind::Link => Some(path(r)?.into_os_string()),
        _ => None,
    };
    if links == 0
        || mode & !0o7777 != 0
        || mtime.1.max(ctime.1) >= 1_000_000_000
        || target.as_ref().is_some_and(|t| t.is_empty())
    {
        return Err(invalid());
    }
    Ok(Stamp {
        kind,
        dev,
        ino,
        links,
        size,
        mode,
        mtime,
        ctime,
        target,
        plain: code & 0x80 != 0,
    })
}

pub(super) fn entry(r: &mut impl Read) -> io::Result<(PathBuf, Stamp)> {
    let item = get_record(r)?;
    if item.destination.is_some()
        || item.row.action != Action::Add
        || item.row.reason != Reason::SourceOnly
    {
        return Err(invalid());
    }
    Ok((item.row.path, item.source.ok_or_else(invalid)?))
}

pub(super) fn put_request(
    w: &mut impl Write,
    direction: Direction,
    req: &Request,
) -> io::Result<()> {
    let mut data = vec![
        u8::from(cfg!(target_endian = "little")),
        u8::from(direction == Direction::Push),
        req.mode as u8,
        req.quick_mode.into(),
        req.verify_content.into(),
        req.stream_copy.into(),
    ];
    for revision in req.pane_revisions {
        data.extend_from_slice(&revision.to_be_bytes());
    }
    put_path(&mut data, &req.source)?;
    put_path(&mut data, &req.destination)?;
    let selected = match &req.scope {
        Scope::All => &[][..],
        Scope::Selected(names) if !names.is_empty() => names.as_slice(),
        _ => return Err(invalid()),
    };
    for names in [selected, &req.excluded] {
        for name in names {
            scan::check_name(name)?;
            wire::path(&mut data, name)?;
            if data.len() > 16 * 1024 * 1024 {
                return Err(invalid());
            }
        }
        wire::path(&mut data, OsStr::new(""))?;
    }
    send(w, b"SYNC", &data)
}

pub(super) fn request(r: &mut impl Read) -> io::Result<(Direction, Request)> {
    if flag(r)? != cfg!(target_endian = "little") {
        return Err(invalid());
    }
    let direction = if flag(r)? {
        Direction::Push
    } else {
        Direction::Pull
    };
    let code = wire::read::<1>(r)?[0];
    let mode = [Mode::Copy, Mode::Update, Mode::Mirror]
        .into_iter()
        .find(|m| *m as u8 == code)
        .ok_or_else(invalid)?;
    let quick_mode = flag(r)?;
    let verify_content = flag(r)?;
    let stream_copy = flag(r)?;
    let pane_revisions = [number(r)?, number(r)?];
    let source = path(r)?;
    let destination = path(r)?;
    let mut remaining = 16usize * 1024 * 1024;
    let mut names = || -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        loop {
            let name = path(r)?.into_os_string();
            if name.is_empty() {
                return Ok(names);
            }
            scan::check_name(&name)?;
            remaining = remaining.checked_sub(name.len() + 4).ok_or_else(invalid)?;
            names.push(name);
        }
    };
    let selected = names()?;
    let scope = if selected.is_empty() {
        Scope::All
    } else {
        Scope::Selected(selected)
    };
    let excluded = names()?;
    Ok((
        direction,
        Request {
            source,
            destination,
            scope,
            excluded,
            mode,
            quick_mode,
            verify_content,
            stream_copy,
            pane_revisions,
        },
    ))
}

pub(super) fn put_summary(data: &mut Vec<u8>, s: &Summary) {
    for n in [
        s.bytes_to_copy,
        s.bytes_read_per_side,
        s.deletions as u64,
        s.conflicts as u64,
        s.quick_matches as u64,
        s.skipped as u64,
        s.skipped_conflicts as u64,
    ] {
        data.extend_from_slice(&n.to_be_bytes());
    }
    data.extend_from_slice(&[
        s.quick_mode_available.into(),
        s.empty_source.into(),
        s.streaming.into(),
    ]);
}

pub(super) fn summary(r: &mut impl Read) -> io::Result<Summary> {
    Ok(Summary {
        bytes_to_copy: number(r)?,
        bytes_read_per_side: number(r)?,
        deletions: number(r)? as usize,
        conflicts: number(r)? as usize,
        quick_matches: number(r)? as usize,
        skipped: number(r)? as usize,
        skipped_conflicts: number(r)? as usize,
        quick_mode_available: flag(r)?,
        empty_source: flag(r)?,
        streaming: flag(r)?,
    })
}

const SKIPS: [&str; 14] = [
    crate::Skipped::PIPE,
    crate::Skipped::SOCKET,
    crate::Skipped::CHARACTER,
    crate::Skipped::BLOCK,
    crate::Skipped::OTHER,
    "missing source",
    "changed source",
    crate::Skipped::CONFLICT,
    crate::Skipped::CONFLICT_ALIAS,
    crate::Skipped::DENIED,
    crate::Skipped::GONE,
    crate::Skipped::EXISTS,
    direct::TAKEN,
    direct::FAILED,
];

pub(super) fn put_outcome(w: &mut impl Write, value: &CopyOutcome) -> io::Result<()> {
    let (a, b, c, d) = value.evidence;
    let mut data = vec![value.committed.into(), value.pending.into()];
    for n in [
        value.planned as u64,
        value.bytes_to_copy,
        value.published as u64,
        value.published_bytes,
        value.staged as u64,
        value.uncertain as u64,
        a,
        b,
        c,
        d,
        value.skipped.len() as u64,
    ] {
        data.extend_from_slice(&n.to_be_bytes());
    }
    send(w, b"DONE", &data)?;
    for item in &value.skipped {
        let kind = SKIPS
            .iter()
            .position(|&s| s == item.kind)
            .ok_or_else(invalid)?;
        w.write_all(&[kind as u8])?;
        put_path(w, &item.path)?;
    }
    send(w, b"SEAL", &[])
}

pub(super) fn outcome(r: &mut impl Read) -> io::Result<CopyOutcome> {
    let mut out = CopyOutcome {
        committed: flag(r)?,
        pending: flag(r)?,
        planned: number(r)? as usize,
        bytes_to_copy: number(r)?,
        published: number(r)? as usize,
        published_bytes: number(r)?,
        staged: number(r)? as usize,
        uncertain: number(r)? as usize,
        evidence: (number(r)?, number(r)?, number(r)?, number(r)?),
        skipped: Vec::new(),
    };
    if out.pending && out.committed {
        return Err(invalid());
    }
    for _ in 0..number(r)? {
        let kind = *SKIPS
            .get(wire::read::<1>(r)?[0] as usize)
            .ok_or_else(invalid)?;
        let path = path(r)?;
        tree::validate(&path)?;
        out.skipped.push(crate::Skipped { path, kind });
    }
    expect(r, b"SEAL")?;
    Ok(out)
}
