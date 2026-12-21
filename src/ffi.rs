//! In-process PairSync bridge. No serialized plan or caller-supplied rows can
//! grant write access. Keep the Rust review, approval, and token together.
mod browse;
use crate::job::Cancellation;
use crate::sync::remote::{Direction, Endpoint, RemoteApproved, RemoteReview, Route};
use crate::sync::{
    inspect_copy, Action, ApprovedCopy, CopyOutcome, Mode, Request, Review, Row, Scope, Summary,
    SyncAuthorization,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::ffi::{c_char, CStr, CString, OsString};
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Mutex;

enum State {
    New,
    Reviewed(Plan, ActionIndex),
    Approved(Approval),
    Inspected(Box<Inspection>),
    Reported(Vec<crate::Skipped>),
    Spent,
}

// The UI gets display totals only. The receiver compares the exact opaque
// evidence with a live reconciliation under its recovery lock.
struct Inspection {
    peer: Option<Endpoint>,
    socket: Option<(u64, u64)>,
    destination: PathBuf,
    recovery: PathBuf,
    id: String,
    outcome: CopyOutcome,
}

fn pinned_socket(peer: Option<&Endpoint>) -> io::Result<Option<(u64, u64)>> {
    let Some(peer) = peer.filter(|p| p.direction == Direction::Push) else {
        return Ok(None);
    };
    let m = std::fs::symlink_metadata(peer.control.as_ref().ok_or_else(invalid)?)?;
    if !m.file_type().is_socket() || m.uid() != unsafe { libc::geteuid() } {
        return Err(invalid());
    }
    Ok(Some((m.dev(), m.ino())))
}

enum Plan {
    Local(Box<Review>),
    Remote(Endpoint, Box<RemoteReview>),
}

enum Approval {
    Local(Box<ApprovedCopy>),
    Remote(Endpoint, Box<RemoteApproved>),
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

// Prefix counts over the final, immutable decisions. Only the display uses
// this index; approval consumes the original plan, including hidden rows.
struct ActionIndex(Vec<[usize; ACTIONS.len()]>);

impl ActionIndex {
    fn page(
        &self,
        review: &Plan,
        action: Action,
        mut offset: usize,
        limit: usize,
        cancel: &Cancellation,
    ) -> io::Result<Vec<Row>> {
        let key = action as usize;
        let total = self.0.last().map_or(0, |counts| counts[key]);
        if offset > total || !(1..=1024).contains(&limit) {
            return Err(invalid());
        }
        let end = offset + limit.min(total - offset);
        let mut rows = Vec::with_capacity(end - offset);
        while offset < end {
            cancel.check()?;
            let block = self.0.partition_point(|counts| counts[key] <= offset);
            let before = self.0[..block].last().map_or(0, |counts| counts[key]);
            let count = end.min(self.0[block][key]) - offset;
            let page = review.page(block * PAGE, PAGE)?;
            let matches = page.into_iter().filter(|r| r.action == action);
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

impl Plan {
    fn totals(&self) -> (&Summary, usize) {
        match self {
            Self::Local(r) => (r.summary(), r.len()),
            Self::Remote(_, r) => (r.summary(), r.len()),
        }
    }

    fn page(&self, offset: usize, limit: usize) -> io::Result<Vec<Row>> {
        let (_, len) = self.totals();
        if !(1..=1024).contains(&limit) || offset > len {
            return Err(invalid());
        }
        let rows = match self {
            Self::Local(r) => r.page(offset, limit)?,
            Self::Remote(_, r) => r.page(offset, limit)?,
        };
        if rows.len() != limit.min(len - offset) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(rows)
    }
}

struct WhiskJob {
    cancel: Cancellation,
    state: Mutex<State>,
}

#[no_mangle]
extern "C" fn whisk_job_new_v1() -> *mut WhiskJob {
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
        Ok(
            json!({"phase": format!("{:?}", p.phase), "entries": p.entries,
            "bytes": p.bytes, "processed": p.processed, "published": p.published}),
        )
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
            json!({
                "error": e.to_string(),
                "cancelled": e.kind() == io::ErrorKind::Interrupted,
                "unpublished": crate::sync::is_unpublished(&e)
            })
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
    if value.as_object().map(|m| m.len()) != Some(8 + usize::from(endpoint.is_some())) {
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
    r.pane_revisions = serde_json::from_value(value["revisions"].clone())?;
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
        if let Err(e) = job.cancel.check() {
            // An unused approval cannot have reached EXEC. Never make this
            // inference for a consumed handle or an interrupted inspection.
            return Err(if matches!(*state, State::Approved(_)) {
                *state = State::Spent;
                crate::sync::unpublished(e)
            } else {
                e
            });
        }
        let result = run(&mut state, &job.cancel).map_err(|error| {
            // Transport reads must not use Interrupted inside read_exact:
            // std would retry. Classify cancellation at the job boundary.
            if job.cancel.check().is_ok() || error.kind() == io::ErrorKind::Interrupted {
                return error;
            }
            let clean = crate::sync::is_unpublished(&error);
            let stopped = io::Error::new(io::ErrorKind::Interrupted, error);
            if clean {
                crate::sync::unpublished(stopped)
            } else {
                stopped
            }
        });
        if result.is_err() {
            *state = State::Spent;
        }
        result
    })
}

#[no_mangle]
unsafe extern "C" fn whisk_compare(job: *const WhiskJob, input: *const c_char) -> *mut c_char {
    unsafe {
        with_job(job, |state, cancel| {
            if !matches!(state, State::New) {
                return Err(invalid());
            }
            let (request, endpoint) = request(text(input)?)?;
            let review = match endpoint {
                None => Plan::Local(Box::new(request.compare(cancel)?)),
                Some(endpoint) => {
                    let remote = endpoint.compare(&request, cancel)?;
                    Plan::Remote(endpoint, Box::new(remote))
                }
            };
            let (s, len) = review.totals();
            let mut index = ActionIndex(Vec::with_capacity(len.div_ceil(PAGE)));
            let mut totals = [0usize; ACTIONS.len()];
            for offset in (0..len).step_by(PAGE) {
                cancel.check()?;
                for row in review.page(offset, PAGE)? {
                    row.path
                        .to_str()
                        .ok_or_else(|| io::Error::other("non-UTF-8 path in review"))?;
                    totals[row.action as usize] += 1;
                }
                index.0.push(totals);
            }
            if totals[Action::Delete as usize] != s.deletions
                || totals[Action::Conflict as usize] != s.conflicts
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
                "quickMatches": s.quick_matches, "quickAvailable": s.quick_mode_available,
                "emptySource": s.empty_source
            });
            *state = State::Reviewed(review, index);
            Ok(result)
        })
    }
}

fn display_rows(rows: Vec<Row>) -> Value {
    Value::Array(
        rows.into_iter()
            .map(|r| {
                json!({
                    "path": r.path, "action": format!("{:?}", r.action),
                    "reason": format!("{:?}", r.reason), "bytes": r.bytes_to_copy
                })
            })
            .collect(),
    )
}

#[no_mangle]
unsafe extern "C" fn whisk_page(job: *const WhiskJob, offset: usize, limit: usize) -> *mut c_char {
    unsafe {
        with_job(job, |state, _| {
            let State::Reviewed(review, _) = state else {
                return Err(invalid());
            };
            Ok(display_rows(review.page(offset, limit)?))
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
            let State::Reviewed(review, index) = state else {
                return Err(invalid());
            };
            let label = text(action)?;
            let action = ACTIONS
                .into_iter()
                .find(|a| format!("{a:?}") == label)
                .ok_or_else(invalid)?;
            let rows = index.page(review, action, offset, limit, cancel)?;
            Ok(display_rows(rows))
        })
    }
}

#[no_mangle]
unsafe extern "C" fn whisk_approve(
    job: *const WhiskJob,
    input: *const c_char,
    quiescent: u8,
    deletions: usize,
    confirm_empty: u8,
) -> *mut c_char {
    unsafe {
        with_job(job, |state, _| {
            let State::Reviewed(review, _) = std::mem::replace(state, State::Spent) else {
                return Err(invalid());
            };
            let (current, endpoint) = request(text(input)?)?;
            let (summary, _) = review.totals();
            if quiescent > 1
                || confirm_empty > 1
                || deletions != summary.deletions
                || summary.conflicts != 0
            {
                return Err(invalid());
            }
            let auth = SyncAuthorization {
                quiescent: quiescent == 1,
                deletions,
                confirm_empty: confirm_empty == 1,
            };
            let approved = match (review, endpoint) {
                (Plan::Local(r), None) => Approval::Local(Box::new(match current.mode {
                    Mode::Copy => r.approve_copy(&current)?,
                    _ => r.approve_sync(&current, auth)?,
                })),
                (Plan::Remote(expected, r), Some(live)) if expected == live => Approval::Remote(
                    expected,
                    Box::new(match current.mode {
                        Mode::Copy => r.approve_copy(&current)?,
                        _ => r.approve_sync(&current, auth)?,
                    }),
                ),
                _ => return Err(invalid()),
            };
            let id = match &approved {
                Approval::Local(a) => a.id(),
                Approval::Remote(_, a) => a.id(),
            };
            let result = json!({"id": id});
            *state = State::Approved(approved);
            Ok(result)
        })
    }
}

fn skipped_rows(rows: &[crate::Skipped]) -> Value {
    Value::Array(
        rows.iter()
            .map(|s| json!({"path": s.path, "kind": s.kind}))
            .collect(),
    )
}

#[no_mangle]
unsafe extern "C" fn whisk_skipped_page(
    job: *const WhiskJob,
    offset: usize,
    limit: usize,
) -> *mut c_char {
    unsafe {
        with_job(job, |state, _| {
            let rows = match state {
                State::Reported(rows) => rows,
                State::Inspected(review) => &review.outcome.skipped,
                _ => return Err(invalid()),
            };
            if !(1..=256).contains(&limit) || offset > rows.len() {
                return Err(invalid());
            }
            Ok(skipped_rows(&rows[offset..rows.len().min(offset + limit)]))
        })
    }
}

fn receipt(outcome: &CopyOutcome) -> Value {
    // Bound display work before allocating JSON. Keep the full outcome for
    // locked reconciliation, including skipped paths outside this window.
    let count = outcome.skipped.len();
    let changed = outcome
        .skipped
        .iter()
        .any(|s| matches!(s.kind, "changed source" | "missing source"));
    let skipped = skipped_rows(&outcome.skipped[count.saturating_sub(256)..]);
    json!({
        "planned": outcome.planned, "bytes": outcome.bytes_to_copy,
        "published": outcome.published, "publishedBytes": outcome.published_bytes,
        "staged": outcome.staged, "uncertain": outcome.uncertain,
        "complete": outcome.complete(), "pending": outcome.pending, "skipped": skipped,
        "skippedCount": count, "sourceChanged": changed
    })
}

#[no_mangle]
unsafe extern "C" fn whisk_execute(
    job: *const WhiskJob,
    input: *const c_char,
    recovery: *const c_char,
) -> *mut c_char {
    unsafe {
        with_job(job, |state, _| {
            let State::Approved(approved) = std::mem::replace(state, State::Spent) else {
                return Err(invalid());
            };
            let (current, endpoint) = text(input)
                .and_then(request)
                .map_err(crate::sync::unpublished)?;
            let path = Path::new(text(recovery).map_err(crate::sync::unpublished)?);
            if !path.is_absolute() {
                return Err(crate::sync::unpublished(invalid()));
            }
            match (approved, endpoint) {
                (Approval::Local(a), None) => a.execute(&current, path),
                (Approval::Remote(expected, a), Some(live)) if expected == live => {
                    a.execute(&current, path)
                }
                _ => Err(crate::sync::unpublished(invalid())),
            }
            .map(|outcome| {
                let result = receipt(&outcome);
                *state = State::Reported(outcome.skipped);
                result
            })
        })
    }
}

#[no_mangle]
unsafe extern "C" fn whisk_remote_recovery(
    job: *const WhiskJob,
    remote: *const c_char,
    destination: *const c_char,
) -> *mut c_char {
    unsafe {
        with_job(job, |state, cancel| {
            let storage = match state {
                State::Approved(Approval::Remote(_, a))
                    if remote.is_null() && destination.is_null() =>
                {
                    a.prepare_recovery()?
                }
                State::New if !remote.is_null() && !destination.is_null() => {
                    let peer = endpoint(&serde_json::from_str(text(remote)?)?)?;
                    let socket = pinned_socket(Some(&peer))?;
                    let storage = peer.recovery_path(Path::new(text(destination)?), cancel)?;
                    if socket != pinned_socket(Some(&peer))? {
                        return Err(invalid());
                    }
                    storage
                }
                _ => return Err(invalid()),
            };
            cancel.check()?;
            if !storage.is_absolute() {
                return Err(invalid());
            }
            Ok(json!(storage.to_str().ok_or_else(invalid)?))
        })
    }
}

#[no_mangle]
unsafe extern "C" fn whisk_inspect(
    job: *const WhiskJob,
    remote: *const c_char,
    destination: *const c_char,
    recovery: *const c_char,
    id: *const c_char,
) -> *mut c_char {
    unsafe {
        with_job(job, |state, cancel| {
            if !matches!(state, State::New) {
                return Err(invalid());
            }
            let peer = if remote.is_null() {
                None
            } else {
                Some(endpoint(&serde_json::from_str(text(remote)?)?)?)
            };
            let destination = Path::new(text(destination)?);
            let recovery = Path::new(text(recovery)?);
            let id = text(id)?;
            if !destination.is_absolute()
                || !recovery.is_absolute()
                || id.len() != 32
                || !id.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(invalid());
            }
            let socket = pinned_socket(peer.as_ref())?;
            let outcome = match &peer {
                Some(p) => p.inspect_copy_with_cancel(destination, recovery, id, cancel)?,
                None => inspect_copy(destination, recovery, id)?,
            };
            cancel.check()?;
            if socket != pinned_socket(peer.as_ref())? {
                return Err(invalid());
            }
            let result = receipt(&outcome);
            *state = if outcome.pending && outcome.uncertain == 0 {
                State::Inspected(Box::new(Inspection {
                    peer,
                    socket,
                    destination: destination.to_owned(),
                    recovery: recovery.to_owned(),
                    id: id.to_owned(),
                    outcome,
                }))
            } else {
                State::Reported(outcome.skipped)
            };
            Ok(result)
        })
    }
}

#[no_mangle]
unsafe extern "C" fn whisk_acknowledge_interrupted_copy(
    job: *const WhiskJob,
    id: *const c_char,
    confirmed: u8,
) -> *mut c_char {
    unsafe {
        with_job(job, |state, cancel| {
            let State::Inspected(review) = std::mem::replace(state, State::Spent) else {
                return Err(invalid());
            };
            let Inspection {
                peer,
                socket,
                destination,
                recovery,
                id: expected,
                outcome,
            } = *review;
            if confirmed != 1 || text(id)? != expected || pinned_socket(peer.as_ref())? != socket {
                return Err(invalid());
            }
            cancel.check()?;
            match peer {
                Some(p) => p.acknowledge_interrupted_copy_with_cancel(
                    &destination,
                    &recovery,
                    &expected,
                    &outcome,
                    cancel,
                )?,
                None => crate::sync::acknowledge_interrupted_copy(
                    &destination,
                    &recovery,
                    &expected,
                    &outcome,
                )?,
            }
            Ok(json!({"acknowledged": true}))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    struct Job(*mut WhiskJob);
    impl Drop for Job {
        fn drop(&mut self) {
            unsafe { whisk_job_free(self.0) }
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

    fn fixture() -> (tempfile::TempDir, Value, CString) {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        for name in ["in", "out", "private"] {
            fs::create_dir(base.join(name)).unwrap();
        }
        let private = base.join("private");
        fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(base.join("in/one\n☂"), b"test").unwrap();
        let request = json!({
            "source": base.join("in"), "destination": base.join("out"),
            "mode": "copy", "quick": true, "verify": true, "scope": ["one\n☂"],
            "excluded": [], "revisions": [1, 2]
        });
        (
            temp,
            request,
            CString::new(private.to_str().unwrap()).unwrap(),
        )
    }

    #[test]
    fn receipt_bounds_display_only_and_tracks_omitted_source_changes() {
        let (_temp, value, recovery) = fixture();
        let (req, _) = request(&value.to_string()).unwrap();
        let mut outcome = req
            .compare(&Cancellation::default())
            .unwrap()
            .approve_copy(&req)
            .unwrap()
            .execute(&req, Path::new(recovery.to_str().unwrap()))
            .unwrap();
        for kind in ["missing source", "changed source", "named pipe"] {
            outcome.skipped = (0..100_000)
                .map(|i| crate::Skipped {
                    path: format!("item-{i}").into(),
                    kind: if i == 0 { kind } else { "named pipe" },
                })
                .collect();
            let display = receipt(&outcome);
            let rows = display["skipped"].as_array().unwrap();
            assert_eq!(rows.len(), 256);
            assert_eq!(rows[0]["path"], "item-99744");
            assert_eq!(rows[255]["path"], "item-99999");
            assert_eq!(display["skippedCount"], 100_000);
            assert_eq!(display["sourceChanged"], kind != "named pipe");
            assert_eq!(outcome.skipped.len(), 100_000);
            assert_eq!(outcome.skipped[0].kind, kind);
            let job = Job(whisk_job_new_v1());
            unsafe {
                *(*job.0).state.lock().unwrap() =
                    State::Reported(std::mem::take(&mut outcome.skipped));
                let first = read(whisk_skipped_page(job.0, 0, 256));
                assert_eq!(first[0]["kind"], kind);
                assert_eq!(first[255]["path"], "item-255");
                let last = read(whisk_skipped_page(job.0, 99_999, 256));
                assert_eq!(last, json!([{"kind": "named pipe", "path": "item-99999"}]));
                assert_eq!(read(whisk_skipped_page(job.0, 100_000, 1)), json!([]));
                assert!(read(whisk_skipped_page(job.0, 0, 257))["error"].is_string());
            }
        }
    }

    #[test]
    fn action_pages_seek_across_spill_and_expire_at_approval() {
        let (temp, mut value, _) = fixture();
        value["scope"] = json!("all");
        value["mode"] = json!("mirror");
        let input = CString::new(value.to_string()).unwrap();
        for i in 0..1300 {
            let dir = if matches!(i, 0 | 255 | 256 | 1024 | 1299) {
                "out"
            } else {
                "in"
            };
            fs::write(temp.path().join(format!("{dir}/f{i:04}")), b"x").unwrap();
        }
        let job = Job(whisk_job_new_v1());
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
            assert!(read(whisk_approve(job.0, input.as_ptr(), 1, 5, 0))["id"].is_string());
            assert!(page("Add", 0, 1)["error"].is_string());
            // Each invalid request consumes its handle.
            for (name, offset, limit) in [
                ("Delete", 6, 1),
                ("Delete", 0, 0),
                ("Delete", 0, 1025),
                ("Other", 0, 1),
            ] {
                let fresh = Job(whisk_job_new_v1());
                assert_eq!(read(whisk_compare(fresh.0, input.as_ptr())), summary);
                let label = CString::new(name).unwrap();
                let reply = read(whisk_action_page(fresh.0, label.as_ptr(), offset, limit));
                assert!(reply["error"].is_string());
                assert!(read(whisk_page(fresh.0, 0, 1))["error"].is_string());
            }
        }
    }

    #[test]
    fn copy_pages_and_receipt_are_bound_to_a_single_approval() {
        let (temp, request, recovery) = fixture();
        let destination = CString::new(request["destination"].as_str().unwrap()).unwrap();
        let input = CString::new(request.to_string()).unwrap();
        let job = Job(whisk_job_new_v1());
        unsafe {
            assert_eq!(read(whisk_compare(job.0, input.as_ptr()))["bytes"], 4);
            assert_eq!(read(whisk_page(job.0, 0, 1))[0]["path"], "one\n☂");
            assert_eq!(read(whisk_page(job.0, 1, 1)), json!([]));
            let approval = read(whisk_approve(job.0, input.as_ptr(), 0, 0, 0));
            let id = CString::new(approval["id"].as_str().unwrap()).unwrap();
            let receipt = read(whisk_execute(job.0, input.as_ptr(), recovery.as_ptr()));
            assert_eq!(
                read(whisk_job_progress(job.0)),
                json!({
                    "phase":"Verifying", "entries":1, "published":1, "bytes":4, "processed":4
                })
            );
            assert_eq!(receipt["complete"], true);
            assert_eq!(receipt["publishedBytes"], 4);
            assert_eq!(fs::read(temp.path().join("out/one\n☂")).unwrap(), b"test");
            let check = Job(whisk_job_new_v1());
            assert_eq!(
                read(whisk_inspect(
                    check.0,
                    ptr::null(),
                    destination.as_ptr(),
                    recovery.as_ptr(),
                    id.as_ptr()
                )),
                receipt
            );
            assert!(
                read(whisk_acknowledge_interrupted_copy(check.0, id.as_ptr(), 1))["error"]
                    .is_string()
            );
            assert!(
                read(whisk_execute(job.0, input.as_ptr(), recovery.as_ptr()))["error"].is_string()
            );
        }
    }

    #[test]
    fn interrupted_review_binds_private_evidence_and_is_single_use() {
        let (_temp, value, recovery) = fixture();
        let (req, _) = request(&value.to_string()).unwrap();
        let root = Path::new(recovery.to_str().unwrap());
        let dest = CString::new(req.destination.to_str().unwrap()).unwrap();
        let approved = req
            .compare(&Cancellation::default())
            .unwrap()
            .approve_copy(&req)
            .unwrap();
        let id = CString::new(approved.id()).unwrap();
        let archive = root.join(format!(".whisk-interrupted-{}", approved.id()));
        let complete = root.join(format!(".whisk-complete-{}", approved.id()));
        let pending = root.join(".whisk-transaction");
        assert!(approved.execute(&req, root).unwrap().complete());
        // Simulate interruption just before the final receipt rename.
        fs::rename(&complete, &pending).unwrap();
        let inspect = |job: &Job| unsafe {
            read(whisk_inspect(
                job.0,
                ptr::null(),
                dest.as_ptr(),
                recovery.as_ptr(),
                id.as_ptr(),
            ))
        };
        let acknowledge = |job: &Job, key: &CString, consent| unsafe {
            read(whisk_acknowledge_interrupted_copy(
                job.0,
                key.as_ptr(),
                consent,
            ))
        };
        let wrong = CString::new("0".repeat(32)).unwrap();
        let new = || Job(whisk_job_new_v1());
        assert!(acknowledge(&new(), &id, 1)["error"].is_string());
        for (key, consent) in [(&id, 0), (&id, 2), (&wrong, 1)] {
            let job = new();
            let shown = inspect(&job);
            assert_eq!(shown["complete"], false);
            assert_eq!(shown["pending"], true);
            assert_eq!(shown["uncertain"], 0);
            assert!(shown.get("evidence").is_none());
            assert!(acknowledge(&job, key, consent)["error"].is_string());
            assert!(acknowledge(&job, &id, 1)["error"].is_string());
            assert!(pending.is_dir());
        }
        let cancelled = new();
        inspect(&cancelled);
        unsafe { whisk_job_cancel(cancelled.0) };
        assert_eq!(acknowledge(&cancelled, &id, 1)["cancelled"], true);
        let stale = new();
        let shown = inspect(&stale);
        // A missing final installed record changes evidence, but the same
        // visible inode still reconciles to exactly the same displayed totals.
        fs::write(pending.join("installed"), []).unwrap();
        let fresh = new();
        assert_eq!(inspect(&fresh), shown);
        assert!(acknowledge(&stale, &id, 1)["error"].is_string());
        assert!(pending.is_dir());
        assert_eq!(acknowledge(&fresh, &id, 1)["acknowledged"], true);
        assert!(acknowledge(&fresh, &id, 1)["error"].is_string());
        assert!(!pending.exists() && !complete.exists());
        assert!(archive.join("intent").is_file() && archive.join("installed").is_file());
        assert_eq!(inspect(&new())["complete"], false);
        assert_eq!(inspect(&new())["pending"], false);
        assert_eq!(fs::read(req.destination.join("one\n☂")).unwrap(), b"test");
    }

    #[test]
    fn endpoint_requires_pinned_numeric_address_and_literal_paths() {
        let (_, mut value, _) = fixture();
        value["remote"] = json!({"direction":"push", "host":"fe80::1%en0", "route":"ssh",
            "control":"/private/socket", "helper":"/Applications/PairSync.app/Contents/MacOS/whisk"});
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
    fn transport_cancellation_keeps_the_receiver_diagnostic_and_outcome() {
        for clean in [false, true] {
            let job = Job(whisk_job_new_v1());
            let response = unsafe {
                read(with_job(job.0, |_, cancel| {
                    cancel.cancel();
                    let error =
                        io::Error::new(io::ErrorKind::ConnectionAborted, "receiver stopped");
                    Err(if clean {
                        crate::sync::unpublished(error)
                    } else {
                        error
                    })
                }))
            };
            assert_eq!(response["cancelled"], true);
            assert_eq!(response["unpublished"], clean);
            assert_eq!(response["error"], "receiver stopped");
        }
    }

    #[test]
    fn cancellation_before_execution_is_distinct_from_a_missing_journal() {
        let (temp, request, recovery) = fixture();
        let input = CString::new(request.to_string()).unwrap();
        unsafe {
            let job = Job(whisk_job_new_v1());
            assert_eq!(read(whisk_compare(job.0, input.as_ptr()))["rows"], 1);
            let approval = read(whisk_approve(job.0, input.as_ptr(), 0, 0, 0));
            let id = CString::new(approval["id"].as_str().unwrap()).unwrap();
            whisk_job_cancel(job.0);
            let result = read(whisk_execute(job.0, input.as_ptr(), recovery.as_ptr()));
            assert_eq!(result["cancelled"], true);
            assert_eq!(result["unpublished"], true, "{result}");
            let inspector = Job(whisk_job_new_v1());
            let dst = CString::new(request["destination"].as_str().unwrap()).unwrap();
            let missing = read(whisk_inspect(
                inspector.0,
                ptr::null(),
                dst.as_ptr(),
                recovery.as_ptr(),
                id.as_ptr(),
            ));
            assert!(missing["error"].is_string());
            assert_eq!(missing["unpublished"], false);
        }
        for dir in ["private", "out"] {
            assert_eq!(fs::read_dir(temp.path().join(dir)).unwrap().count(), 0);
        }
    }

    #[test]
    fn invalid_state_cancellation_and_changed_requests_cannot_write() {
        let (temp, mut request, recovery) = fixture();
        let input = CString::new(request.to_string()).unwrap();
        request["revisions"][0] = json!(3);
        let stale = CString::new(request.to_string()).unwrap();
        unsafe {
            for failure in 0..6 {
                let job = Job(whisk_job_new_v1());
                if failure == 0 {
                    whisk_job_cancel(job.0);
                    assert_eq!(
                        read(whisk_compare(job.0, input.as_ptr()))["cancelled"],
                        true
                    );
                    continue;
                }
                assert_eq!(read(whisk_compare(job.0, input.as_ptr()))["rows"], 1);
                let response = match failure {
                    1 => read(whisk_page(job.0, 0, 1025)),
                    2 => read(whisk_approve(job.0, stale.as_ptr(), 0, 0, 0)),
                    3 => read(whisk_approve(job.0, ptr::null(), 0, 0, 0)),
                    _ => {
                        assert!(
                            read(whisk_approve(job.0, input.as_ptr(), 0, 0, 0))["id"].is_string()
                        );
                        if failure == 4 {
                            whisk_job_cancel(job.0);
                        }
                        read(whisk_execute(job.0, stale.as_ptr(), recovery.as_ptr()))
                    }
                };
                assert!(response["error"].is_string());
                assert!(
                    read(whisk_execute(job.0, input.as_ptr(), recovery.as_ptr()))["error"]
                        .is_string()
                );
            }
        }
        assert_eq!(fs::read_dir(temp.path().join("out")).unwrap().count(), 0);
    }

    #[test]
    fn mirror_requires_exact_consent_and_separate_empty_source_approval() {
        let (temp, mut request, recovery) = fixture();
        fs::rename(temp.path().join("in/one\n☂"), temp.path().join("out/file")).unwrap();
        request["scope"] = json!("all");
        request["mode"] = json!("mirror");
        let input = CString::new(request.to_string()).unwrap();
        unsafe {
            for (quiet, count, empty) in [(0, 1, 1), (1, 0, 1), (1, 1, 0), (1, 1, 1)] {
                let job = Job(whisk_job_new_v1());
                let summary = read(whisk_compare(job.0, input.as_ptr()));
                assert_eq!(summary["emptySource"], true);
                assert_eq!(summary["deletions"], 1);
                let approval = read(whisk_approve(job.0, input.as_ptr(), quiet, count, empty));
                assert_eq!(fs::read(temp.path().join("out/file")).unwrap(), b"test");
                if (quiet, count, empty) == (1, 1, 1) {
                    assert!(approval["id"].is_string());
                    let receipt = read(whisk_execute(job.0, input.as_ptr(), recovery.as_ptr()));
                    assert_eq!(receipt["complete"], true, "{receipt}");
                    assert!(!temp.path().join("out/file").exists());
                } else {
                    assert!(approval["error"].is_string());
                    assert!(
                        read(whisk_execute(job.0, input.as_ptr(), recovery.as_ptr()))["error"]
                            .is_string()
                    );
                }
            }
        }
    }
}
