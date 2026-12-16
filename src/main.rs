use std::env;
use std::io::{self, IsTerminal};
use std::process::ExitCode;
use std::time::{Duration, Instant};
use whisk::plan::Plan;

const HELP: &str = "Usage: whisk [OPTIONS] [--] SOURCE DESTINATION

Copy a local file or directory into a new target.
A final / on DESTINATION appends the source name.
The enclosing directory must exist. Existing targets are never replaced.

  -q, --quiet     Report errors only
  -v, --verbose   Show paths, buffer waits, and transfer totals
  -h, --help      Print help
  -V, --version   Print version";

fn run() -> io::Result<()> {
    let mut quiet = false;
    let mut verbose = false;
    let mut options = true;
    let mut operands = Vec::new();
    for arg in env::args_os().skip(1) {
        if options {
            match arg.to_str() {
                Some("--") => {
                    options = false;
                    continue;
                }
                Some("-h" | "--help") => {
                    println!("{HELP}");
                    return Ok(());
                }
                Some("-V" | "--version") => {
                    println!("whisk {}", env!("CARGO_PKG_VERSION"));
                    return Ok(());
                }
                Some("-q" | "--quiet") => {
                    quiet = true;
                    continue;
                }
                Some("-v" | "--verbose") => {
                    verbose = true;
                    continue;
                }
                Some(s) if s.starts_with('-') => {
                    return Err(io::Error::other(format!("unknown option {s:?}\n{HELP}")))
                }
                _ => {}
            }
        }
        operands.push(arg);
    }
    if quiet && verbose {
        return Err(io::Error::other("choose either --quiet or --verbose"));
    }
    let [src, dst]: [std::ffi::OsString; 2] =
        operands.try_into().map_err(|_| io::Error::other(HELP))?;
    let plan = Plan::new(src, dst)?;
    if verbose {
        eprintln!(
            "whisk: {:?}  {:?} -> {:?}",
            plan.placement(),
            plan.source.path,
            plan.destination.path
        );
    }
    let start = Instant::now();
    let mut last = start;
    let interactive = !quiet && io::stderr().is_terminal();
    let result = whisk::copy(&plan, |bytes| {
        if interactive && last.elapsed() >= Duration::from_secs(1) {
            last = Instant::now();
            eprint!(
                "\rwhisk: {:.1} MB copied, {:.1} MB/s    ",
                bytes as f64 / 1e6,
                bytes as f64 / 1e6 / start.elapsed().as_secs_f64()
            );
        }
    });
    if last != start {
        eprintln!();
    }
    let report = result?;
    if verbose {
        eprintln!("whisk: {} archive bytes, peak {}/{} blocks, sender waited {:.3}s, receiver waited {:.3}s",
            report.stream_bytes,report.peak,report.capacity,report.sender_wait.as_secs_f64(),report.receiver_wait.as_secs_f64());
    }
    if !quiet {
        let elapsed = start.elapsed().as_secs_f64().max(1e-9);
        eprintln!(
            "whisk: {} entries, {} bytes in {:.3}s ({:.1} MB/s) -> {:?}",
            report.entries,
            report.bytes,
            elapsed,
            report.bytes as f64 / 1e6 / elapsed,
            report.target
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("whisk: {err}");
            ExitCode::FAILURE
        }
    }
}
