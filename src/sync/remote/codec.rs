//! Messages between two copies of this version. Review rows look the same as
//! in the spill file, so both computers must agree on the byte order.
use super::*;
use crate::Skipped;
use std::io::Read;

pub(super) fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid engine message")
}

pub(super) fn send(w: &mut impl Write, tag: &[u8; 4], data: &[u8]) -> io::Result<()> {
    // One write for a short message, so that it wakes `ssh` only once.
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

/// A byte that is not the expected answer: the start of FAIL and a reason, or
/// nothing that belongs here.
pub(super) fn unexpected(first: u8, r: &mut impl Read) -> io::Error {
    if first != b'F' {
        return invalid();
    }
    match wire::read(r) {
        Ok(rest) if &rest == b"AIL" => wire::failure(r).unwrap_or_else(|e| e),
        Ok(_) => invalid(),
        Err(e) => e,
    }
}

/// Leaving a review closes the connection, which is no error at this point.
/// Even a single byte must be followed by the rest of a tag.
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
        assert!(review_command(&mut &b"PASS"[..n]).is_err());
    }
    assert_eq!(review_command(&mut &b"PASS"[..]).unwrap(), Some(*b"PASS"));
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

/// One listed item, without its device, which is the same for a whole tree.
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
    let kind = Kind::ALL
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
    ];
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
    wire::path(&mut data, req.rename.as_deref().unwrap_or_default())?;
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
    let rename = Some(path(r)?.into_os_string()).filter(|n| !n.is_empty());
    Ok((
        direction,
        Request {
            source,
            destination,
            scope,
            excluded,
            rename,
            mode,
            quick_mode,
            verify_content,
        },
    ))
}

pub(super) fn put_paths(data: &mut Vec<u8>, paths: &[PathBuf]) -> io::Result<()> {
    data.extend_from_slice(&(paths.len() as u32).to_be_bytes());
    paths.iter().try_for_each(|path| put_path(data, path))
}

pub(super) fn paths(r: &mut impl Read) -> io::Result<Vec<PathBuf>> {
    let count = u32::from_be_bytes(wire::read(r)?);
    (0..count).map(|_| path(r)).collect()
}

pub(super) fn put_question(w: &mut impl Write, question: &Question) -> io::Result<()> {
    let (kind, paths) = question.parts();
    let mut data = vec![kind];
    put_paths(&mut data, &paths)?;
    send(w, b"FIND", &data)
}

pub(super) fn question(r: &mut impl Read) -> io::Result<Question> {
    let kind = wire::read::<1>(r)?[0];
    let mut paths = paths(r)?;
    // The sender's shell leaves the "~" of `host:~/x` alone. It means the home
    // folder on this computer, where this program starts.
    for path in &mut paths {
        if let Ok(rest) = path.strip_prefix("~") {
            *path = Path::new(".").join(rest);
        }
    }
    Question::from_parts(kind, paths).ok_or_else(invalid)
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
        s.attention as u64,
        s.kept as u64,
    ] {
        data.extend_from_slice(&n.to_be_bytes());
    }
    data.extend_from_slice(&[s.empty_source.into()]);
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
        attention: number(r)? as usize,
        kept: number(r)? as usize,
        empty_source: flag(r)?,
    })
}

/// What the person agreed to. The number of omissions shows that both ends
/// mean the same review.
pub(super) fn put_approval(
    w: &mut impl Write,
    approval: Approval,
    summary: &Summary,
) -> io::Result<()> {
    let (new, consent) = match approval {
        Approval::New => (true, Consent::default()),
        Approval::Sync(consent) => (false, consent),
    };
    let mut data = vec![new.into(), consent.confirm_empty.into()];
    data.extend_from_slice(&(consent.deletions as u64).to_be_bytes());
    data.extend_from_slice(&(summary.skipped_conflicts as u64).to_be_bytes());
    send(w, b"PASS", &data)
}

pub(super) fn get_approval(r: &mut impl Read, summary: &Summary) -> io::Result<Approval> {
    let new = flag(r)?;
    let consent = Consent {
        confirm_empty: flag(r)?,
        deletions: number(r)? as usize,
    };
    if number(r)? != summary.skipped_conflicts as u64 {
        return Err(invalid());
    }
    Ok(if new {
        Approval::New
    } else {
        Approval::Sync(consent)
    })
}

pub(super) fn put_outcome(w: &mut impl Write, value: &Outcome) -> io::Result<()> {
    let mut data = Vec::new();
    for n in [value.items as u64, value.bytes] {
        data.extend_from_slice(&n.to_be_bytes());
    }
    put_skipped(&mut data, &value.skipped)?;
    send(w, b"DONE", &data)?;
    send(w, b"SEAL", &[])
}

pub(super) fn outcome(r: &mut impl Read) -> io::Result<Outcome> {
    let out = Outcome {
        items: number(r)? as usize,
        bytes: number(r)?,
        skipped: skipped(r)?,
    };
    expect(r, b"SEAL")?;
    Ok(out)
}

pub(super) fn put_skipped(data: &mut Vec<u8>, items: &[Skipped]) -> io::Result<()> {
    data.extend_from_slice(&(items.len() as u64).to_be_bytes());
    for item in items {
        let mut kinds = Skipped::KINDS.iter();
        let kind = kinds.position(|&k| k == item.kind).ok_or_else(invalid)?;
        data.push(kind as u8);
        put_path(data, &item.path)?;
    }
    Ok(())
}

pub(super) fn skipped(r: &mut impl Read) -> io::Result<Vec<Skipped>> {
    let mut items = Vec::new();
    for _ in 0..number(r)? {
        let kind = wire::read::<1>(r)?[0] as usize;
        let kind = *Skipped::KINDS.get(kind).ok_or_else(invalid)?;
        let path = path(r)?;
        scan::check_path(&path)?;
        items.push(Skipped { path, kind });
    }
    Ok(items)
}

#[test]
fn an_outcome_arrives_whole_or_not_at_all() -> io::Result<()> {
    let skipped = |(i, kind): (usize, &&'static str)| Skipped {
        path: format!("folder/{i}").into(),
        kind,
    };
    let sent = Outcome {
        items: 7,
        bytes: u64::MAX,
        skipped: Skipped::KINDS.iter().enumerate().map(skipped).collect(),
    };
    let mut data = Vec::new();
    put_outcome(&mut data, &sent)?;
    let mut input = &data[..];
    expect(&mut input, b"DONE")?;
    for n in 0..input.len() {
        assert!(outcome(&mut &input[..n]).is_err(), "{n}");
    }
    assert_eq!(outcome(&mut input)?, sent);
    Ok(())
}
