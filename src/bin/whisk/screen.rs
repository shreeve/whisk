//! What a job shows: progress on a terminal, results, questions, and JSON.
use crate::args::Options;
use serde_json::{json, Value};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::flag;
use std::collections::VecDeque;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use whisk::job::{Cancellation, Phase, Progress};
use whisk::sync::Action;
use whisk::{Skipped, Transport};

/// The exit code after Ctrl-C.
pub const STOPPED: u8 = 130;

pub struct Screen {
    quiet: bool,
    verbose: bool,
    json: bool,
    /// Progress is redrawn in place.
    live: bool,
    line: Mutex<Line>,
    stop: Arc<AtomicBool>,
    asking: Arc<AtomicBool>,
}

/// The progress line.
#[derive(Default)]
struct Line {
    working: bool,
    drawn: bool,
    /// Recent totals, for a speed that follows the current files.
    recent: VecDeque<(Instant, u64)>,
}

impl Screen {
    /// Ctrl-C stops the job, which then removes its unfinished files. A second
    /// one, or one at a question, ends the program at once.
    pub fn new(options: &Options, cancel: &Cancellation) -> io::Result<Arc<Self>> {
        let (stop, asking) = <(Arc<AtomicBool>, Arc<AtomicBool>)>::default();
        for signal in [SIGINT, SIGTERM, SIGHUP] {
            flag::register_conditional_shutdown(signal, STOPPED.into(), stop.clone())?;
            flag::register_conditional_shutdown(signal, STOPPED.into(), asking.clone())?;
            flag::register(signal, stop.clone())?;
        }
        let screen = Arc::new(Self {
            quiet: options.quiet,
            verbose: options.verbose,
            json: options.json,
            live: !options.quiet && !options.json && io::stderr().is_terminal(),
            line: Mutex::default(),
            stop,
            asking,
        });
        let (this, cancel) = (screen.clone(), cancel.clone());
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(100));
            if this.stop.load(Relaxed) {
                cancel.cancel();
            }
            this.draw(&cancel);
        });
        Ok(screen)
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }

    /// Show progress until this work is done.
    pub fn during<T>(&self, work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        *self.line.lock().unwrap() = Line {
            working: true,
            ..Line::default()
        };
        let result = work();
        let mut line = self.line.lock().unwrap();
        line.working = false;
        if line.drawn {
            eprint!("\r\x1b[K");
        }
        result
    }

    fn draw(&self, cancel: &Cancellation) {
        let mut line = self.line.lock().unwrap();
        if !line.working || !(self.live || self.json) {
            return;
        }
        let p = cancel.progress();
        // Leave the terminal alone while ssh may be asking for a password.
        if p == Progress::default() {
            return;
        }
        let now = Instant::now();
        line.recent.push_back((now, p.bytes_done));
        while line.recent.len() > 30 {
            line.recent.pop_front();
        }
        if self.json {
            let phase = match p.phase {
                Phase::Preparing => "comparing",
                Phase::Syncing => "copying",
            };
            self.event(json!({
                "event": "progress", "phase": phase, "items": p.items, "bytes": p.bytes,
                "items_done": p.items_done, "bytes_done": p.bytes_done,
            }));
            return;
        }
        let (since, before) = line.recent[0];
        let speed = match (now - since).as_secs_f64() {
            t if t > 0.5 => p.bytes_done.saturating_sub(before) as f64 / t,
            _ => 0.0,
        };
        let mut text = progress(&p, speed);
        if let Some(folder) = cancel.waiting() {
            text += &format!(", waiting for {}", shown(&folder));
        }
        let width = terminal_width().saturating_sub(1);
        let text: String = text.chars().take(width).collect();
        eprint!("\r\x1b[K{text}");
        line.drawn = true;
    }

    fn event(&self, value: Value) {
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{value}").and_then(|()| out.flush());
    }

    /// Something a person should know, but a script can do without.
    pub fn note(&self, text: &str) {
        if !self.quiet && !self.json {
            eprintln!("{text}");
        }
    }

    pub fn error(&self, error: &io::Error) {
        if self.json {
            self.event(json!({"event": "error", "message": error.to_string()}));
        } else {
            eprintln!("whisk: {error}");
        }
    }

    /// One line of a preview.
    pub fn change(&self, action: Action, path: &Path, bytes: u64) {
        let word = match action {
            Action::Add => "add",
            Action::Replace => "replace",
            Action::Metadata => "details",
            Action::Delete => "delete",
            Action::Conflict => "conflict",
            Action::Skip | Action::Keep | Action::Protect => return,
        };
        if self.json {
            let path = path.to_string_lossy();
            self.event(json!({"event": "change", "action": word, "path": path, "bytes": bytes}));
        } else {
            let mut out = io::stdout().lock();
            let _ = writeln!(out, "{word:<9} {}", shown(path));
        }
    }

    /// List what was left out. Without --verbose, only what may be missed.
    pub fn skipped(&self, skipped: &[Skipped]) {
        const LISTED: usize = 20;
        if self.json {
            for s in skipped {
                let path = s.path.to_string_lossy();
                self.event(json!({"event": "skipped", "path": path, "reason": s.kind}));
            }
            return;
        }
        let mut listed = skipped
            .iter()
            .filter(|s| self.verbose || s.needs_attention());
        let limit = if self.verbose { usize::MAX } else { LISTED };
        for s in listed.by_ref().take(limit) {
            eprintln!("whisk: left out {}: {}", shown(&s.path), s.kind);
        }
        match listed.count() {
            0 => {}
            more => eprintln!("whisk: and {}. Use -v to list them all.", items(more)),
        }
    }

    pub fn done(&self, count: usize, bytes: u64, took: Duration, transport: Transport) {
        let seconds = took.as_secs_f64();
        if self.json {
            let transport = format!("{transport:?}").to_lowercase();
            let elapsed = took.as_millis() as u64;
            self.event(json!({
                "event": "done", "items": count, "bytes": bytes,
                "elapsed_ms": elapsed, "transport": transport,
            }));
            return;
        }
        let route = match transport {
            Transport::Local => "",
            Transport::Ssh => " over SSH",
            Transport::Thunderbolt => " over Thunderbolt",
        };
        let speed = match bytes {
            0..=999_999 => String::new(),
            _ => format!(" ({}/s)", size((bytes as f64 / seconds.max(0.001)) as u64)),
        };
        let moved = match bytes {
            0 => String::new(),
            _ => format!(", {}", size(bytes)),
        };
        self.note(&format!(
            "Done: {}{moved} in {seconds:.1} s{route}{speed}",
            items(count)
        ));
    }

    /// Whether someone is there to answer.
    pub fn can_ask(&self) -> bool {
        !self.json && io::stdin().is_terminal() && io::stderr().is_terminal()
    }

    pub fn confirm(&self, question: &str) -> io::Result<bool> {
        eprint!("{question} [y/N] ");
        self.asking.store(true, Relaxed);
        let mut answer = String::new();
        let read = io::stdin().lock().read_line(&mut answer);
        self.asking.store(false, Relaxed);
        read?;
        let answer = answer.trim().to_lowercase();
        Ok(matches!(answer.as_str(), "y" | "yes"))
    }
}

