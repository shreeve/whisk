//! Bounded, recycling pipe shared by Whisk and the standalone relay.
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};
#[derive(Default)]
pub struct Wait {
    pub count: u64,
    pub time: Duration,
}

impl Wait {
    // Measure only actual queue misses. Time inside read/write is separate.
    fn take<T>(&mut self, queue: &Receiver<T>) -> Option<T> {
        match queue.try_recv() {
            Ok(value) => Some(value),
            Err(TryRecvError::Disconnected) => None,
            Err(TryRecvError::Empty) => {
                let start = Instant::now();
                let result = queue.recv().ok();
                self.time += start.elapsed();
                self.count += 1;
                result
            }
        }
    }
}

type Block = Box<[u8]>;
type Ready = (Block, usize);

// Fill each slot across short pipe reads, including interrupted system calls.
fn fill(input: &mut impl Read, block: &mut [u8]) -> io::Result<usize> {
    let mut used = 0;
    while used < block.len() {
        match input.read(&mut block[used..]) {
            Ok(0) => break,
            Ok(n) => used += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(used)
}

pub struct Writer {
    free: Receiver<Block>,
    ready: SyncSender<Ready>,
    queued: Arc<AtomicUsize>,
    pending: Option<Ready>,
    pub wait: Wait,
    pub peak: usize,
}

pub struct Reader {
    ready: Receiver<Ready>,
    recycle: SyncSender<Block>,
    queued: Arc<AtomicUsize>,
    current: Option<Ready>,
    offset: usize,
    pub wait: Wait,
    pub bytes: u64,
}

pub fn pipe(slots: usize, size: usize) -> (Writer, Reader) {
    Pool::default().pipe(slots, size)
}

/// Buffers belong to a single transfer session. Reuse them between extents
/// without retaining file data globally or changing stream boundaries.
#[derive(Default)]
pub(crate) struct Pool(Vec<Block>);

impl Pool {
    pub(crate) fn pipe(&mut self, slots: usize, size: usize) -> (Writer, Reader) {
        assert!(slots > 0 && size > 0);
        let (recycle, free) = sync_channel(slots);
        let (publish, ready) = sync_channel(slots);
        for _ in 0..slots {
            let block = self
                .0
                .pop()
                .filter(|b| b.len() == size)
                .unwrap_or_else(|| vec![0; size].into_boxed_slice());
            recycle.send(block).unwrap();
        }
        let queued = Arc::new(AtomicUsize::new(0));
        (
            Writer {
                free,
                ready: publish,
                queued: queued.clone(),
                pending: None,
                wait: Wait::default(),
                peak: 0,
            },
            Reader {
                ready,
                recycle,
                queued,
                current: None,
                offset: 0,
                wait: Wait::default(),
                bytes: 0,
            },
        )
    }
}

fn closed() -> io::Error {
    io::ErrorKind::BrokenPipe.into()
}

impl Writer {
    fn publish(&mut self, value: Ready) -> io::Result<()> {
        self.peak = self.peak.max(self.queued.fetch_add(1, Relaxed) + 1);
        self.ready.send(value).map_err(|_| closed())
    }

    // The relay can read directly into slots without an intermediate copy.
    pub fn pump(self, input: impl Read) -> io::Result<(Wait, usize)> {
        self.fill_slots(input, None)
    }

    // Only for a paired drain: drop the publishing end before collecting
    // returned slots so the consumer sees EOF and releases its sender.
    pub(crate) fn pump_reuse(self, input: impl Read, pool: &mut Pool) -> io::Result<(Wait, usize)> {
        self.fill_slots(input, Some(pool))
    }

    fn fill_slots(
        mut self,
        mut input: impl Read,
        mut pool: Option<&mut Pool>,
    ) -> io::Result<(Wait, usize)> {
        while let Some(mut block) = self.wait.take(&self.free) {
            let used = fill(&mut input, &mut block)?;
            if used == 0 {
                if let Some(p) = &mut pool {
                    p.0.push(block);
                }
                break;
            }
            let last = used < block.len();
            self.publish((block, used))?;
            if last {
                break;
            }
        }
        if let Some(p) = pool {
            drop(self.ready);
            p.0.extend(self.free);
        }
        Ok((self.wait, self.peak))
    }
}

impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        if self.pending.is_none() {
            self.pending = Some((self.wait.take(&self.free).ok_or_else(closed)?, 0));
        }
        let (block, used) = self.pending.as_mut().unwrap();
        let n = bytes.len().min(block.len() - *used);
        block[*used..*used + n].copy_from_slice(&bytes[..n]);
        *used += n;
        if *used == block.len() {
            self.flush()?;
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        if let Some(ready) = self.pending.take() {
            self.publish(ready)?;
        }
        Ok(())
    }
}

impl Reader {
    fn next_block(&mut self) -> Option<Ready> {
        let slot = self.wait.take(&self.ready)?;
        self.queued.fetch_sub(1, Relaxed);
        Some(slot)
    }

    pub fn drain(
        mut self,
        mut output: impl Write,
        mut progress: impl FnMut(u64, usize),
    ) -> io::Result<(Wait, u64)> {
        while let Some((data, used)) = self.next_block() {
            output.write_all(&data[..used])?;
            self.bytes += used as u64;
            let _ = self.recycle.send(data);
            progress(self.bytes, self.queued.load(Relaxed));
        }
        output.flush()?;
        Ok((self.wait, self.bytes))
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.current.is_none() {
            self.current = self.next_block();
            self.offset = 0;
        }
        let Some((data, used)) = self.current.as_ref() else {
            return Ok(0);
        };
        let n = buf.len().min(*used - self.offset);
        buf[..n].copy_from_slice(&data[self.offset..self.offset + n]);
        self.offset += n;
        self.bytes += n as u64;
        if self.offset == *used {
            let (data, _) = self.current.take().unwrap();
            let _ = self.recycle.send(data);
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn reuse_slots_across_unaligned_spans_without_replaying_prior_bytes() {
        let mut pool = Pool::default();
        for size in [2048, 0, 13, 256, 513] {
            let input = vec![size as u8; size];
            let mut out = Vec::new();
            let (tx, rx) = pool.pipe(4, 128);
            thread::scope(|scope| {
                let task = scope.spawn(|| tx.pump_reuse(input.as_slice(), &mut pool));
                rx.drain(&mut out, |_, _| {}).unwrap();
                task.join().unwrap().unwrap();
            });
            assert_eq!(out, input);
            assert_eq!(pool.0.len(), 4);
        }
    }

    #[test]
    fn byte_pipe_handles_partial_writes_and_wraparound() {
        for n in [0, 1, 31, 32, 33, 64, 65, 2049] {
            let input: Vec<_> = (0..n).map(|i| (i % 251) as u8).collect();
            let (mut tx, mut rx) = pipe(2, 32);
            thread::scope(|scope| {
                let bytes = &input;
                scope.spawn(move || {
                    for part in bytes.chunks(7) {
                        tx.write_all(part).unwrap();
                    }
                    tx.flush().unwrap();
                    assert!(tx.peak <= 2);
                });
                let mut output = Vec::new();
                rx.read_to_end(&mut output).unwrap();
                assert_eq!(output, input);
                assert_eq!(rx.bytes, n as u64);
            });
        }
    }

    #[test]
    fn disconnected_receiver_wakes_full_writer() {
        let (mut tx, rx) = pipe(2, 8);
        tx.write_all(&[1; 16]).unwrap();
        let sender = thread::spawn(move || tx.write_all(&[1; 8]));
        drop(rx);
        assert_eq!(
            sender.join().unwrap().unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    #[test]
    fn relay_propagates_write_errors_after_short_write() {
        struct Full(bool);
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                if self.0 {
                    return Err(io::Error::other("disk full"));
                }
                self.0 = true;
                Ok(1)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let (mut tx, rx) = pipe(2, 8);
        tx.write_all(&[0; 8]).unwrap();
        drop(tx);
        let result = rx.drain(Full(false), |_, _| {});
        assert_eq!(result.err().unwrap().to_string(), "disk full");
    }
}
