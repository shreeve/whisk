//! Terminal and newline-delimited JSON presentation for a single engine job.
use super::{emit, HELP};
use serde_json::json;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant};
use whisk::sync::{compare_excluding, Action, Mode, CHECKSUM};

pub(super) fn run(
    verb: &str,
    mut args: impl Iterator<Item = OsString>,
    json: &mut bool,
) -> io::Result<()> {
    let started = Instant::now();
    let mut paths = Vec::new();
    let mut checksum = verb == "verify";
    let mut dry = false;
    let mut approval = None;
    let mut exclusions = Vec::new();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--") => {
                paths.extend(args);
                break;
            }
            Some("--json") => *json = true,
            Some("--checksum") => checksum = true,
            Some("--exclude") => exclusions.push(
                args.next()
                    .ok_or_else(|| io::Error::other("--exclude requires a name"))?,
            ),
            Some("--dry-run") => dry = true,
            Some("--apply") if approval.is_none() => {
                approval = Some(args.next().unwrap_or_default());
            }
            Some("-h" | "--help") => return super::print_help(),
            Some(s) if s.starts_with('-') => {
                return Err(io::Error::other(format!("unknown option {s:?}")))
            }
            _ => paths.push(arg),
        }
    }
    let writable = matches!(verb, "sync" | "mirror");
    let approval = approval
        .map(|arg| {
            arg.into_string()
                .ok()
                .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(|| io::Error::other("--apply requires the full plan ID"))
        })
        .transpose()?;
    if paths.len() != 2 || (approval.is_some() && (!writable || dry)) {
        return Err(io::Error::other(HELP));
    }
    let dst = paths.pop().unwrap();
    let pair = whisk::plan::Plan::new(paths.pop().unwrap(), dst)?;
    if pair.source.host.is_some() || pair.destination.host.is_some() {
        return Err(io::Error::other(
            "folder commands require local directories; use copy for SSH",
        ));
    }
    whisk::enable_cancellation()?;
    let mode = if verb == "mirror" {
        Mode::Mirror
    } else {
        Mode::Update
    };
    let review = compare_excluding(
        &pair.source.path,
        &pair.destination.path,
        mode,
        checksum,
        &exclusions,
    )?;
    let mut changes = 0u64;
    let mut skipped = 0u64;
    let mut bytes = 0u64;
    for row in review.rows() {
        whisk::check_cancelled()?;
        if row.action.writes() {
            changes += 1;
            bytes = bytes
                .checked_add(row.bytes)
                .ok_or_else(|| io::Error::other("size overflow"))?;
        }
        if row.action == Action::Skip {
            skipped += 1;
        }
        if *json && row.path.to_str().is_none() {
            return Err(io::Error::other(
                "JSON review requires UTF-8 names; use the terminal",
            ));
        }
        if approval.is_none() {
            if *json {
                emit(
                    json!({"event":"change","path":row.path,"action":row.action.name(),"bytes":row.bytes}),
                );
            } else {
                writeln!(io::stdout(), "{:9} {:?}", row.action.name(), row.path)?;
            }
        }
    }
    let elapsed = || started.elapsed().as_millis();
    let noun = if changes == 1 { "change" } else { "changes" };
    if let Some(id) = approval {
        let mut last = Instant::now();
        review.apply(&id, |path: &Path, files, bytes| {
            if *json && (files == 1 || files == changes || last.elapsed() >= Duration::from_millis(100)) {
                emit(json!({"event":"progress","phase":"staging","files":files,"bytes":bytes,"path":path,"elapsed_ms":elapsed()}));
                last = Instant::now();
            }
        })?;
        if *json {
            emit(
                json!({"event":"complete","entries":changes,"bytes":bytes,"skipped":skipped,"elapsed_ms":elapsed()}),
            );
        } else {
            writeln!(
                io::stdout(),
                "Applied {changes} {noun}, {bytes} bytes, {skipped} skipped ({} ms).",
                elapsed()
            )?;
        }
    } else {
        whisk::check_cancelled()?;
        if *json {
            emit(
                json!({"event":"plan","id":review.id(),"blocked":review.blocked(),"changes":changes,
                "skipped":skipped,"bytes":bytes,"checksum":checksum,"algorithm":checksum.then_some(CHECKSUM),"elapsed_ms":elapsed()}),
            );
        } else {
            let check = if checksum {
                CHECKSUM
            } else {
                "size and modification time"
            };
            let mut out = io::stdout().lock();
            writeln!(out, "{} differences or skips; {changes} {noun}, {bytes} bytes, {skipped} skipped ({check}, {} ms).",review.rows().len(), elapsed())?;
            if review.blocked() {
                writeln!(out, "Blocked: resolve type, permission, or hard-link conflicts. Mirror cannot delete while special files are skipped.")?;
            } else if writable && changes > 0 {
                writeln!(out, "Preview only. Stop other writers. No Undo. Repeat with --apply {} before the paths and omit --dry-run.",review.id())?;
            }
        }
        if verb == "verify" && !review.rows().is_empty() {
            return Err(io::Error::other(
                "directories differ or include unchecked entries",
            ));
        }
    }
    Ok(())
}
