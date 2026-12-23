//! The `whisk` command. It turns a command line into the same requests that
//! the Mac app makes, and shows the answers in a terminal.
mod args;
mod screen;

use args::{Command, Job, Options};
use screen::{items, shown, size, Screen, STOPPED};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;
use whisk::job::Cancellation;
use whisk::sync::remote::{Direction, Endpoint, Route};
use whisk::sync::{Action, Consent, Mode, Outcome, Purpose, Request, Scope};
use whisk::transfer::{Review, Session};
use whisk::{Skipped, Transport};

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [mode] = &args[..] {
        // SSH starts this same program on the other computer.
        if mode.as_bytes().starts_with(b"--whisk-engine") {
            return exit(whisk::helper(mode));
        }
    }
    match Command::parse(args) {
        Ok(Command::Help) => println!("{}", args::HELP),
        Ok(Command::Version) => println!("whisk {}", env!("CARGO_PKG_VERSION")),
        Ok(Command::Run(job)) => return start(&job),
        Err(e) => return exit(Err(e)),
    }
    ExitCode::SUCCESS
}

fn exit(result: io::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("whisk: {e}");
            ExitCode::FAILURE
        }
    }
}

fn start(job: &Job) -> ExitCode {
    let cancel = Cancellation::default();
    let screen = match Screen::new(&job.options, &cancel) {
        Ok(screen) => screen,
        Err(e) => return exit(Err(e)),
    };
    let result = session(job, &cancel).and_then(|session| {
        if job.options.sync {
            sync(job, session, &screen)
        } else {
            copy(job, session, &screen)
        }
    });
    match result {
        Ok(complete) if complete => ExitCode::SUCCESS,
        Ok(_) => ExitCode::from(2),
        Err(_) if screen.stopped() => {
            screen.error(&io::Error::other("stopped"));
            ExitCode::from(STOPPED)
        }
        Err(e) => {
            screen.error(&e);
            ExitCode::FAILURE
        }
    }
}

fn session(job: &Job, cancel: &Cancellation) -> io::Result<Session> {
    let (host, direction) = match (&job.sources[0].host, &job.destination.host) {
        (Some(host), _) => (host, Direction::Pull),
        (_, Some(host)) => (host, Direction::Push),
        _ => return Ok(Session::new(None, cancel)),
    };
    let endpoint = Endpoint {
        host: host.clone(),
        control: None,
        // Sent to the other computer if it has no matching Whisk.
        helper: std::env::current_exe()?.canonicalize()?,
        route: if job.options.ssh {
            Route::Ssh
        } else {
            Route::Auto
        },
        direction,
    };
    Ok(Session::new(Some(endpoint), cancel))
}

fn request(options: &Options, source: PathBuf, destination: PathBuf, scope: Scope) -> Request {
    let mut request = Request::new(source, destination, scope);
    request.verify_content = options.verify;
    request.excluded = options.exclude.clone();
    request
}

/// Say why extras are still there, if they were meant to go.
fn note_kept(screen: &Screen, count: usize) {
    if count > 0 {
        screen.note(&format!(
            "Kept {} that would be deleted, because something else could not be copied.",
            items(count)
        ));
    }
}

/// Whether nothing that a person would miss was left out.
fn complete(skipped: &[Skipped]) -> bool {
    !skipped.iter().any(Skipped::needs_attention)
}

fn copy(job: &Job, mut session: Session, screen: &Screen) -> io::Result<bool> {
    let typed = job.sources.iter().map(|s| s.path.clone()).collect();
    let found = screen.during(|| session.items(typed))?;
    // One pass copies everything that shares a folder.
    let mut folders = BTreeMap::<PathBuf, BTreeSet<OsString>>::new();
    for path in &found {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(io::Error::other(format!("cannot copy {}", shown(path))));
        };
        folders
            .entry(folder.into())
            .or_default()
            .insert(name.into());
    }
    let only = match &found[..] {
        [path] => path.file_name().map(OsString::from),
        _ => None,
    };
    let typed = job.destination.path.clone();
    let place = screen.during(|| session.destination(typed, Purpose::Copy(only)))?;
    let started = Instant::now();
    let mut total = Outcome::default();
    let mut route = Transport::Local;
    for (folder, names) in folders {
        let scope = Scope::Selected(names.into_iter().collect());
        let mut request = request(&job.options, folder, place.folder.clone(), scope);
        request.mode = Mode::Copy;
        request.rename = place.rename.clone();
        let (outcome, transport) = screen.during(|| session.copy(&request))?;
        total.items += outcome.items;
        total.bytes += outcome.bytes;
        total.skipped.extend(outcome.skipped);
        route = transport;
    }
    screen.skipped(&total.skipped);
    screen.done(total.items, total.bytes, started.elapsed(), route);
    Ok(complete(&total.skipped))
}

/// What a review would change.
#[derive(Default)]
struct Changes {
    add: usize,
    replace: usize,
    details: usize,
    /// The first few items to delete, and the first few conflicts.
    delete: Vec<PathBuf>,
    conflict: Vec<PathBuf>,
}

const LISTED: usize = 10;

