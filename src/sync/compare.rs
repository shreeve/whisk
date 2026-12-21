//! Content rounds for two pinned regular files of equal length.

use super::Reason;
use crate::job::Cancellation;
use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::unix::fs::FileExt;
use xxhash_rust::xxh3::Xxh3Default;

const MIB: u64 = 1024 * 1024;
const PROBE: u64 = 16 * 1024;
const BUFFER_SIZE: usize = 256 * 1024;

/// Each range is an independent digest. Only survivors advance to the next
/// round, and the final round always covers the probes again.
pub(super) fn rounds(size: u64) -> impl Iterator<Item = (Range<u64>, Reason)> {
    let head = (size >= MIB).then_some((0..PROBE, Reason::HeadMismatch));
    let tail = (size >= 16 * MIB).then(|| (size - PROBE..size, Reason::TailMismatch));
    head.into_iter()
        .chain(tail)
        .chain([(0..size, Reason::ContentMismatch)])
}

#[derive(Debug)]
pub(super) struct Comparison {
    pub(super) decision: Reason,
    pub(super) bytes_per_side: u64,
    pub(super) metadata_changed: bool,
}

pub(super) struct Comparator {
    buffer: Vec<u8>,
}

impl Default for Comparator {
    fn default() -> Self {
        Self {
            buffer: vec![0; BUFFER_SIZE],
        }
    }
}

impl Comparator {
    pub(super) fn compare(
        &mut self,
        source: &File,
        destination: &File,
        size: u64,
        cancel: &Cancellation,
    ) -> io::Result<Comparison> {
        self.compare_with(
            |buf, offset| source.read_at(buf, offset),
            |buf, offset| destination.read_at(buf, offset),
            size,
            cancel,
        )
    }

    fn compare_with(
        &mut self,
        mut source: impl FnMut(&mut [u8], u64) -> io::Result<usize>,
        mut destination: impl FnMut(&mut [u8], u64) -> io::Result<usize>,
        size: u64,
        cancel: &Cancellation,
    ) -> io::Result<Comparison> {
        let mut bytes_per_side = 0;
        let mut decision = Reason::ContentEqual;
        for (range, mismatch) in rounds(size) {
            let left = self.digest(&mut source, range.clone(), cancel)?;
            let right = self.digest(&mut destination, range.clone(), cancel)?;
            bytes_per_side += range.end - range.start;
            if left != right {
                decision = mismatch;
                break;
            }
        }
        cancel.check()?;
        Ok(Comparison {
            decision,
            bytes_per_side,
            metadata_changed: false,
        })
    }

    pub(super) fn digest(
        &mut self,
        read_at: impl FnMut(&mut [u8], u64) -> io::Result<usize>,
        range: Range<u64>,
        cancel: &Cancellation,
    ) -> io::Result<u128> {
        digest_with(&mut self.buffer, read_at, range, cancel)
    }
}

