use serde_json::json;
use std::env;
use std::io::Write;
use std::io::{self, IsTerminal, Read};
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;
use std::time::{Duration, Instant};
use whisk::plan::{Filters, Plan};
use whisk::Transport;

mod review;

const HELP: &str = "Usage: whisk [OPTIONS] [--] SOURCE... DESTINATION
       whisk copy [OPTIONS] [--] SOURCE... DESTINATION
       whisk compare [--checksum] [--json] [--] LEFT RIGHT
       whisk verify [--json] [--] LEFT RIGHT
       whisk sync|mirror [--dry-run | --apply ID] [--checksum] [--json] [--] SOURCE DEST

Compare the contents of two existing local directories. Verify reads every
regular file and exits nonzero for differences or incomplete comparisons.
Sync keeps destination extras. Mirror proposes deleting them. Both preview
by default. Review the plan, stop other writers, then repeat with --apply ID.
Use --checksum for XXH3-128 over every regular file. Verify always does this.
Use --exclude NAME to protect an exact basename on both sides at any depth.
There is no Undo. Use -- before a source named like a command.

Copy files and directories in one transfer. One end may be [USER@]HOST:PATH.
For a pull, specify the same SSH host on every source.
SSH uses your normal OpenSSH config and starts ~/.local/bin/whisk on the host.
WHISK_TRANSPORT=auto|ssh|direct selects the remote data path (default auto).
One source: append / to copy into an existing directory, or give a new target.
Multiple sources: keep each name in a destination directory. A final / requires
an existing directory. Without /, a missing directory is created.
The enclosing directory must exist. Existing targets are never replaced.
Whisk copies symlinks as written, even if they point outside the copy.
It skips and reports named pipes, sockets, and devices.

  -q, --quiet     Report warnings and errors only
  -v, --verbose   Show paths, buffer waits, and transfer totals
  --json          Emit newline-delimited transfer events on stdout
  --files-from0   Copy only the top-level names listed on stdin, terminated by NUL
  --exclude NAME  Skip this exact name at any depth, repeatable
  -h, --help      Print help
  -V, --version   Print version";

