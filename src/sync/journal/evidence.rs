//! The inspection and the SSH stream share one byte-preserving row codec.
//! Keep block boundaries, checksums, and priority decisions off disk.
use super::{tree, RecoveryEntry, Root, ACTIONS, STATES};
use crate::job::Cancellation;
use crate::ssh::wire;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileExt, MetadataExt};
use xxhash_rust::xxh3::xxh3_64;

const ROWS: usize = 64;
const BYTES: usize = 64 * 1024;
const PAGE: usize = 256;

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid recovery evidence; inspect again",
    )
}

// Inspection has no open source. Write only to an anonymous descriptor:
// even on platforms that need a temporary name it is gone before any data
// is written. On the receiver also exclude the destination and entire store.
pub(super) fn scratch(exclude: &[&Root]) -> io::Result<File> {
    let path = std::env::temp_dir().canonicalize()?;
    let parent = Root::open(&path)?;
    for root in exclude {
        parent.require_outside(root)?;
    }
    let file = tempfile::tempfile_in(path)?;
    parent.check_identity()?;
    let m = file.metadata()?;
    // SAFETY: geteuid takes no arguments and has no side effects.
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.nlink() != 0
        || m.mode() & 0o077 != 0
    {
        return Err(invalid());
    }
    Ok(file)
}

impl RecoveryEntry {
    pub(in crate::sync) fn read(r: &mut impl Read) -> io::Result<Self> {
        let [a, s, installed] = wire::read(r)?;
        if installed > 1 {
            return Err(invalid());
        }
        let live = u64::from_be_bytes(wire::read(r)?);
        let retained = u64::from_be_bytes(wire::read(r)?);
        let path = wire::get_path(r)?;
        tree::validate(&path)?;
        let mut text = || {
            wire::get_path(r)?
                .into_os_string()
                .into_string()
                .map_err(|_| invalid())
        };
        let expected = text()?;
        let observed = (live != u64::MAX).then(&mut text).transpose()?;
        let private = (retained != u64::MAX).then(&mut text).transpose()?;
        let slot = if retained == u64::MAX {
            None
        } else {
            let slot = wire::get_path(r)?;
            tree::validate(&slot)?;
            Some(slot)
        };
        Ok(Self {
            path,
            action: ACTIONS.get(a as usize).ok_or_else(invalid)?,
            state: STATES.get(s as usize).ok_or_else(invalid)?,
            installed: installed != 0,
            expected,
            observed,
            private,
            live: (live != u64::MAX).then_some(live),
            slot,
            retained: (retained != u64::MAX).then_some(retained),
        })
    }

    pub(in crate::sync) fn write(&self, w: &mut impl Write) -> io::Result<usize> {
        let action = ACTIONS
            .iter()
            .position(|a| *a == self.action)
            .ok_or_else(invalid)?;
        let state = STATES
            .iter()
            .position(|s| *s == self.state)
            .ok_or_else(invalid)?;
        w.write_all(&[action as u8, state as u8, self.installed.into()])?;
        w.write_all(&self.live.unwrap_or(u64::MAX).to_be_bytes())?;
        w.write_all(&self.retained.unwrap_or(u64::MAX).to_be_bytes())?;
        wire::path(w, self.path.as_os_str())?;
        wire::path(w, OsStr::new(&self.expected))?;
        for text in [&self.observed, &self.private].into_iter().flatten() {
            wire::path(w, OsStr::new(text))?;
        }
        if let Some(slot) = &self.slot {
            wire::path(w, slot.as_os_str())?;
        }
        Ok(state)
    }
}

#[derive(Debug, Default)]
struct Block {
    end: usize,
    offset: u64,
    bytes: usize,
    checksum: u64,
    // A final hard-link check can invalidate a previously published row.
    uncertain: u64,
    // Per-class counts, converted to cumulative ends when sealed.
    counts: [usize; 3],
}

/// Evidence in stable review order. Read with `page`; discard the inspection
/// on any I/O or checksum error. Dropping the report releases its scratch file.
#[derive(Debug, Default)]
pub struct RecoveryEntries {
    file: Option<File>,
    blocks: Vec<Block>,
    pending: Vec<u8>,
    counts: [usize; 3],
    len: usize,
}

impl RecoveryEntries {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn spilled(&self) -> bool {
        self.file.is_some()
    }

