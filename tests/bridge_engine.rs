//! The harness creates both disposable roots, checks interface counters,
//! hashes every result, and deletes the fixtures. No product CLI is involved.
use std::{
    env, io,
    path::PathBuf,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use whisk::job::{Cancellation, Phase};
use whisk::sync::remote::{Direction, Endpoint, Route};
use whisk::sync::{Action, Mode, Request, Scope};
use whisk::Transport;

#[test]
#[ignore = "run via scripts/measure-bridge.py --engine on a trusted peer"]
fn measure_reviewed_bridge() -> io::Result<()> {
    let var = |key| env::var(key).expect("run via scripts/measure-bridge.py");
    let local = PathBuf::from(var("BENCH_LOCAL"));
    let remote = PathBuf::from(var("BENCH_REMOTE"));
    assert!(local.starts_with("/private/tmp") && remote.starts_with("/private/tmp"));
    let peer = var("BENCH_BRIDGE").parse().unwrap();
    let push = var("BENCH_DIRECTION") == "push";
    let endpoint = Endpoint {
        host: var("BENCH_HOST"),
        helper: var("BENCH_HELPER").into(),
        control: env::var_os("BENCH_CONTROL").map(Into::into),
        route: Route::Thunderbolt(peer),
        direction: if push {
            Direction::Push
        } else {
            Direction::Pull
        },
    };
    let (src, dst, journal) = if push {
        (
            local.join("input"),
            remote.join("dest"),
            remote.join("recovery"),
        )
    } else {
        (
            remote.join("dest"),
            local.join("back"),
            local.join("recovery"),
        )
    };
    let mixed = var("BENCH_MIXED") == "1";
    let stream = env::var("BENCH_STREAM").as_deref() == Ok("1");
    let scope = if mixed {
        Scope::Selected(vec!["mixed".into()])
    } else if stream {
        Scope::Selected(vec!["dense".into()])
    } else {
        Scope::All
    };
    let mut request = Request::new(src, dst, scope);
    request.mode = Mode::Copy;
    let count: usize = var("BENCH_COUNT").parse().unwrap();
    let size: u64 = var("BENCH_SIZE").parse().unwrap();
    let entries = count + if mixed { 201 } else { usize::from(stream) };
    let full = size + if mixed { 2_000 * 16_384 } else { 0 };
    if let Ok(repeats) = env::var("BENCH_COMPARE") {
        request.mode = Mode::Update;
        let repeats = repeats.parse::<usize>().unwrap();
        for quick in (0..repeats).flat_map(|i| [i % 2 == 0, i % 2 != 0]) {
            request.quick_mode = quick;
            let start = Instant::now();
            let review = endpoint.compare(&request, &Cancellation::default())?;
            let elapsed = start.elapsed();
            assert!(matches!(review.transport(), Transport::Thunderbolt(_, ip) if ip == peer));
            assert_eq!(review.len(), entries);
            assert_eq!(
                review.summary().quick_matches,
                if quick { count } else { 0 }
            );
            assert_eq!(
                review.summary().bytes_read_per_side,
                if quick { 0 } else { full }
            );
            assert_eq!(review.summary().bytes_to_copy, 0);
            for row in review.rows() {
                assert_eq!(row?.action, Action::Skip);
            }
            println!("quick={quick} compare={:.6}", elapsed.as_secs_f64());
        }
        return Ok(());
    }
    request.stream_copy = stream;
    let start = Instant::now();
    let cancel = Cancellation::default();
    let review = endpoint.compare(&request, &cancel)?;
    assert!(matches!(review.transport(), Transport::Thunderbolt(_, ip) if ip == peer));
    assert_eq!(review.summary().streaming, stream);
    assert_eq!(
        review.summary().bytes_to_copy,
        if stream { 0 } else { size }
    );
    assert_eq!(review.len(), if stream { 1 } else { entries });
    for (index, row) in review.rows().enumerate() {
        let row = row?;
        assert_eq!(row.action, Action::Add);
        let path = match index {
            0 if stream && !mixed => "dense".to_owned(),
            _ if !mixed => format!("file{index:04}"),
            0 => "mixed".to_owned(),
            1..=200 => format!("mixed/g{:03}", index - 1),
            _ => {
                let i = index - 201;
                format!("mixed/g{:03}/f{:02}", i / 100, i % 100)
            }
        };
        assert_eq!(row.path, PathBuf::from(path));
    }
    let approved = review.approve_copy(&request)?;
    let comparison = start.elapsed();
    let id = approved.id().to_owned();
    // Sample the controller, including delivery of progress from the peer.
    // Record completion before joining the sampler. A short phase can go unseen.
    let (stop, done) = mpsc::channel::<()>();
    let sampler = thread::spawn(move || {
        let mut last = Phase::Preparing;
        let mut phases = Vec::new();
        while let Err(mpsc::RecvTimeoutError::Timeout) = done.recv_timeout(Duration::from_millis(2))
        {
            let current = cancel.progress().phase;
            if current != last {
                phases.push((current, start.elapsed()));
                last = current;
            }
        }
        phases
    });
    let result = approved.execute(&request, &journal);
    let elapsed = start.elapsed();
    drop(stop);
    for (phase, at) in sampler.join().unwrap() {
        println!("phase={phase:?} at={:.6}", at.as_secs_f64());
    }
    let status = result?;
    assert!(status.complete());
    assert_eq!((status.published, status.published_bytes), (entries, size));
    assert!(status.skipped.is_empty());
    println!(
        "elapsed={:.6} review={:.6} id={id}",
        elapsed.as_secs_f64(),
        comparison.as_secs_f64()
    );
    Ok(())
}