fn print_help() -> io::Result<()> {
    match writeln!(io::stdout().lock(), "{HELP}") {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

fn emit(value: serde_json::Value) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

fn run(structured: &mut bool) -> io::Result<()> {
    let mut args = env::args_os().skip(1).peekable();
    match args.peek().and_then(|arg| arg.to_str()) {
        Some("compare" | "verify" | "sync" | "mirror") => {
            let verb = args.next().unwrap();
            return review::run(verb.to_str().unwrap(), args, structured);
        }
        Some("copy") => {
            args.next();
        }
        _ => {}
    }
    if let Some(mode) = env::args_os().nth(1) {
        if env::args_os().len() == 2 && mode.as_bytes().starts_with(b"--whisk-") {
            return whisk::helper(&mode);
        }
    }
    let mut filters = Filters::default();
    let mut control = None;
    let mut stage_receipt = false;
    let mut quiet = false;
    let mut verbose = false;
    let mut options = true;
    let mut operands = Vec::new();
    while let Some(arg) = args.next() {
        if options {
            match arg.to_str() {
                Some("--") => {
                    options = false;
                    continue;
                }
                Some("-h" | "--help") => return print_help(),
                Some("-V" | "--version") => {
                    println!("whisk {}", env!("CARGO_PKG_VERSION"));
                    return Ok(());
                }
                Some("--json") => {
                    *structured = true;
                    continue;
                }
                // PairSync can pin a reviewed file and an authenticated SSH master.
                Some("--stage-receipt") => {
                    stage_receipt = true;
                    continue;
                }
                Some("--ssh-control") => {
                    control = Some(std::path::PathBuf::from(
                        args.next()
                            .ok_or_else(|| io::Error::other("missing control socket"))?,
                    ));
                    continue;
                }
                Some("--expect-file") => {
                    let bad = || io::Error::other("expected device:inode:size");
                    let value = args.next().ok_or_else(bad)?;
                    let fields = value
                        .to_str()
                        .ok_or_else(bad)?
                        .split(':')
                        .map(|s| s.parse::<u64>().map_err(|_| bad()))
                        .collect::<io::Result<Vec<_>>>()?;
                    filters.expected_file = Some(fields.try_into().map_err(|_| bad())?);
                    continue;
                }
                Some("--files-from0") => {
                    let mut names = Vec::new();
                    io::stdin()
                        .take(16 * 1024 * 1024 + 1)
                        .read_to_end(&mut names)?;
                    filters.select(&names)?;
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
    if operands.len() < 2 {
        return Err(io::Error::other(HELP));
    }
    let dst = operands.pop().unwrap();
    let mut plan = Plan::from_sources(operands, dst, filters)?;
    plan.ssh_control = control;
    if stage_receipt {
        if !*structured {
            return Err(io::Error::other("stage receipt requires JSON output"));
        }
        plan.request_stage_receipt()?;
    }
    if verbose {
        eprintln!(
            "whisk: {:?}  {:?} -> {:?}",
            plan.placement(),
            plan.sources(),
            plan.destination.path
        );
    }
    let json = *structured;
    if json {
        whisk::enable_cancellation()?;
    }
    let start = Instant::now();
    let mut last = start;
    let interactive = !json && !quiet && io::stderr().is_terminal();
    if json || interactive {
        plan.track_files();
    }
    let unit = if plan.destination.host.is_some() {
        "archive"
    } else {
        "file"
    };
    let route = |transport| {
        if !json {
            return;
        }
        let mut event = match transport {
            Transport::Local => json!({"event":"route","transport":"local"}),
            Transport::Ssh(n) => json!({"event":"route","transport":"ssh","channels":n}),
            Transport::Direct => json!({"event":"route","transport":"direct"}),
            Transport::Thunderbolt(local, peer) => {
                json!({"event":"route","transport":"thunderbolt","local":local,"peer":peer})
            }
        };
        if let Some((blocks, size)) = transport
            .receive_queue()
            .filter(|_| plan.source.host.is_some())
        {
            event["receive_block_bytes"] = json!(size);
            event["receive_queue_bytes"] = json!(blocks * size);
        }
        emit(event);
    };
    let sample = |bytes: u64| {
        let mut event = json!({"event":"progress","bytes":bytes,"kind":unit,"elapsed_ms":start.elapsed().as_millis()});
        if let Some(current) = plan.file_progress() {
            event["files"] = json!(current.files);
            event["path"] = json!(current.path.to_string_lossy());
        }
        emit(event)
    };
    let result = whisk::copy_with_route(&plan, route, |bytes| {
        if json && last.elapsed() >= Duration::from_millis(100) {
            last = Instant::now();
            sample(bytes);
        } else if interactive && last.elapsed() >= Duration::from_secs(1) {
            last = Instant::now();
            let file = plan
                .file_progress()
                .map(|f| format!("  file {}  {:?}", f.files, f.path))
                .unwrap_or_default();
            eprint!(
                "\r\x1b[Kwhisk: {:.1} MB copied, {:.1} MB/s{file}",
                bytes as f64 / 1e6,
                bytes as f64 / 1e6 / start.elapsed().as_secs_f64()
            );
        }
    });
    if interactive && last != start {
        eprintln!();
    }
    let report = result?;
    if json {
        sample(if unit == "archive" {
            report.stream_bytes
        } else {
            report.bytes
        });
        for item in &report.skipped {
            emit(json!({"event":"skipped","path":item.path.to_string_lossy(),"kind":item.kind}));
        }
        let mut complete = json!({"event":"complete","entries":report.entries,"bytes":report.bytes,
            "archive_bytes":report.stream_bytes,"target":report.target.to_string_lossy(),
            "elapsed_ms":start.elapsed().as_millis()});
        if let Some(seal) = report.stage_seal {
            complete["stage_seal"] = json!(seal);
        }
        emit(complete);
        return Ok(());
    }
    for item in &report.skipped {
        eprintln!("whisk: skipped {} {:?}", item.kind, item.path);
    }
    if verbose {
        let bytes = report.stream_bytes;
        match report.transport {
            Transport::Thunderbolt(local,remote) => eprintln!("whisk: {bytes} archive bytes over direct TLS 1.3 (AES-128-GCM), Thunderbolt Bridge {local} ↔ {remote}, SSH control"),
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
    let mut structured = false;
    match run(&mut structured) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            if structured {
                emit(json!({"event":"error","message":err.to_string()}));
            }
            eprintln!("whisk: {err}");
            ExitCode::FAILURE
        }
    }
}