    pub(in crate::sync) fn push(
        &mut self,
        row: RecoveryEntry,
        exclude: &[&Root],
    ) -> io::Result<()> {
        let priority = row.write(&mut self.pending)?;
        self.counts[priority] += 1;
        self.len += 1;
        if self.len - self.blocks.last().map_or(0, |b| b.end) >= ROWS || self.pending.len() >= BYTES
        {
            if self.file.is_none() {
                self.file = Some(scratch(exclude)?);
            }
            self.flush()?;
        }
        Ok(())
    }

    pub(super) fn flush(&mut self) -> io::Result<()> {
        if self.pending.is_empty() || self.blocks.last().is_some_and(|b| b.end == self.len) {
            return Ok(());
        }
        let offset = self.blocks.last().map_or(0, |b| b.offset + b.bytes as u64);
        let block = Block {
            end: self.len,
            offset,
            bytes: self.pending.len(),
            checksum: xxh3_64(&self.pending),
            counts: std::mem::take(&mut self.counts),
            uncertain: 0,
        };
        if let Some(file) = &self.file {
            file.write_all_at(&self.pending, offset)?;
            self.pending.clear();
        }
        self.blocks.push(block);
        Ok(())
    }

    pub(super) fn uncertain(&mut self, index: usize) -> io::Result<()> {
        let pos = self.blocks.partition_point(|b| b.end <= index);
        let start = self.blocks[..pos].last().map_or(0, |b| b.end);
        let block = self.blocks.get_mut(pos).ok_or_else(invalid)?;
        block.uncertain |= 1 << (index - start);
        block.counts[2] = block.counts[2].checked_sub(1).ok_or_else(invalid)?;
        block.counts[0] += 1;
        Ok(())
    }

    pub(in crate::sync) fn finish(&mut self) -> io::Result<()> {
        self.flush()?;
        if self.spilled() {
            self.pending = Vec::new();
        }
        for block in &mut self.blocks {
            for (end, total) in block.counts.iter_mut().zip(&mut self.counts) {
                *total += *end;
                *end = *total;
            }
        }
        Ok(())
    }

    fn load<'a>(&'a self, block: &Block, buffer: &'a mut Vec<u8>) -> io::Result<&'a [u8]> {
        let data = if let Some(file) = &self.file {
            buffer.resize(block.bytes, 0);
            file.read_exact_at(buffer, block.offset)?;
            buffer.as_slice()
        } else {
            self.pending.as_slice()
        };
        if xxh3_64(data) != block.checksum {
            return Err(invalid());
        }
        Ok(data)
    }

    pub(in crate::sync) fn validate(
        &self,
        expected: usize,
        cancel: &Cancellation,
    ) -> io::Result<()> {
        if self.len != expected {
            return Err(invalid());
        }
        if let Some(file) = &self.file {
            let last = self.blocks.last().ok_or_else(invalid)?;
            if file.metadata()?.len() != last.offset + last.bytes as u64 {
                return Err(invalid());
            }
        }
        let mut buffer = Vec::new();
        for block in &self.blocks {
            cancel.check()?;
            self.load(block, &mut buffer)?;
        }
        Ok(())
    }

