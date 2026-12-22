//! Private to one comparison. The scratch file contains only record blocks;
//! their boundaries, checksums, and later protection decisions stay in memory.
use super::scan::{Kind, Stamp};
use super::{Action, Reason, Record, Row};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::FileExt;
use xxhash_rust::xxh3::xxh3_64;

const MEMORY_ROWS: usize = 1024;
const MEMORY_BYTES: usize = 256 * 1024;
const BLOCK_ROWS: usize = 256;
const BLOCK_BYTES: usize = 64 * 1024;

#[derive(Debug)]
struct Block {
    end_row: usize,
    end_byte: u64,
    checksum: u64,
}

#[derive(Debug, Default)]
pub(super) struct Store {
    len: usize,
    file: Option<File>,
    blocks: Vec<Block>,
    pending: Vec<u8>,
    // One bit per row: confirmed deletion, directory timestamp restoration,
    // or a blocked exchange with aliases outside the reviewed set.
    deletions: Vec<u64>,
}

impl Store {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn spilled(&self) -> bool {
        self.file.is_some()
    }

    pub(super) fn push(
        &mut self,
        record: Record,
        scratch: impl FnOnce() -> io::Result<File>,
    ) -> io::Result<()> {
        let start = self.pending.len();
        if let Err(error) =
            encode(&mut self.pending, &record).and_then(|()| self.spill_if_full(scratch))
        {
            self.pending.truncate(start);
            return Err(error);
        }
        if self.len % 64 == 0 {
            self.deletions.push(0);
        }
        if record.row.action == Action::Delete {
            self.deletions[self.len / 64] |= 1 << (self.len % 64);
        }
        self.len += 1;
        Ok(())
    }

    fn spill_if_full(&mut self, scratch: impl FnOnce() -> io::Result<File>) -> io::Result<()> {
        let end = self.len + 1;
        if self.file.is_none() {
            if end <= MEMORY_ROWS && self.pending.len() <= MEMORY_BYTES {
                return Ok(());
            }
            self.file = Some(scratch()?);
            return self.flush_block(end);
        }
        // Align with sequential review pages again after an early byte cutoff.
        if end % BLOCK_ROWS == 0 || self.pending.len() >= BLOCK_BYTES {
            self.flush_block(end)?;
        }
        Ok(())
    }

    pub(super) fn protect(&mut self, index: usize) -> io::Result<()> {
        let bit = 1 << (index % 64);
        if index >= self.len || self.deletions[index / 64] & bit == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a pending review deletion",
            ));
        }
        self.deletions[index / 64] &= !bit;
        Ok(())
    }

    pub(super) fn restore_directory(&mut self, index: usize) {
        self.deletions[index / 64] |= 1 << (index % 64);
    }

    // A matched directory promoted from Skip, not an independent metadata edit.
    pub(super) fn restores_directory(&self, index: usize, row: &Row) -> bool {
        row.action == Action::Metadata
            && row.reason == Reason::Directory
            && self.deletions[index / 64] & (1 << (index % 64)) != 0
    }

    pub(super) fn block_link_change(&mut self, index: usize) {
        self.deletions[index / 64] |= 1 << (index % 64);
    }

    pub(super) fn finish(&mut self) -> io::Result<()> {
        if self.spilled() {
            self.flush_block(self.len)?;
            self.pending = Vec::new();
        }
        Ok(())
    }

    fn flush_block(&mut self, end_row: usize) -> io::Result<()> {
        let file = self.file.as_ref().ok_or_else(invalid)?;
        if !self.pending.is_empty() {
            let offset = self.blocks.last().map_or(0, |b| b.end_byte);
            file.write_all_at(&self.pending, offset)?;
            self.blocks.push(Block {
                end_row,
                end_byte: offset + self.pending.len() as u64,
                checksum: xxh3_64(&self.pending),
            });
            self.pending.clear();
        }
        Ok(())
    }

    pub(super) fn page(&self, offset: usize, limit: usize) -> io::Result<Vec<Record>> {
        let end = offset.saturating_add(limit).min(self.len);
        if offset >= end {
            return Ok(Vec::new());
        }
        let mut page = Vec::with_capacity(end - offset);
        let mut buffer = Vec::new();
        let mut block = self.blocks.partition_point(|b| b.end_row <= offset);
        let (mut first, mut pos) = self.blocks[..block]
            .last()
            .map_or((0, 0), |b| (b.end_row, b.end_byte));
        while first < end {
            // Disk lengths come exclusively from the in-memory index.
            let (mut data, next) = if let Some(b) = self.blocks.get(block) {
                buffer.resize((b.end_byte - pos) as usize, 0);
                self.file
                    .as_ref()
                    .ok_or_else(invalid)?
                    .read_exact_at(&mut buffer, pos)?;
                if xxh3_64(&buffer) != b.checksum {
                    return Err(invalid());
                }
                pos = b.end_byte;
                (buffer.as_slice(), b.end_row)
            } else {
                (self.pending.as_slice(), self.len)
            };
            for index in first..next.min(end) {
                let payload = field(&mut data)?;
                if index < offset {
                    continue;
                }
                let mut record = decode(payload)?;
                let marked = self.deletions[index / 64] & (1 << (index % 64)) != 0;
                if record.row.action == Action::Delete && !marked {
                    record.row.action = Action::Protect;
                    record.row.reason = Reason::ProtectedChild;
                } else if record.row.action == Action::Skip && marked {
                    if record.row.reason != Reason::Directory {
                        return Err(invalid());
                    }
                    record.row.action = Action::Metadata;
                } else if matches!(record.row.action, Action::Replace | Action::Metadata) && marked
                {
                    record.row.action = Action::Conflict;
                    record.row.reason = Reason::HardLink;
                    record.row.bytes_to_copy = 0;
                }
                page.push(record);
            }
            if next <= end && !data.is_empty() {
                return Err(invalid());
            }
            first = next;
            block += 1;
        }
        Ok(page)
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid sync review record")
}

