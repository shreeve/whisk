//! The Mac app's way into the engine, declared in `include/whisk.h`. The app
//! gets rows to show, never a plan that it could change and hand back.
mod browse;

use crate::job::Cancellation;
use crate::sync::remote::{Direction, Endpoint, Route};
use crate::sync::{Action, Consent, Mode, Outcome, Reason, Request, Row, Scope};
use crate::transfer::{self, Review};
use crate::Transport;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::ffi::{c_char, CStr, CString, OsString};
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::ptr;
use std::sync::Mutex;

enum State {
    New,
    Reviewed(Option<Endpoint>, Review, ActionIndex),
    /// Finished. Everything left out can still be listed.
    Reported(Vec<crate::Skipped>),
    /// Used up, failed, or in the middle of a call.
    Spent,
}

const PAGE: usize = 256;
const ACTIONS: [Action; 8] = [
    Action::Add,
    Action::Replace,
    Action::Metadata,
    Action::Skip,
    Action::Keep,
    Action::Delete,
    Action::Protect,
    Action::Conflict,
];

// One more count covers every row that is not already the same on both sides.
const DIFFERENT: usize = ACTIONS.len();

fn is_listed(action: Action, key: usize) -> bool {
    if key == DIFFERENT {
        action != Action::Skip
    } else {
        action as usize == key
    }
}

fn list_key(label: &str) -> io::Result<usize> {
    if label == "Different" {
        return Ok(DIFFERENT);
    }
    ACTIONS
        .into_iter()
        .find(|a| format!("{a:?}") == label)
        .map(|a| a as usize)
        .ok_or_else(invalid)
}

// Prefix counts over the final, immutable decisions. Only the display uses
// this index; approval consumes the original plan, including hidden rows.
struct ActionIndex {
    counts: Vec<[usize; ACTIONS.len() + 1]>,
    paths: Vec<PathHints>,
}

// Two bytes per row at full pages. Hash collisions only cause extra reads.
// Never prune a block containing escaped or non-ASCII display text.
struct PathHints([u64; 64]);

impl PathHints {
    fn bit(triple: &[u8]) -> (usize, u64) {
        let key = u32::from_le_bytes([
            triple[0].to_ascii_lowercase(),
            triple[1].to_ascii_lowercase(),
            triple[2].to_ascii_lowercase(),
            0,
        ]);
        let h = key.wrapping_mul(0x9e37_79b1) >> 20;
        ((h / 64) as usize, 1 << (h % 64))
    }

    fn add(&mut self, path: &str) {
        if !path.bytes().all(|b| (32..=126).contains(&b) && b != b'\\') {
            self.0.fill(u64::MAX);
            return;
        }
        for triple in path.as_bytes().windows(3) {
            let (slot, mask) = Self::bit(triple);
            self.0[slot] |= mask;
        }
    }

    fn possible(&self, query: &[u8]) -> bool {
        query.windows(3).all(|triple| {
            let (slot, mask) = Self::bit(triple);
            self.0[slot] & mask != 0
        })
    }
}

impl ActionIndex {
    fn page(
        &self,
        review: &Review,
        key: usize,
        mut offset: usize,
        limit: usize,
        cancel: &Cancellation,
    ) -> io::Result<Vec<Row>> {
        let total = self.counts.last().map_or(0, |counts| counts[key]);
        if offset > total || !(1..=1024).contains(&limit) {
            return Err(invalid());
        }
        let end = offset + limit.min(total - offset);
        let mut rows = Vec::with_capacity(end - offset);
        while offset < end {
            cancel.check()?;
            let block = self.counts.partition_point(|counts| counts[key] <= offset);
            let before = self.counts[..block].last().map_or(0, |counts| counts[key]);
            let count = end.min(self.counts[block][key]) - offset;
            let page = page(review, block * PAGE, PAGE)?;
            let matches = page.into_iter().filter(|r| is_listed(r.action, key));
            let start = rows.len();
            rows.extend(matches.skip(offset - before).take(count));
            if rows.len() - start != count {
                return Err(invalid());
            }
            offset += count;
        }
        Ok(rows)
    }
}