pub(super) fn digest_with(
    buffer: &mut [u8],
    mut read_at: impl FnMut(&mut [u8], u64) -> io::Result<usize>,
    range: Range<u64>,
    cancel: &Cancellation,
) -> io::Result<u128> {
    let mut hash = Xxh3Default::new();
    let mut offset = range.start;
    while offset < range.end {
        cancel.check()?;
        let len = (range.end - offset).min(buffer.len() as u64) as usize;
        match read_at(&mut buffer[..len], offset) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                hash.update(&buffer[..n]);
                offset += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(hash.digest128())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Reason::{ContentEqual, ContentMismatch, HeadMismatch, TailMismatch};

    fn recording_reader(
        reads: &mut Vec<(u64, usize)>,
        edit: Option<u64>,
    ) -> impl FnMut(&mut [u8], u64) -> io::Result<usize> + '_ {
        move |buf, offset| {
            reads.push((offset, buf.len()));
            buf.fill(0);
            if let Some(at) = edit.filter(|at| (offset..offset + buf.len() as u64).contains(at)) {
                buf[(at - offset) as usize] = 1;
            }
            Ok(buf.len())
        }
    }

    #[test]
    fn exact_reads_and_decisions_on_both_sides() {
        const ONE: u64 = 1 << 20;
        const SIXTEEN: u64 = 16 << 20;
        const SAMPLE: u64 = 16 << 10;
        let mut comparator = Comparator::default();
        let mut check = |size, edit, decision, ranges: &[(u64, u64)]| {
            let mut source = Vec::new();
            let mut destination = Vec::new();
            let result = comparator
                .compare_with(
                    recording_reader(&mut source, None),
                    recording_reader(&mut destination, edit),
                    size,
                    &Cancellation::default(),
                )
                .unwrap();
            let mut expected = Vec::new();
            for &(start, length) in ranges {
                let end = start + length;
                for offset in (start..end).step_by(BUFFER_SIZE) {
                    let len = (end - offset).min(BUFFER_SIZE as u64);
                    expected.push((offset, len as usize));
                }
            }
            assert_eq!(source, expected, "source: size {size}, edit {edit:?}");
            assert_eq!(
                destination, expected,
                "destination: size {size}, edit {edit:?}"
            );
            assert_eq!(result.decision, decision);
            assert_eq!(
                result.bytes_per_side,
                ranges.iter().map(|(_, length)| length).sum::<u64>()
            );
        };

        for n in [1, ONE - 1] {
            check(n, None, ContentEqual, &[(0, n)]);
            check(n, Some(0), ContentMismatch, &[(0, n)]);
        }
        let head = (0, SAMPLE);
        for n in [ONE, ONE + 1, SIXTEEN - 1] {
            check(n, Some(0), HeadMismatch, &[head]);
            check(n, Some(n - 1), ContentMismatch, &[head, (0, n)]);
            check(n, None, ContentEqual, &[head, (0, n)]);
        }
        for n in [SIXTEEN, SIXTEEN + 1] {
            let tail = (n - SAMPLE, SAMPLE);
            check(n, Some(0), HeadMismatch, &[head]);
            check(n, Some(n - 1), TailMismatch, &[head, tail]);
            let all = [head, tail, (0, n)];
            check(n, Some(n / 2), ContentMismatch, &all);
            check(n, None, ContentEqual, &all);
        }
    }

    #[test]
    fn digests_match_xxhsum_h128() {
        // Reference values from the C xxhsum -H128, including a multi-buffer input.
        let mut data = (0..=255u8).cycle().take(1 << 20).collect::<Vec<_>>();
        data.push(b'!');
        let mut comparator = Comparator::default();
        for (bytes, expected) in [
            (&b"a"[..], 0xa96faf705af16834e6c632b61e964e1f_u128),
            (b"abc", 0x06b05ab6733a618578af5f94892f3950),
            (&data[..16384], 0x5266a2381f3587fec96b04ebefa8f6dc),
            (&data[..], 0xb8986fb0b2a602b6a022e20480e5f471),
        ] {
            let digest = comparator
                .digest(
                    |buf, offset| {
                        let start = offset as usize;
                        buf.copy_from_slice(&bytes[start..start + buf.len()]);
                        Ok(buf.len())
                    },
                    0..bytes.len() as u64,
                    &Cancellation::default(),
                )
                .unwrap();
            assert_eq!(digest, expected);
        }
    }

    #[test]
    fn interrupted_and_partial_reads_resume_at_the_first_missing_byte() {
        let mut calls = Vec::new();
        let digest = Comparator::default()
            .digest(
                |buf, offset| {
                    calls.push((offset, buf.len()));
                    if calls.len() == 2 {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    buf[0] = b'a' + (offset - 9) as u8;
                    Ok(1)
                },
                9..12,
                &Cancellation::default(),
            )
            .unwrap();
        assert_eq!(calls, [(9, 3), (10, 2), (10, 2), (11, 1)]);
        assert_eq!(digest, 0x06b05ab6733a618578af5f94892f3950);
    }

    #[test]
    fn truncated_and_failed_reads_cannot_produce_a_decision() {
        use std::io::ErrorKind::{PermissionDenied, UnexpectedEof};
        for kind in [UnexpectedEof, PermissionDenied] {
            let result = Comparator::default().compare_with(
                |buf, _| Ok(buf.len()),
                |_, offset| match offset {
                    0 => Ok(1),
                    _ if kind == UnexpectedEof => Ok(0),
                    _ => Err(kind.into()),
                },
                2,
                &Cancellation::default(),
            );
            assert_eq!(result.unwrap_err().kind(), kind);
        }
    }

    #[test]
    fn cancellation_stops_reads_and_discards_even_the_last_result() {
        let cancel = Cancellation::default();
        let mut comparator = Comparator::default();
        let result = comparator.compare_with(
            |_, offset| {
                assert_eq!(offset, 0);
                cancel.cancel();
                Ok(1)
            },
            |_, _| panic!("destination read after cancellation"),
            2,
            &cancel,
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        let result = comparator.compare_with(
            |_, _| panic!("source read after cancellation"),
            |_, _| unreachable!(),
            1,
            &cancel,
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);

        let other = Cancellation::default();
        let mut read = false;
        let result = comparator.compare_with(
            |_, _| Ok(1),
            |_, _| {
                read = true;
                other.cancel();
                Ok(1)
            },
            1,
            &other,
        );
        assert!(read);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    }
}
