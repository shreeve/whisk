//! Move a range of a file in blocks. For a long range, a second thread reads
//! ahead while this one writes.
use super::*;
use std::ops::Range;
use std::sync::mpsc;

/// Both computers cut a range into blocks of this size. A block is announced
/// only once it has been read, so a file that becomes shorter cannot leave
/// the receiver waiting.
pub(super) const BLOCK: usize = 1024 * 1024;
/// Shorter ranges are not worth a second thread.
const LONG: u64 = 8 * BLOCK as u64;

/// The data of a range stopped before its end.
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

/// Blocks to use again for the next range.
#[derive(Default)]
pub(super) struct Pool(Vec<Box<[u8]>>);

impl Pool {
    fn block(&mut self) -> Box<[u8]> {
        self.0
            .pop()
            .unwrap_or_else(|| vec![0; BLOCK].into_boxed_slice())
    }
}

/// Move a range in blocks, with up to `slots` of them between the two ends.
pub(super) fn transfer(
    range: Range<u64>,
    slots: usize,
    pool: &mut Pool,
    cancel: &Cancellation,
    mut read: impl FnMut(u64, &mut [u8]) -> io::Result<()> + Send,
    mut write: impl FnMut(u64, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut at = range.start;
    let size = |at: u64| (range.end - at).min(BLOCK as u64) as usize;
    if range.end - at < LONG {
        let mut block = pool.block();
        let result = (|| {
            while at < range.end {
                cancel.check()?;
                let data = &mut block[..size(at)];
                read(at, data)?;
                write(at, data)?;
                at += data.len() as u64;
            }
            Ok(())
        })();
        pool.0.push(block);
        return result;
    }
    let (ready, filled) = mpsc::sync_channel::<(Box<[u8]>, u64)>(slots);
    let (recycle, free) = mpsc::channel();
    std::thread::scope(|scope| {
        let reader = std::thread::Builder::new().spawn_scoped(scope, || {
            #[cfg(target_os = "macos")]
            let _policy = scan::inhibit_hydration()?;
            // Own both ends here, so that the writer sees when this one ends.
            let (ready, free) = (ready, free);
            let (mut at, mut made) = (range.start, 0);
            let mut result = Ok(());
            while at < range.end {
                let block = match free.try_recv() {
                    Ok(block) => Some(block),
                    Err(_) if made < slots => {
                        made += 1;
                        Some(pool.block())
                    }
                    Err(_) => free.recv().ok(),
                };
                let Some(mut block) = block else { break };
                let len = size(at);
                result = cancel.check().and_then(|()| read(at, &mut block[..len]));
                if result.is_err() || ready.send((block, at)).is_err() {
                    break;
                }
                at += len as u64;
            }
            drop(ready);
            pool.0.extend(free);
            result
        })?;
        let mut written = Ok(());
        for (block, at) in &filled {
            written = cancel.check().and_then(|()| write(at, &block[..size(at)]));
            let _ = recycle.send(block);
            if written.is_err() {
                break;
            }
        }
        // Release a reader that still waits for either end.
        drop((filled, recycle));
        let read = reader
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("sync worker panicked")));
        written.and(read)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_block_arrives_in_order_and_is_used_again() -> io::Result<()> {
        let cancel = Cancellation::default();
        let mut pool = Pool::default();
        for len in [
            0,
            1,
            BLOCK,
            LONG as usize - 1,
            LONG as usize,
            LONG as usize + 3,
        ] {
            let input: Vec<u8> = (0..len).map(|i| (i / 7) as u8).collect();
            let mut output = Vec::new();
            let start = 11;
            transfer(
                start..start + len as u64,
                4,
                &mut pool,
                &cancel,
                |at, data| {
                    let at = (at - start) as usize;
                    data.copy_from_slice(&input[at..at + data.len()]);
                    Ok(())
                },
                |at, data| {
                    assert_eq!(at - start, output.len() as u64);
                    output.extend_from_slice(data);
                    Ok(())
                },
            )?;
            assert!(output == input);
            assert!(pool.0.len() <= 5);
        }
        Ok(())
    }

    #[test]
    fn an_error_at_either_end_stops_the_other() {
        let fail = |at: u64, limit| {
            if at >= limit {
                Err(io::Error::other("disk full"))
            } else {
                Ok(())
            }
        };
        for length in [LONG / 2, LONG * 4] {
            for (source, destination) in [(length / 2, length), (length, length / 2)] {
                let error = transfer(
                    0..length,
                    2,
                    &mut Pool::default(),
                    &Cancellation::default(),
                    |at, _| fail(at, source),
                    |at, _| fail(at, destination),
                );
                assert_eq!(error.unwrap_err().to_string(), "disk full");
            }
        }
        let cancel = Cancellation::default();
        let error = transfer(
            0..LONG,
            2,
            &mut Pool::default(),
            &cancel,
            |_, _| Ok(()),
            |_, _| {
                cancel.cancel();
                Ok(())
            },
        );
        assert_eq!(error.unwrap_err().kind(), io::ErrorKind::Interrupted);
    }
}