// Each length-prefixed payload ends with the raw path. Native byte order
// and enum discriminants are local to this process.
pub(super) fn encode(out: &mut Vec<u8>, record: &Record) -> io::Result<()> {
    let start = out.len();
    out.extend_from_slice(&[0; 4]);
    let row = &record.row;
    out.extend_from_slice(&[
        row.action as u8 | (u8::from(record.digest.is_some()) << 7),
        row.reason as u8,
    ]);
    if let Some(digest) = record.digest {
        out.extend_from_slice(&digest.to_ne_bytes());
    }
    out.extend_from_slice(&row.bytes_to_copy.to_ne_bytes());
    out.extend_from_slice(&row.bytes_read_per_side.to_ne_bytes());
    for stamp in [&record.source, &record.destination] {
        let Some(s) = stamp else {
            out.push(0);
            continue;
        };
        out.push((1 + s.kind as u8) | (u8::from(s.plain) << 7));
        for value in [s.dev, s.ino, s.links, s.size] {
            out.extend_from_slice(&value.to_ne_bytes());
        }
        out.extend_from_slice(&s.mode.to_ne_bytes());
        for (seconds, nanos) in [s.mtime, s.ctime] {
            if !(0..1_000_000_000).contains(&nanos) {
                return Err(invalid());
            }
            out.extend_from_slice(&seconds.to_ne_bytes());
            out.extend_from_slice(&(nanos as u32).to_ne_bytes());
        }
        match (s.kind, &s.target) {
            (Kind::Link, Some(target)) => {
                let len = u32::try_from(target.len()).map_err(|_| invalid())?;
                out.extend_from_slice(&len.to_ne_bytes());
                out.extend_from_slice(target.as_bytes());
            }
            (Kind::Link, None) | (_, Some(_)) => return Err(invalid()),
            _ => {}
        }
    }
    out.extend_from_slice(row.path.as_os_str().as_bytes());
    let len = u32::try_from(out.len() - start - 4).map_err(|_| invalid())?;
    out[start..start + 4].copy_from_slice(&len.to_ne_bytes());
    Ok(())
}

fn take<const N: usize>(data: &mut &[u8]) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    data.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn field<'a>(data: &mut &'a [u8]) -> io::Result<&'a [u8]> {
    let len = u32::from_ne_bytes(take(data)?) as usize;
    if len > data.len() {
        return Err(invalid());
    }
    let (bytes, rest) = data.split_at(len);
    *data = rest;
    Ok(bytes)
}

fn timestamp(data: &mut &[u8]) -> io::Result<(i64, i64)> {
    let seconds = i64::from_ne_bytes(take(data)?);
    let nanos = u32::from_ne_bytes(take(data)?);
    if nanos >= 1_000_000_000 {
        return Err(invalid());
    }
    Ok((seconds, nanos.into()))
}

