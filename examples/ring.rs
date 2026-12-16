//! Bounded, two-thread relay for large sequential transfers.
//! Binary data goes to stdout and queue statistics go to stderr.

use std::env;
use std::fs::File;
use std::io::{self, IsTerminal};
use std::os::fd::AsFd;
use std::process::ExitCode;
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
        Some(b'k' | b'K') => (&s[..s.len() - 1], 1usize << 10),
        Some(b'm' | b'M') => (&s[..s.len() - 1], 1usize << 20),
        Some(b'g' | b'G') => (&s[..s.len() - 1], 1usize << 30),
        _ => (s, 1),
    };
    digits
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_mul(multiplier))
        .filter(|&n| n > 0)
        .ok_or_else(|| invalid("invalid size, try 1m or 256m"))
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
            "-h" | "--help" => {
                eprintln!("{HELP}");
                return Ok(());
            }
            _ => return Err(invalid(&format!("unknown flag {arg}\n{HELP}"))),
        }
    }
    let slots = memory / block;
    if memory % block != 0 || !(2..=1_048_576).contains(&slots) || memory > isize::MAX as usize {
        return Err(invalid("use 2 to 1048576 whole blocks, e.g. -b 1m -m 256m"));
    }
    if io::stdout().is_terminal() {
        return Err(invalid(
            "redirect binary stdout to a file or another process",
        ));
    }

    // File avoids the terminal-oriented line handling in std::io::Stdout.
    let input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let mut output = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    if sync && !output.metadata()?.is_file() {
        return Err(invalid("--sync requires a regular file on stdout"));
    }

    let start = Instant::now();

    let (writer, pipe) = whisk::ring::pipe(slots, block);
    let reader = thread::spawn(move || writer.pump(input));
    let mut mark = start;
    let mut previous = 0u64;
    let (empty, total) = pipe.drain(&mut output, |total, queued| {
        if progress && mark.elapsed() >= Duration::from_secs(1) {
            let now = Instant::now();
            let speed = (total - previous) as f64 / 1e6 / (now - mark).as_secs_f64();
            eprintln!(
                "ring: {:.2} GB  {:.1} MB/s  ready {}/{}",
                total as f64 / 1e9,
                speed,
                queued,
                slots
            );
            previous = total;
            mark = now;
        }
    })?;
    let (full, peak) = reader
        .join()
        .map_err(|_| io::Error::other("reader failed"))??;
    if sync {
        output.sync_all()?;
    }
    let elapsed = start.elapsed().as_secs_f64().max(1e-9);
    eprintln!(
        "ring: {total} bytes in {elapsed:.3} s, {:.1} MB/s, peak ready {peak}/{slots}",
        total as f64 / 1e6 / elapsed
    );
    eprintln!(
        "ring: reader waited for space {:.3} s ({}), writer waited for data {:.3} s ({})",
        full.time.as_secs_f64(),
        full.count,
        empty.time.as_secs_f64(),
        empty.count
    );
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ring: {e}");
            ExitCode::FAILURE
        }
    }
}