    /// Stable uncertainty, staged, then published order. Each page seeks
    /// directly to the first relevant block of each requested class.
    pub fn page(&self, mut offset: usize, limit: usize) -> io::Result<Vec<RecoveryEntry>> {
        if !(1..=PAGE).contains(&limit) || offset > self.len {
            return Err(invalid());
        }
        let mut rows = Vec::with_capacity(limit.min(self.len - offset));
        let mut buffer = Vec::new();
        for (class, state) in STATES.iter().enumerate() {
            if offset >= self.counts[class] {
                offset -= self.counts[class];
                continue;
            }
            let pos = self.blocks.partition_point(|b| b.counts[class] <= offset);
            let mut previous = self.blocks[..pos].last().map_or(0, |b| b.counts[class]);
            for block in &self.blocks[pos..] {
                if previous == block.counts[class] {
                    continue;
                }
                let mut data = self.load(block, &mut buffer)?;
                let mut mask = block.uncertain;
                while !data.is_empty() {
                    let mut row = RecoveryEntry::read(&mut data)?;
                    if mask & 1 != 0 {
                        row.state = STATES[0];
                    }
                    mask >>= 1;
                    if row.state == *state {
                        if previous >= offset {
                            rows.push(row);
                            if rows.len() == limit {
                                return Ok(rows);
                            }
                        }
                        previous += 1;
                    }
                }
                if previous != block.counts[class] {
                    return Err(invalid());
                }
            }
            offset = 0;
        }
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    fn entry(i: usize) -> RecoveryEntry {
        let path = std::path::PathBuf::from(format!("{i}")).join(OsStr::from_bytes(b"raw-\xff\n"));
        RecoveryEntry {
            slot: Some(std::path::Path::new("tree").join(&path)),
            path,
            action: ACTIONS[i % 4],
            state: STATES[i % 3],
            expected: "metadata".into(),
            observed: Some("other".into()),
            private: Some("stored".into()),
            live: Some(1),
            retained: Some(2),
            installed: false,
        }
    }

    #[test]
    fn spill_keeps_binary_names_late_changes_and_stable_pages() -> io::Result<()> {
        let mut rows = RecoveryEntries::default();
        let mut expected = Vec::new();
        for i in 0..(ROWS * 3 + 3) {
            rows.push(entry(i), &[])?;
            expected.push(entry(i));
            assert_eq!(rows.spilled(), i + 1 >= ROWS);
        }
        rows.flush()?;
        for i in [2, 65, 191, 194] {
            assert_eq!(expected[i].state, "Published");
            expected[i].state = "Uncertain";
            rows.uncertain(i)?;
        }
        expected.sort_by_key(|r| STATES.iter().position(|s| *s == r.state));
        rows.finish()?;
        assert_eq!(rows.pending.capacity(), 0);
        assert_eq!(rows.blocks.len(), 4);
        assert_eq!(rows.file.as_ref().unwrap().metadata()?.nlink(), 0);
        rows.validate(expected.len(), &Cancellation::default())?;
        for offset in (0..expected.len()).step_by(17) {
            assert_eq!(
                rows.page(offset, 17)?,
                expected[offset..(offset + 17).min(expected.len())]
            );
        }
        assert!(rows.page(expected.len(), PAGE)?.is_empty());
        assert!(rows.page(0, 0).is_err());
        assert!(rows.page(0, PAGE + 1).is_err());
        assert!(rows.page(usize::MAX, 1).is_err());
        Ok(())
    }

    #[test]
    fn unread_corrupt_block_prevents_disposal() -> io::Result<()> {
        use crate::sync::{
            inspect_recovery, manage_recovery, Mode, RecoveryAction, Request, Scope,
        };
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir()?;
        let base = tmp.path().canonicalize()?;
        let mut req = Request::new(base.join("src"), base.join("dst"), Scope::All);
        req.mode = Mode::Copy;
        let store = base.join("recovery");
        for dir in [&req.source, &req.destination, &store] {
            fs::create_dir(dir)?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        for i in 0..=ROWS {
            fs::write(req.source.join(i.to_string()), [])?;
        }
        let job = req.compare(&Cancellation::default())?.approve_copy(&req)?;
        let id = job.id().to_owned();
        assert!(job.execute(&req, &store)?.complete());
        let inspect = || inspect_recovery(&req.destination, &store, &id);
        let dispose = |report| {
            manage_recovery(
                &req.destination,
                &store,
                &id,
                report,
                RecoveryAction::DisposeComplete,
            )
        };
        let report = inspect()?;
        assert!(report.disposable);
        let rows = &report.entries;
        rows.file
            .as_ref()
            .unwrap()
            .write_all_at(&[0xff], rows.blocks[1].offset)?;
        assert_eq!(rows.page(0, 1)?.len(), 1);
        assert_eq!(
            dispose(report).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        dispose(inspect()?)
    }

    #[test]
    fn byte_threshold_tampering_truncation_and_excluded_roots() -> io::Result<()> {
        let tmp = Root::open(&std::env::temp_dir().canonicalize()?)?;
        assert!(scratch(&[&tmp]).is_err());
        let mut rows = RecoveryEntries::default();
        let mut big = entry(0);
        big.expected = "x".repeat(BYTES - 1);
        rows.push(big, &[])?;
        assert!(rows.spilled());
        rows.push(entry(1), &[])?;
        rows.finish()?;
        let file = rows.file.as_ref().unwrap();
        let offset = rows.blocks[1].offset;
        file.write_all_at(&[0xff], offset)?;
        assert_eq!(
            rows.page(1, 1).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(rows.validate(2, &Cancellation::default()).is_err());
        file.set_len(offset)?;
        assert!(rows.page(1, 1).is_err());
        assert!(rows.validate(2, &Cancellation::default()).is_err());
        Ok(())
    }
}