fn stamp(data: &mut &[u8]) -> io::Result<Option<Stamp>> {
    let [tag] = take(data)?;
    if tag == 0 {
        return Ok(None);
    }
    let plain = tag & 0x80 != 0;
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
    .find(|&kind| kind as u8 + 1 == tag & 0x7f)
    .ok_or_else(invalid)?;
    if plain && kind != Kind::File {
        return Err(invalid());
    }
    Ok(Some(Stamp {
        kind,
        plain,
        dev: u64::from_ne_bytes(take(data)?),
        ino: u64::from_ne_bytes(take(data)?),
        links: u64::from_ne_bytes(take(data)?),
        size: u64::from_ne_bytes(take(data)?),
        mode: u32::from_ne_bytes(take(data)?),
        mtime: timestamp(data)?,
        ctime: timestamp(data)?,
        target: if kind == Kind::Link {
            Some(OsString::from_vec(field(data)?.to_vec()))
        } else {
            None
        },
    }))
}

pub(super) fn decode(mut data: &[u8]) -> io::Result<Record> {
    use Action::*;
    use Reason::*;
    let [action, reason] = take(&mut data)?;
    let digest = if action & 0x80 != 0 {
        Some(u128::from_ne_bytes(take(&mut data)?))
    } else {
        None
    };
    let action = action & 0x7f;
    let action = [
        Add, Replace, Metadata, Skip, Keep, Delete, Protect, Conflict,
    ]
    .into_iter()
    .find(|&a| a as u8 == action)
    .ok_or_else(invalid)?;
    let reason = [
        SourceOnly,
        DestinationOnly,
        Occupied,
        TypeMismatch,
        Excluded,
        Special,
        ProtectedChild,
        HardLink,
        PrivilegedMode,
        Directory,
        LinkEqual,
        LinkMismatch,
        Size,
        Empty,
        QuickMatch,
        HeadMismatch,
        TailMismatch,
        ContentMismatch,
        ContentEqual,
        SkippedConflict,
        ConflictAlias,
    ]
    .into_iter()
    .find(|&r| r as u8 == reason)
    .ok_or_else(invalid)?;
    let bytes_to_copy = u64::from_ne_bytes(take(&mut data)?);
    let bytes_read_per_side = u64::from_ne_bytes(take(&mut data)?);
    let source = stamp(&mut data)?;
    let destination = stamp(&mut data)?;
    if data.is_empty() || data.contains(&0) {
        return Err(invalid());
    }
    Ok(Record {
        digest,
        row: Row {
            path: OsString::from_vec(data.to_vec()).into(),
            action,
            reason,
            bytes_to_copy,
            bytes_read_per_side,
        },
        source,
        destination,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deletion(index: usize) -> Record {
        Record {
            digest: None,
            row: Row {
                path: format!("dir/{index}").into(),
                action: Action::Delete,
                reason: Reason::DestinationOnly,
                bytes_to_copy: 0,
                bytes_read_per_side: 0,
            },
            source: None,
            destination: Some(Stamp {
                kind: Kind::Dir,
                plain: false,
                dev: u64::MAX,
                ino: index as u64,
                links: 2,
                size: 128,
                mode: 0o751,
                mtime: (-1234, 999_999_999),
                ctime: (i64::MAX, 1),
                target: None,
            }),
        }
    }

    #[test]
    #[ignore = "optional release measurement of one million synthetic review records"]
    fn measure_million_rows() -> io::Result<()> {
        let mut store = Store::new();
        let start = std::time::Instant::now();
        for i in 0..1_000_000 {
            store.push(deletion(i), tempfile::tempfile)?;
        }
        store.finish()?;
        let built = start.elapsed();
        let index = store.blocks.capacity() * std::mem::size_of::<Block>()
            + store.deletions.capacity() * std::mem::size_of::<u64>();
        let bytes = store.file.as_ref().unwrap().metadata()?.len();
        let start = std::time::Instant::now();
        for (i, record) in super::super::records(&store).enumerate() {
            assert_eq!(record?, deletion(i));
        }
        println!(
            "built={built:?} read_and_checked={:?} index={index} bytes file={bytes} bytes",
            start.elapsed()
        );
        Ok(())
    }

    #[test]
    fn review_windows_and_protection_across_spill() -> io::Result<()> {
        let mut store = Store::new();
        let mut expected = Vec::new();
        let mut opens = 0;
        for i in 0..MEMORY_ROWS + 2 * BLOCK_ROWS + 3 {
            let mut record = deletion(i);
            if i == 0 || i == MEMORY_ROWS {
                record.row.path = OsString::from_vec(b"dir/\xff".to_vec()).into();
                record.row.action = Action::Replace;
                record.row.reason = Reason::LinkMismatch;
                record.row.bytes_to_copy = u64::MAX;
                record.row.bytes_read_per_side = 1 << 63;
                let mut source = record.destination.clone().unwrap();
                source.kind = Kind::Link;
                source.target = Some(OsString::from_vec(b"//../\xfe".to_vec()));
                record.source = Some(source);
            }
            expected.push(record.clone());
            store.push(record, || {
                opens += 1;
                tempfile::tempfile()
            })?;
            if i == MEMORY_ROWS - 1 {
                assert!(!store.spilled());
                store.protect(63)?;
                expected[63].row.action = Action::Protect;
                expected[63].row.reason = Reason::ProtectedChild;
                assert_eq!(store.page(0, usize::MAX)?, expected);
            }
        }
        assert_eq!(opens, 1);
        assert!(store.spilled());
        assert!(store.protect(0).is_err());
        assert!(store.protect(63).is_err());
        assert!(store.protect(store.len()).is_err());
        for i in [64, MEMORY_ROWS - 1, MEMORY_ROWS + 1, store.len() - 1] {
            store.protect(i)?;
            expected[i].row.action = Action::Protect;
            expected[i].row.reason = Reason::ProtectedChild;
        }
        assert_eq!(
            store.page(MEMORY_ROWS - 1, 3)?,
            expected[MEMORY_ROWS - 1..MEMORY_ROWS + 2]
        );
        store.finish()?;
        assert_eq!(store.page(0, usize::MAX)?, expected);
        assert_eq!(
            store.page(store.len() - 1, usize::MAX)?,
            expected[store.len() - 1..]
        );
        assert!(store.page(usize::MAX, usize::MAX)?.is_empty());
        assert!(store.page(2, 0)?.is_empty());
        Ok(())
    }

    #[test]
    fn byte_limit_and_failed_spill_preserve_prior_rows() -> io::Result<()> {
        let mut store = Store::new();
        store.push(deletion(0), || panic!("unexpected spill"))?;
        let mut large = deletion(1);
        large.row.path = "d/".repeat(MEMORY_BYTES / 2).into();
        large.row.path.push("leaf");
        assert!(store
            .push(large.clone(), || Err(io::Error::other("no scratch")))
            .is_err());
        assert_eq!(store.len(), 1);
        assert!(!store.spilled());
        assert_eq!(store.page(0, 2)?, [deletion(0)]);
        store.push(large.clone(), tempfile::tempfile)?;
        assert!(store.spilled());
        store.finish()?;
        assert_eq!(store.page(1, 1)?, [large]);
        Ok(())
    }

    #[test]
    fn malformed_lengths_and_tags_fail() -> io::Result<()> {
        let mut store = Store::new();
        store.push(deletion(0), tempfile::tempfile)?;
        store.pending[4] = u8::MAX;
        assert_eq!(
            store.page(0, 1).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        store.pending[4] = Action::Delete as u8;
        store.pending[..4].copy_from_slice(&u32::MAX.to_ne_bytes());
        assert_eq!(
            store.page(0, 1).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        Ok(())
    }

    #[test]
    fn corrupt_and_short_blocks_fail_independently() -> io::Result<()> {
        let mut store = Store::new();
        for i in 0..=MEMORY_ROWS + 1 {
            store.push(deletion(i), tempfile::tempfile)?;
        }
        store.finish()?;
        let file = store.file.as_ref().unwrap();
        file.write_all_at(&[0xff], 4)?;
        assert_eq!(
            store.page(0, 1).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(store.page(MEMORY_ROWS + 1, 1)?, [deletion(MEMORY_ROWS + 1)]);
        file.set_len(file.metadata()?.len() - 1)?;
        assert_eq!(
            store.page(MEMORY_ROWS + 1, 1).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        Ok(())
    }
}
