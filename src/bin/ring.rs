//! Bounded, two-thread relay for large sequential transfers.
//! Binary data goes to stdout and queue statistics go to stderr.

use std::env;
use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::AsFd;
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const HELP: &str = "Usage: ring [-b BLOCK] [-m MEMORY] [-p] [--sync] < input > output
  -b     output block size, default 1m
  -m     total buffer capacity, default 128m, multiple of BLOCK, at least 2 blocks
  -p     report progress to stderr during writes
  --sync wait for sync_all at the end (regular output file only)
Sizes use binary k, m or g suffixes. A final partial block is never padded.";

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

fn size(s: &str) -> io::Result<usize> {
    let (digits, multiplier) = match s.as_bytes().last() {
        Some(b'k' | b'K') => (&s[..s.len()-1], 1usize << 10),
        Some(b'm' | b'M') => (&s[..s.len()-1], 1usize << 20),
        Some(b'g' | b'G') => (&s[..s.len()-1], 1usize << 30),
        _ => (s, 1),
    };
    digits.parse::<usize>().ok().and_then(|n| n.checked_mul(multiplier))
        .filter(|&n| n > 0).ok_or_else(|| invalid("invalid size, try 1m or 256m"))
}

#[derive(Default)]
struct Wait {
    count: u64,
    time: Duration,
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

fn producer(mut input: File, free: Receiver<Block>, ready: SyncSender<Ready>,
            queued: Arc<AtomicUsize>) -> io::Result<(Wait, usize)> {
    let mut full = Wait::default();
    let mut peak = 0;
    while let Some(mut block) = full.take(&free) {
        let used = fill(&mut input, &mut block)?;
        if used == 0 { break; }
        let last = used < block.len();
        peak = peak.max(queued.fetch_add(1, Relaxed) + 1);
        if ready.send((block, used)).is_err() || last { break; }
    }
    Ok((full, peak))
}

fn run() -> io::Result<()> {
    let mut block = 1usize << 20;
    let mut memory = 128usize << 20;
    let (mut progress, mut sync) = (false, false);
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-b" => block = size(&args.next().ok_or_else(|| invalid("-b needs a size"))?)?,
            "-m" => memory = size(&args.next().ok_or_else(|| invalid("-m needs a size"))?)?,
            "-p" => progress = true,
            "--sync" => sync = true,
            "-h" | "--help" => { eprintln!("{HELP}"); return Ok(()); }
            _ => return Err(invalid(&format!("unknown flag {arg}\n{HELP}"))),
        }
    }
    let slots = memory / block;
    if memory % block != 0 || !(2..=1_048_576).contains(&slots) || memory > isize::MAX as usize {
        return Err(invalid("use 2 to 1048576 whole blocks, e.g. -b 1m -m 256m"));
    }
    if io::stdout().is_terminal() {
        return Err(invalid("redirect binary stdout to a file or another process"));
    }

    // File avoids the terminal-oriented line handling in std::io::Stdout.
    let input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let mut output = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    if sync && !output.metadata()?.is_file() {
        return Err(invalid("--sync requires a regular file on stdout"));
    }

    let start = Instant::now();
    let (recycle, free) = sync_channel::<Block>(slots);
    let (publish, ready) = sync_channel::<Ready>(slots);
    for _ in 0..slots {
        recycle.send(vec![0u8; block].into_boxed_slice()).unwrap();
    }
    let queued = Arc::new(AtomicUsize::new(0));
    let depth = Arc::clone(&queued);
    let reader = thread::spawn(move || producer(input, free, publish, depth));
    let mut empty = Wait::default();
    let mut total = 0u64;
    let mut mark = start;
    let mut previous = 0u64;
    while let Some((data, used)) = empty.take(&ready) {
        queued.fetch_sub(1, Relaxed);
        // On a broken pipe or full disk, fail immediately even if stdin is blocked.
        output.write_all(&data[..used])?;
        total += used as u64;
        // After EOF the reader no longer needs its slots back.
        let _ = recycle.send(data);
        if progress && mark.elapsed() >= Duration::from_secs(1) {
            let now = Instant::now();
            let speed = (total - previous) as f64 / 1e6 / (now - mark).as_secs_f64();
            eprintln!("ring: {:.2} GB  {:.1} MB/s  ready {}/{}",
                      total as f64 / 1e9, speed, queued.load(Relaxed), slots);
            previous = total;
            mark = now;
        }
    }
    let (full, peak) = reader.join().map_err(|_| io::Error::other("reader failed"))??;
    if sync { output.sync_all()?; }
    let elapsed = start.elapsed().as_secs_f64().max(1e-9);
    eprintln!("ring: {total} bytes in {elapsed:.3} s, {:.1} MB/s, peak ready {peak}/{slots}",
              total as f64 / 1e6 / elapsed);
    eprintln!("ring: reader waited for space {:.3} s ({}), writer waited for data {:.3} s ({})",
              full.time.as_secs_f64(), full.count, empty.time.as_secs_f64(), empty.count);
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => { eprintln!("ring: {e}"); ExitCode::FAILURE }
    }
}