fn progress(p: &Progress, speed: f64) -> String {
    if p.phase == Phase::Preparing {
        return format!("Looking at {}", items(p.items));
    }
    if p.bytes == 0 {
        return format!("{} of {}", thousands(p.items_done), items(p.items));
    }
    let percent = p.bytes_done as f64 / p.bytes as f64 * 100.0;
    let mut text = format!(
        "{:>3.0}%  {} of {}",
        percent.floor(),
        size(p.bytes_done),
        size(p.bytes)
    );
    if speed >= 1.0 {
        let left = p.bytes.saturating_sub(p.bytes_done) as f64 / speed;
        text += &format!("  {}/s  {} left", size(speed as u64), time(left));
    }
    text
}

fn time(seconds: f64) -> String {
    match seconds.ceil() as u64 {
        s @ 0..=59 => format!("{s} s"),
        s @ 60..=3599 => format!("{}:{:02}", s / 60, s % 60),
        s => format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60),
    }
}

pub fn size(bytes: u64) -> String {
    match bytes as f64 / 1e6 {
        mb if mb >= 999.95 => format!("{:.2} GB", mb / 1e3),
        mb if mb >= 0.05 || bytes == 0 => format!("{mb:.1} MB"),
        _ => "under 0.1 MB".into(),
    }
}

pub fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

pub fn items(n: usize) -> String {
    format!("{} {}", thousands(n), if n == 1 { "item" } else { "items" })
}

/// A name cannot move the cursor or fake another line.
pub fn shown(path: &Path) -> String {
    let mut text = String::new();
    for c in path.to_string_lossy().chars() {
        if c.is_control() {
            text.extend(c.escape_default());
        } else {
            text.push(c);
        }
    }
    text
}

fn terminal_width() -> usize {
    // SAFETY: the call fills this zeroed structure, or fails.
    let mut window: libc::winsize = unsafe { std::mem::zeroed() };
    match unsafe { libc::ioctl(libc::STDERR_FILENO, libc::TIOCGWINSZ, &mut window) } {
        0 if window.ws_col > 0 => window.ws_col.into(),
        _ => 80,
    }
}

#[test]
fn numbers_read_well() {
    for (bytes, text) in [
        (0, "0.0 MB"),
        (3, "under 0.1 MB"),
        (5_340_000, "5.3 MB"),
        (999_990_000, "1.00 GB"),
        (4_000_000_000, "4.00 GB"),
    ] {
        assert_eq!(size(bytes), text);
    }
    assert_eq!(items(1), "1 item");
    assert_eq!(items(1_234_567), "1,234,567 items");
    assert_eq!([5.2, 61.0, 3725.0].map(time), ["6 s", "1:01", "1:02:05"]);
    assert_eq!(shown(Path::new("a\nb\x1b[2J")), "a\\nb\\u{1b}[2J");
    let mut p = Progress {
        phase: Phase::Syncing,
        items: 4,
        bytes: 2_000_000_000,
        items_done: 1,
        bytes_done: 500_000_000,
    };
    assert_eq!(
        progress(&p, 1e8),
        " 25%  500.0 MB of 2.00 GB  100.0 MB/s  15 s left"
    );
    p.bytes = 0;
    assert_eq!(progress(&p, 0.0), "1 of 4 items");
}