impl Changes {
    fn of(review: &Review, screen: Option<&Screen>) -> io::Result<Self> {
        let mut all = Self::default();
        for row in review.rows() {
            let row = row?;
            if let Some(screen) = screen {
                screen.change(row.action, &row.path, row.bytes_to_copy);
            }
            let some = match row.action {
                Action::Add => {
                    all.add += 1;
                    continue;
                }
                Action::Replace => {
                    all.replace += 1;
                    continue;
                }
                Action::Metadata => {
                    all.details += 1;
                    continue;
                }
                Action::Delete => &mut all.delete,
                Action::Conflict => &mut all.conflict,
                Action::Skip | Action::Keep | Action::Protect => continue,
            };
            if some.len() < LISTED {
                some.push(row.path);
            }
        }
        Ok(all)
    }

    fn describe(&self, review: &Review) -> String {
        let s = review.summary();
        let parts = [
            (self.add, "to add"),
            (self.replace, "to replace"),
            (self.details, "with new details"),
            (s.deletions, "to delete"),
            (s.conflicts, "that cannot be replaced"),
        ];
        let parts: Vec<_> = parts
            .iter()
            .filter(|(count, _)| *count > 0)
            .map(|(count, what)| format!("{} {what}", items(*count)))
            .collect();
        if parts.is_empty() {
            let rest = if s.attention > 0 { " else" } else { "" };
            return format!("Everything{rest} is up to date.");
        }
        let size = match s.bytes_to_copy {
            0 => String::new(),
            bytes => format!(" ({} to copy)", size(bytes)),
        };
        format!("{}{size}", parts.join(", "))
    }
}

fn list(paths: &[PathBuf], all: usize) -> String {
    let mut text: String = paths
        .iter()
        .map(|path| format!("\n  {}", shown(path)))
        .collect();
    if all > paths.len() {
        text += &format!("\n  and {} more", screen::thousands(all - paths.len()));
    }
    text
}

fn sync(job: &Job, mut session: Session, screen: &Screen) -> io::Result<bool> {
    let o = &job.options;
    let source = job.sources[0].path.clone();
    let source = screen.during(|| session.folder(source))?;
    let purpose = if o.preview {
        Purpose::Preview
    } else {
        Purpose::Sync
    };
    let typed = job.destination.path.clone();
    let destination = screen.during(|| session.destination(typed, purpose))?;
    let scope = match &o.only[..] {
        [] => Scope::All,
        names => Scope::Selected(names.to_vec()),
    };
    let mut request = request(o, source, destination.folder, scope);
    request.quick_mode = !o.checksum;
    if o.delete {
        request.mode = Mode::Mirror;
    }
    let started = Instant::now();
    let mut review = screen.during(|| session.compare(&request))?;
    if o.skip_conflicts && review.summary().conflicts > 0 {
        let conflicts = review.summary().conflicts;
        review = review.skip_conflicts(&request, conflicts)?;
    }
    let changes = Changes::of(&review, o.preview.then_some(screen))?;
    let (deletions, conflicts) = (review.summary().deletions, review.summary().conflicts);
    let nothing = changes.add + changes.replace + changes.details + deletions + conflicts == 0;
    if o.preview || nothing {
        let skipped = review.skipped().collect::<io::Result<Vec<_>>>()?;
        screen.skipped(&skipped);
        screen.note(&changes.describe(&review));
        note_kept(screen, review.summary().kept);
        if o.json {
            screen.done(0, 0, started.elapsed(), review.transport());
        }
        return Ok(conflicts == 0 && complete(&skipped));
    }
    if conflicts > 0 {
        return Err(io::Error::other(format!(
            "{} cannot be replaced safely:{}\nNothing was changed. Use --skip-conflicts to sync the rest.",
            items(conflicts),
            list(&changes.conflict, conflicts)
        )));
    }
    let empty = review.summary().empty_source;
    if deletions > 0 && (empty || !o.yes) {
        // An empty source is more often a missing drive than a wish.
        if !screen.can_ask() {
            return Err(io::Error::other(if empty {
                "the source has nothing to copy, so this would only delete. Run it in a terminal to confirm."
            } else {
                "this would delete items. Add --yes to agree, or --preview to see them."
            }));
        }
        let warning = if empty {
            "The source has nothing to copy. "
        } else {
            ""
        };
        eprintln!(
            "{}{}",
            changes.describe(&review),
            list(&changes.delete, deletions)
        );
        let place = shown(&job.destination.path);
        let question = format!("{warning}Delete {} from {place}?", items(deletions));
        if !screen.confirm(&question)? {
            return Err(io::Error::other("nothing was changed"));
        }
    }
    let (route, kept) = (review.transport(), review.summary().kept);
    let consent = Consent {
        deletions,
        confirm_empty: empty,
    };
    let outcome = screen.during(|| review.apply(&request, consent))?;
    screen.skipped(&outcome.skipped);
    screen.done(outcome.items, outcome.bytes, started.elapsed(), route);
    let late = outcome.skipped.iter().filter(|s| s.kind == Skipped::KEPT);
    note_kept(screen, kept + late.count());
    Ok(complete(&outcome.skipped))
}
