//! Standalone tar encoder and benchmark driver.
use std::env;
use std::fs::{self, File};
use std::io::{self, IsTerminal};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, PathBuf};
use std::process::ExitCode;
use std::time::Instant;
use whisk::sender::{Encoder, Sent, Source};
const HELP: &str =
    "Usage: ptar [-j 1..32] [--batch 1..4096] [--nanos] [-C DIR] RELATIVE_PATH > new.tar
Defaults: 4 workers, 32 entries per batch, whole-second mtimes. Use . for contents.
Writes a single tar to stdout. No macOS xattrs, resource forks, ACLs or sparse encoding.";

fn error(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}
fn parse_number(v: Option<std::ffi::OsString>, max: usize) -> io::Result<usize> {
    v.and_then(|s| s.to_str()?.parse().ok())
        .filter(|&n| n > 0 && n <= max)
        .ok_or_else(|| error(HELP))
}
fn run() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let (mut jobs, mut batch, mut nanos, mut base) = (4, 32, false, PathBuf::from("."));
    let mut root = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                eprintln!("{HELP}");
                return Ok(());
            }
            Some("-j") => jobs = parse_number(args.next(), 32)?,
            Some("--batch") => batch = parse_number(args.next(), 4096)?,
            Some("--nanos") => nanos = true,
            Some("-C") => base = PathBuf::from(args.next().ok_or_else(|| error(HELP))?),
            _ if root.is_none() && !arg.as_bytes().starts_with(b"-") => {
                root = Some(PathBuf::from(arg))
            }
            _ => return Err(error(HELP)),
        }
    }
    let raw = root.ok_or_else(|| error(HELP))?;
    if raw.as_os_str().is_empty() || io::stdout().is_terminal() {
        return Err(error(HELP));
    }
    let mut root = PathBuf::new();
    for c in raw.components() {
        match c {
            Component::CurDir => {}
            Component::Normal(s) => {
                if !root.as_os_str().is_empty() && !fs::symlink_metadata(base.join(&root))?.is_dir()
                {
                    return Err(error("intermediate path must be a real directory"));
                }
                root.push(s);
            }
            _ => return Err(error("use a relative path without .. after -C")),
        }
    }
    if root.as_os_str().is_empty() {
        root = PathBuf::from(".");
    }

    let out = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let source = Source {
        disk: &base.join(&root),
        member: &root,
        staging_name: None,
        filters: None,
    };
    let start = Instant::now();
    let Sent { bytes, entries, .. } = Encoder { jobs, batch, nanos }.send(&source, out)?;
    let elapsed = start.elapsed().as_secs_f64();
    eprintln!("ptar: {jobs} workers, {entries} entries, {} bytes, {elapsed:.3} s, {:.1} MB/s, {:.0} entries/s",
              bytes,(bytes) as f64/1e6/elapsed,entries as f64/elapsed);
    Ok(())
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ptar: {e}");
            ExitCode::FAILURE
        }
    }
}