/// Exactly the rows that must exist, or an error.
fn page(review: &Review, offset: usize, limit: usize) -> io::Result<Vec<Row>> {
    let len = review.len();
    if !(1..=1024).contains(&limit) || offset > len {
        return Err(invalid());
    }
    let rows = review.page(offset, limit)?;
    if rows.len() != limit.min(len - offset) {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(rows)
}

struct WhiskJob {
    cancel: Cancellation,
    state: Mutex<State>,
}

#[no_mangle]
extern "C" fn whisk_job_new() -> *mut WhiskJob {
    catch_unwind(|| {
        Box::into_raw(Box::new(WhiskJob {
            cancel: Cancellation::default(),
            state: Mutex::new(State::New),
        }))
    })
    .unwrap_or(ptr::null_mut())
}

#[no_mangle]
unsafe extern "C" fn whisk_job_progress(job: *const WhiskJob) -> *mut c_char {
    reply(|| {
        // SAFETY: as with cancellation, the caller retains the job until return.
        let job = unsafe { job.as_ref() }.ok_or_else(invalid)?;
        let p = job.cancel.progress();
        Ok(json!({
            "phase": format!("{:?}", p.phase), "items": p.items, "bytes": p.bytes,
            "itemsDone": p.items_done, "bytesDone": p.bytes_done,
            "waiting": job.cancel.waiting().map(|p| p.to_string_lossy().into_owned()),
        }))
    })
}

#[no_mangle]
unsafe extern "C" fn whisk_job_cancel(job: *const WhiskJob) {
    // SAFETY: the caller retains the job throughout this call.
    if let Some(job) = unsafe { job.as_ref() } {
        job.cancel.cancel();
    }
}

#[no_mangle]
unsafe extern "C" fn whisk_job_free(job: *mut WhiskJob) {
    if !job.is_null() {
        // SAFETY: sole ownership is returned after the last call.
        let _ = catch_unwind(|| drop(unsafe { Box::from_raw(job) }));
    }
}

#[no_mangle]
unsafe extern "C" fn whisk_free(json: *mut c_char) {
    if !json.is_null() {
        // SAFETY: result from reply, returned exactly once, unmodified.
        drop(unsafe { CString::from_raw(json) });
    }
}

fn reply(run: impl FnOnce() -> io::Result<Value>) -> *mut c_char {
    catch_unwind(AssertUnwindSafe(|| {
        let value = run().unwrap_or_else(|e| {
            json!({"error": e.to_string(), "cancelled": e.kind() == io::ErrorKind::Interrupted})
        });
        CString::new(value.to_string()).map_or(ptr::null_mut(), CString::into_raw)
    }))
    .unwrap_or(ptr::null_mut())
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid Whisk request")
}

unsafe fn text<'a>(s: *const c_char) -> io::Result<&'a str> {
    if s.is_null() {
        return Err(invalid());
    }
    // SAFETY: all inputs are NUL-terminated and borrowed only during the call.
    unsafe { CStr::from_ptr(s) }.to_str().map_err(|_| invalid())
}

fn endpoint(remote: &Value) -> io::Result<Endpoint> {
    let field = |key: &str| remote[key].as_str().ok_or_else(invalid);
    let host = field("host")?;
    // Preserve the scope on link-local IPv6 addresses. Connection::open
    // validates the zone and verifies it against the pinned sshd.
    host.split('%')
        .next()
        .ok_or_else(invalid)?
        .parse::<std::net::IpAddr>()
        .map_err(|_| invalid())?;
    let direction = match field("direction")? {
        "push" => Direction::Push,
        "pull" => Direction::Pull,
        _ => return Err(invalid()),
    };
    let route = match field("route")? {
        "ssh" => Route::Ssh,
        "thunderbolt" => Route::Thunderbolt(field("host")?.parse().map_err(|_| invalid())?),
        _ => return Err(invalid()),
    };
    let control = Path::new(field("control")?);
    let helper = Path::new(field("helper")?);
    if !control.is_absolute()
        || !helper.is_absolute()
        || remote.as_object().map(|m| m.len()) != Some(5)
    {
        return Err(invalid());
    }
    Ok(Endpoint {
        host: host.to_owned(),
        control: Some(control.to_owned()),
        helper: helper.to_owned(),
        route,
        direction,
    })
}

fn request(input: &str) -> io::Result<(Request, Option<Endpoint>)> {
    let value: Value = serde_json::from_str(input)?;
    let endpoint = value.get("remote").map(endpoint).transpose()?;
    if value.as_object().map(|m| m.len()) != Some(7 + usize::from(endpoint.is_some())) {
        return Err(invalid());
    }
    let string = |k: &str| value[k].as_str().ok_or_else(invalid);
    let names = |v: &Value| {
        v.as_array()
            .ok_or_else(invalid)?
            .iter()
            .map(|s| s.as_str().map(OsString::from).ok_or_else(invalid))
            .collect::<io::Result<Vec<_>>>()
    };
    let scope = if value["scope"] == "all" {
        Scope::All
    } else {
        Scope::Selected(names(&value["scope"])?)
    };
    let mut r = Request::new(string("source")?, string("destination")?, scope);
    if !r.source.is_absolute() || !r.destination.is_absolute() {
        return Err(invalid());
    }
    r.mode = match string("mode")? {
        "copy" => Mode::Copy,
        "update" => Mode::Update,
        "mirror" => Mode::Mirror,
        _ => return Err(invalid()),
    };
    r.quick_mode = value["quick"].as_bool().ok_or_else(invalid)?;
    r.verify_content = value["verify"].as_bool().ok_or_else(invalid)?;
    r.excluded = names(&value["excluded"])?;
    Ok((r, endpoint))
}

unsafe fn with_job(
    job: *const WhiskJob,
    run: impl FnOnce(&mut State, &Cancellation) -> io::Result<Value>,
) -> *mut c_char {
    reply(|| {
        // SAFETY: caller retains the opaque handle throughout this call.
        let job = unsafe { job.as_ref() }.ok_or_else(invalid)?;
        let mut state = job.state.lock().map_err(|_| invalid())?;
        job.cancel.check()?;
        let result = run(&mut state, &job.cancel);
        if result.is_err() {
            *state = State::Spent;
        }
        result.map_err(|e| match job.cancel.check() {
            // A connection reports a cancelled read in its own words.
            Err(_) if e.kind() != io::ErrorKind::Interrupted => {
                io::Error::new(io::ErrorKind::Interrupted, e)
            }
            _ => e,
        })
    })
}

#[no_mangle]
unsafe extern "C" fn whisk_compare(job: *const WhiskJob, input: *const c_char) -> *mut c_char {
    unsafe {
        with_job(job, |state, cancel| {
            let (request, peer) = request(text(input)?)?;
            if !matches!(std::mem::replace(state, State::Spent), State::New) {
                return Err(invalid());
            }
            let review = transfer::compare(&request, peer.as_ref(), cancel)?;
            present(state, peer, review, cancel)
        })
    }
}

#[no_mangle]
unsafe extern "C" fn whisk_skip_conflicts(
    job: *const WhiskJob,
    input: *const c_char,
    conflicts: usize,
) -> *mut c_char {
    unsafe {
        with_job(job, |state, cancel| {
            let (request, peer, review) = reviewed(state, text(input)?)?;
            let review = review.skip_conflicts(&request, conflicts)?;
            present(state, peer, review, cancel)
        })
    }
}

/// Take the review, if the request names the same remote as its comparison.
fn reviewed(state: &mut State, input: &str) -> io::Result<(Request, Option<Endpoint>, Review)> {
    let State::Reviewed(expected, review, _) = std::mem::replace(state, State::Spent) else {
        return Err(invalid());
    };
    let (request, peer) = request(input)?;
    if peer != expected {
        return Err(invalid());
    }
    Ok((request, peer, review))
}

fn present(
    state: &mut State,
    peer: Option<Endpoint>,
    review: Review,
    cancel: &Cancellation,
) -> io::Result<Value> {
    let len = review.len();
    let mut index = ActionIndex {
        counts: Vec::with_capacity(len.div_ceil(PAGE)),
        paths: Vec::new(),
    };
    let mut totals = [0usize; ACTIONS.len() + 1];
    let mut skipped_conflicts = 0;
    for offset in (0..len).step_by(PAGE) {
        cancel.check()?;
        let mut hints = PathHints([0; 64]);
        for row in page(&review, offset, PAGE)? {
            if len > PAGE {
                hints.add(&display_path(&row.path));
            }
            totals[row.action as usize] += 1;
            totals[DIFFERENT] += usize::from(is_listed(row.action, DIFFERENT));
            skipped_conflicts += usize::from(row.reason == Reason::SkippedConflict);
        }
        index.counts.push(totals);
        if len > PAGE {
            index.paths.push(hints);
        }
    }
    // What is shown, and later agreed to, must be what the engine counted.
    let s = review.summary();
    if totals[Action::Delete as usize] != s.deletions
        || totals[Action::Conflict as usize] != s.conflicts
        || skipped_conflicts != s.skipped_conflicts
    {
        return Err(invalid());
    }
    let counts: BTreeMap<_, _> = ACTIONS
        .iter()
        .map(|&a| (format!("{a:?}"), totals[a as usize]))
        .filter(|(_, count)| *count != 0)
        .collect();
    let result = json!({
        "rows": len, "counts": counts, "bytes": s.bytes_to_copy,
        "deletions": s.deletions, "conflicts": s.conflicts, "skipped": s.skipped,
        "skippedConflicts": skipped_conflicts, "quickMatches": s.quick_matches,
        "emptySource": s.empty_source, "needsAttention": s.attention > 0, "kept": s.kept,
        "ssh": review.transport() == Transport::Ssh,
    });
    *state = State::Reviewed(peer, review, index);
    Ok(result)
}

/// Any name can be shown. A name that is not text cannot pass for one that is.
fn display_path(path: &Path) -> String {
    match path.to_str() {
        Some(name) if !name.starts_with("bytes: [") => name.to_owned(),
        _ => format!("bytes: {:02x?}", path.as_os_str().as_encoded_bytes()),
    }
}

fn display_rows(rows: Vec<Row>) -> Value {
    let row = |r: Row| {
        json!({
            "path": display_path(&r.path), "action": format!("{:?}", r.action),
            "reason": format!("{:?}", r.reason), "bytes": r.bytes_to_copy,
        })
    };
    rows.into_iter().map(row).collect()
}

fn display_skipped(rows: &[crate::Skipped]) -> Value {
    rows.iter()
        .map(|s| json!({"path": display_path(&s.path), "kind": s.kind}))
        .collect()
}

#[no_mangle]
unsafe extern "C" fn whisk_page(job: *const WhiskJob, offset: usize, limit: usize) -> *mut c_char {
    unsafe {
        with_job(job, |state, _| {
            let State::Reviewed(_, review, _) = state else {
                return Err(invalid());
            };
            Ok(display_rows(page(review, offset, limit)?))
        })
    }
}

#[no_mangle]
unsafe extern "C" fn whisk_action_page(
    job: *const WhiskJob,
    action: *const c_char,
    offset: usize,
    limit: usize,
) -> *mut c_char {
    unsafe {
        with_job(job, |state, cancel| {
            let State::Reviewed(_, review, index) = state else {
                return Err(invalid());
            };
            let key = list_key(text(action)?)?;
            let rows = index.page(review, key, offset, limit, cancel)?;
            Ok(display_rows(rows))
        })
    }
}

#[no_mangle]
unsafe extern "C" fn whisk_search_page(
    job: *const WhiskJob,
    action: *const c_char,
    term: *const c_char,
    offset: usize,
) -> *mut c_char {
    unsafe {
        with_job(job, |state, cancel| {
            let State::Reviewed(_, review, index) = state else {
                return Err(invalid());
            };
            let label = text(action)?;
            let query = text(term)?.as_bytes();
            if query.len() < 3 || !query.iter().all(|b| (32..=126).contains(b)) {
                return Err(invalid());
            }
            let action = if label.is_empty() {
                None
            } else {
                Some(list_key(label)?)
            };
            let len = review.len();
            let end = |block: usize| {
                action.map_or_else(|| ((block + 1) * PAGE).min(len), |a| index.counts[block][a])
            };
            let mut start = offset;
            if !index.paths.is_empty() {
                let first = action.map_or_else(
                    || offset / PAGE,
                    |a| index.counts.partition_point(|c| c[a] <= offset),
                );
                for (block, hints) in index.paths.iter().enumerate().skip(first) {
                    cancel.check()?;
                    if end(block) > start && hints.possible(&query[..query.len().min(64)]) {
                        break;
                    }
                    start = end(block);
                }
            }
            let rows = match action {
                Some(a) => index.page(review, a, start, PAGE, cancel)?,
                None => page(review, start, PAGE)?,
            };
            Ok(json!({"offset":start, "rows":display_rows(rows)}))
        })
    }
}

/// Finish with the outcome. It lists only the end of a long list of omissions,
/// and `whisk_skipped_page` has the rest.
fn report(state: &mut State, outcome: Outcome, transport: Transport) -> Value {
    let skipped = &outcome.skipped;
    let result = json!({
        "items": outcome.items, "bytes": outcome.bytes,
        "skippedCount": skipped.len(),
        "skippedConflicts": skipped.iter().filter(|s| s.kind == crate::Skipped::CONFLICT).count(),
        "needsAttention": skipped.iter().any(crate::Skipped::needs_attention),
        "skipped": display_skipped(&skipped[skipped.len().saturating_sub(PAGE)..]),
        "ssh": transport == Transport::Ssh,
    });
    *state = State::Reported(outcome.skipped);
    result
}

#[no_mangle]
unsafe extern "C" fn whisk_apply(
    job: *const WhiskJob,
    input: *const c_char,
    deletions: usize,
    confirm_empty: u8,
    skipped_conflicts: usize,
) -> *mut c_char {
    unsafe {
        with_job(job, |state, _| {
            let (request, _, review) = reviewed(state, text(input)?)?;
            if confirm_empty > 1 || review.summary().skipped_conflicts != skipped_conflicts {
                return Err(invalid());
            }
            let consent = Consent {
                deletions,
                confirm_empty: confirm_empty == 1,
            };
            let transport = review.transport();
            let outcome = review.apply(&request, consent)?;
            Ok(report(state, outcome, transport))
        })
    }
}

#[no_mangle]
unsafe extern "C" fn whisk_copy(job: *const WhiskJob, input: *const c_char) -> *mut c_char {
    unsafe {
        with_job(job, |state, cancel| {
            let (request, peer) = request(text(input)?)?;
            if !matches!(std::mem::replace(state, State::Spent), State::New)
                || request.mode != Mode::Copy
            {
                return Err(invalid());
            }
            let (outcome, transport) = transfer::copy(&request, peer.as_ref(), cancel)?;
            Ok(report(state, outcome, transport))
        })
    }
}

#[no_mangle]
unsafe extern "C" fn whisk_skipped_page(
    job: *const WhiskJob,
    offset: usize,
    limit: usize,
) -> *mut c_char {
    // Only reads what is already known, so it also works after a cancellation.
    reply(|| {
        // SAFETY: the caller retains this handle until the page is returned.
        let job = unsafe { job.as_ref() }.ok_or_else(invalid)?;
        let state = job.state.lock().map_err(|_| invalid())?;
        if !(1..=PAGE).contains(&limit) {
            return Err(invalid());
        }
        match &*state {
            State::Reviewed(_, review, _) if offset <= review.summary().skipped => {
                let rows = review.skipped().skip(offset).take(limit);
                Ok(display_skipped(&rows.collect::<io::Result<Vec<_>>>()?))
            }
            State::Reported(rows) if offset <= rows.len() => {
                let end = rows.len().min(offset + limit);
                Ok(display_skipped(&rows[offset..end]))
            }
            _ => Err(invalid()),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Job(*mut WhiskJob);
    impl Drop for Job {
        fn drop(&mut self) {
            unsafe { whisk_job_free(self.0) }
        }
    }

    impl Job {
        fn new() -> Self {
            Self(whisk_job_new())
        }
    }

    fn read(p: *mut c_char) -> Value {
        assert!(!p.is_null());
        unsafe {
            let result = serde_json::from_slice(CStr::from_ptr(p).to_bytes()).unwrap();
            whisk_free(p);
            result
        }
    }

    fn c(value: impl ToString) -> CString {
        CString::new(value.to_string()).unwrap()
    }

    fn fixture(mode: &str) -> (tempfile::TempDir, Value) {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        for name in ["in", "out"] {
            fs::create_dir(base.join(name)).unwrap();
        }
        fs::write(base.join("in/one\n☂"), b"test").unwrap();
        let request = json!({
            "source": base.join("in"), "destination": base.join("out"),
            "mode": mode, "quick": true, "verify": true, "scope": "all", "excluded": []
        });
        (temp, request)
    }

    #[test]
    fn a_copy_reports_what_it_did_and_what_it_left() {
        let (temp, mut value) = fixture("copy");
        value["scope"] = json!(["one\n☂", "taken"]);
        let root = temp.path();
        fs::write(root.join("in/taken"), b"new").unwrap();
        fs::write(root.join("out/taken"), b"old").unwrap();
        let (input, job) = (c(&value), Job::new());
        unsafe {
            let outcome = read(whisk_copy(job.0, input.as_ptr()));
            assert_eq!(outcome["items"], 1);
            assert_eq!(outcome["bytes"], 4);
            assert_eq!(outcome["needsAttention"], true);
            let left = json!([{"path": "taken", "kind": "already at the destination"}]);
            assert_eq!(outcome["skipped"], left);
            whisk_job_cancel(job.0);
            assert_eq!(read(whisk_skipped_page(job.0, 0, 256)), left);
            // A job runs once.
            assert!(read(whisk_copy(job.0, input.as_ptr()))["error"].is_string());
        }
        assert_eq!(fs::read(root.join("out/one\n☂")).unwrap(), b"test");
        assert_eq!(fs::read(root.join("out/taken")).unwrap(), b"old");
    }

    #[test]
    fn skipping_conflicts_needs_consent_for_every_omission() {
        let (temp, value) = fixture("update");
        let (input, root) = (c(&value), temp.path());
        fs::create_dir(root.join("in/occupied")).unwrap();
        fs::write(root.join("out/occupied"), b"keep").unwrap();
        for confirmed in [0, 2, 1] {
            let job = Job::new();
            unsafe {
                let original = read(whisk_compare(job.0, input.as_ptr()));
                assert_eq!(original["conflicts"], 1);
                let reduced = read(whisk_skip_conflicts(job.0, input.as_ptr(), 1));
                assert_eq!(reduced["counts"], json!({"Add": 1, "Protect": 1}));
                assert_eq!(reduced["skippedConflicts"], 1);
                let page = read(whisk_action_page(job.0, c("Protect").as_ptr(), 0, 2));
                assert_eq!(page[0]["reason"], "SkippedConflict");
                let left = json!([{"path": "occupied", "kind": "conflict"}]);
                assert_eq!(read(whisk_skipped_page(job.0, 0, 256)), left);
                assert_eq!(
                    (&reduced["skipped"], &reduced["needsAttention"]),
                    (&json!(1), &json!(true))
                );
                let outcome = read(whisk_apply(job.0, input.as_ptr(), 0, 0, confirmed));
                let agreed = confirmed == 1;
                assert_eq!(outcome["error"].is_string(), !agreed);
                assert_eq!(root.join("out/one\n☂").exists(), agreed);
                if agreed {
                    assert_eq!(
                        (&outcome["items"], &outcome["skippedConflicts"]),
                        (&json!(1), &json!(1))
                    );
                    assert_eq!(outcome["skipped"], left);
                }
            }
        }
        assert_eq!(fs::read(root.join("out/occupied")).unwrap(), b"keep");
    }

    #[test]
    fn any_name_can_be_shown_without_confusion() {
        use std::os::unix::ffi::OsStrExt;
        let binary = Path::new(std::ffi::OsStr::from_bytes(b"a\xff"));
        assert_eq!(display_path(binary), "bytes: [61, ff]");
        assert_ne!(
            display_path(Path::new("bytes: [61, ff]")),
            "bytes: [61, ff]"
        );
        assert_eq!(display_path(Path::new("a/☂")), "a/☂");
    }

    #[test]
    fn an_outcome_is_short_and_its_pages_are_complete() {
        let job = Job::new();
        let skipped = |i: usize| crate::Skipped {
            path: format!("item-{i}").into(),
            kind: if i == 0 {
                crate::Skipped::DENIED
            } else {
                crate::Skipped::PIPE
            },
        };
        let outcome = Outcome {
            skipped: (0..100_000).map(skipped).collect(),
            ..Outcome::default()
        };
        let outcome =
            unsafe { report(&mut (*job.0).state.lock().unwrap(), outcome, Transport::Ssh) };
        let rows = outcome["skipped"].as_array().unwrap();
        assert_eq!(
            (rows.len(), &rows[255]["path"]),
            (256, &json!("item-99999"))
        );
        assert_eq!(outcome["skippedCount"], 100_000);
        assert_eq!(outcome["needsAttention"], true);
        unsafe {
            let first = read(whisk_skipped_page(job.0, 0, 256));
            assert_eq!(first[0]["kind"], "permission denied");
            assert_eq!(first[255]["path"], "item-255");
            let last = read(whisk_skipped_page(job.0, 99_999, 256));
            assert_eq!(last, json!([{"kind": "named pipe", "path": "item-99999"}]));
            assert_eq!(read(whisk_skipped_page(job.0, 100_000, 1)), json!([]));
            assert!(read(whisk_skipped_page(job.0, 0, 257))["error"].is_string());
        }
    }

    #[test]
    fn action_pages_seek_across_spill_and_end_with_the_review() {
        let (temp, value) = fixture("mirror");
        let input = c(&value);
        for i in 0..1300 {
            let dir = if matches!(i, 0 | 255 | 256 | 1024 | 1299) {
                "out"
            } else {
                "in"
            };
            fs::write(temp.path().join(format!("{dir}/f{i:04}")), b"x").unwrap();
        }
        let job = Job::new();
        let page = |name: &str, offset, limit| {
            let action = CString::new(name).unwrap();
            unsafe { read(whisk_action_page(job.0, action.as_ptr(), offset, limit)) }
        };
        unsafe {
            let summary = read(whisk_compare(job.0, input.as_ptr()));
            assert_eq!(summary["counts"], json!({"Add": 1296, "Delete": 5}));
            let mut rows = Vec::new();
            for offset in (0..1301).step_by(128) {
                let batch = read(whisk_page(job.0, offset, 128));
                rows.extend_from_slice(batch.as_array().unwrap());
            }
            for label in ["Add", "Delete", "Replace"] {
                let expected: Vec<_> = rows.iter().filter(|r| r["action"] == label).collect();
                for (i, batch) in expected.chunks(257).enumerate() {
                    assert_eq!(page(label, i * 257, 257), json!(batch));
                }
                assert_eq!(page(label, expected.len(), 1), json!([]));
            }
            assert_eq!(page("Delete", 1, 2)[1]["path"], "f0256");
            for label in ["", "Delete", "Add"] {
                let action = CString::new(label).unwrap();
                let selected: Vec<_> = rows
                    .iter()
                    .filter(|r| label.is_empty() || r["action"] == label)
                    .collect();
                for query in ["F0256", "f129", "f01", "missing", "F00"] {
                    let term = CString::new(query).unwrap();
                    for offset in [0, 1, 255, 256, 1000]
                        .into_iter()
                        .filter(|&n| n < selected.len())
                    {
                        let reply = read(whisk_search_page(
                            job.0,
                            action.as_ptr(),
                            term.as_ptr(),
                            offset,
                        ));
                        let start = reply["offset"].as_u64().unwrap() as usize;
                        assert!((offset..=selected.len()).contains(&start));
                        assert!(!selected[offset..start].iter().any(|r| r["path"]
                            .as_str()
                            .unwrap()
                            .to_ascii_lowercase()
                            .contains(&query.to_ascii_lowercase())));
                        assert_eq!(
                            reply["rows"],
                            json!(&selected[start..(start + PAGE).min(selected.len())])
                        );
                        if label.is_empty() && query == "missing" && offset == 256 {
                            assert!(start >= 1024);
                        }
                    }
                }
            }
            assert_eq!(
                read(whisk_apply(job.0, input.as_ptr(), 5, 0, 0))["items"],
                1301
            );
            assert!(page("Add", 0, 1)["error"].is_string());
            // Each invalid request ends its job.
            let summary = read(whisk_compare(Job::new().0, input.as_ptr()));
            for (name, offset, limit) in [
                ("Delete", 6, 1),
                ("Delete", 0, 0),
                ("Delete", 0, 1025),
                ("Other", 0, 1),
            ] {
                let fresh = Job::new();
                assert_eq!(read(whisk_compare(fresh.0, input.as_ptr())), summary);
                let label = CString::new(name).unwrap();
                let reply = read(whisk_action_page(fresh.0, label.as_ptr(), offset, limit));
                assert!(reply["error"].is_string());
                assert!(read(whisk_page(fresh.0, 0, 1))["error"].is_string());
            }
        }
    }

    #[test]
    fn a_changed_request_or_wrong_consent_never_writes() {
        let (temp, value) = fixture("mirror");
        let (source, extra) = (temp.path().join("in/one\n☂"), temp.path().join("out/file"));
        fs::rename(source, &extra).unwrap();
        let input = c(&value);
        let mut other = value.clone();
        other["verify"] = json!(false);
        let other = c(&other);
        unsafe {
            for (request, deletions, empty) in [
                (&other, 1, 1),
                (&input, 0, 1),
                (&input, 2, 1),
                (&input, 1, 0),
                (&input, 1, 2),
                (&input, 1, 1),
            ] {
                let job = Job::new();
                let summary = read(whisk_compare(job.0, input.as_ptr()));
                assert_eq!(summary["emptySource"], true);
                assert_eq!(summary["deletions"], 1);
                assert!(extra.exists());
                let outcome = read(whisk_apply(job.0, request.as_ptr(), deletions, empty, 0));
                let agreed = request == &input && (deletions, empty) == (1, 1);
                assert_eq!(outcome["items"] == 1, agreed, "{outcome}");
                assert_eq!(extra.exists(), !agreed);
                let again = read(whisk_apply(job.0, input.as_ptr(), 1, 1, 0));
                assert!(again["error"].is_string());
            }
            let job = Job::new();
            whisk_job_cancel(job.0);
            assert_eq!(
                read(whisk_compare(job.0, input.as_ptr()))["cancelled"],
                true
            );
            assert!(read(whisk_compare(Job::new().0, ptr::null()))["error"].is_string());
        }
    }

    #[test]
    fn a_peer_needs_a_numeric_address_and_absolute_paths() {
        let (_temp, mut value) = fixture("copy");
        value["remote"] = json!({"direction": "push", "host": "fe80::1%en0", "route": "ssh",
            "control": "/private/socket", "helper": "/Applications/Whisk.app/Contents/MacOS/whisk-engine"});
        let (_, peer) = request(&value.to_string()).unwrap();
        assert_eq!(peer.unwrap().host, "fe80::1%en0");
        for (key, invalid) in [
            ("host", "alias"),
            ("control", ""),
            ("helper", "relative"),
            ("direction", "both"),
            ("route", "auto"),
        ] {
            let mut bad = value.clone();
            bad["remote"][key] = json!(invalid);
            assert!(request(&bad.to_string()).is_err());
        }
    }

    #[test]
    fn a_cancelled_connection_counts_as_cancelled_and_keeps_its_message() {
        let job = Job::new();
        let response = unsafe {
            read(with_job(job.0, |_, cancel| {
                cancel.cancel();
                Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "receiver stopped",
                ))
            }))
        };
        assert_eq!(
            response,
            json!({"cancelled": true, "error": "receiver stopped"})
        );
    }
}
