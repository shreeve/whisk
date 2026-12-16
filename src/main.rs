use std::env;
use std::io::{self, IsTerminal};
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;
use std::time::{Duration, Instant};
use whisk::plan::{Filters, Plan};
use whisk::Transport;

const HELP: &str = "Usage: whisk [OPTIONS] [--] SOURCE DESTINATION

Copy a file or directory into a new target. One end may be [USER@]HOST:PATH.
SSH uses your normal OpenSSH config and starts ~/.local/bin/whisk on the host.
WHISK_TRANSPORT=auto|ssh|direct selects the remote data path (default auto).
A final / on DESTINATION appends the source name.
The enclosing directory must exist. Existing targets are never replaced.

  -q, --quiet     Report warnings and errors only
  -v, --verbose   Show paths, buffer waits, and transfer totals
  --unsafe-links  Preserve absolute or escaping symlinks (default skips and warns)
  --exclude NAME  Skip this exact name at any depth, repeatable
  -h, --help      Print help
  -V, --version   Print version";

fn run() -> io::Result<()> {
    if let Some(mode) = env::args_os().nth(1) {
        if env::args_os().len() == 2 && mode.as_bytes().starts_with(b"--whisk-") {
            return whisk::helper(&mode);
        }
    }
    let mut filters = Filters::default();
    let mut quiet = false;
    let mut verbose = false;
    let mut options = true;
    let mut operands = Vec::new();
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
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
                Some("--unsafe-links") => {
                    filters.unsafe_links = true;
                    continue;
                }
                Some("--exclude") => {
                    filters.exclude(
                        args.next()
                            .ok_or_else(|| io::Error::other("--exclude requires a name"))?,
                    )?;
                    continue;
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
    let mut plan = Plan::new(src, dst)?;
    plan.filters = filters;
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
        let bytes = report.stream_bytes;
        match report.transport {
            Transport::Direct => eprintln!("whisk: {bytes} archive bytes over direct TLS 1.3 (AES-128-GCM), SSH control"),
            Transport::Ssh(n) => eprintln!("whisk: {bytes} archive bytes over {n} SSH channel(s)"),
            Transport::Local => eprintln!(
                "whisk: {bytes} archive bytes, peak {}/{} blocks, sender waited {:.3}s, receiver waited {:.3}s",
                report.peak, report.capacity, report.sender_wait.as_secs_f64(), report.receiver_wait.as_secs_f64()
            ),
        }
    }
    if !quiet {
        let host = plan
            .destination
            .host
            .as_deref()
            .map(|h| format!("{h}:"))
            .unwrap_or_default();
        let elapsed = start.elapsed().as_secs_f64().max(1e-9);
        eprintln!(
            "whisk: {} entries, {} bytes in {:.3}s ({:.1} MB/s) -> {host}{:?}",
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
