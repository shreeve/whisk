//! Comparison scheduling and receiver trials with preframed input and real private slots.
use super::*;
use std::io::{Cursor, Read};
use std::time::Instant;

fn item(out: &mut Vec<u8>, bytes: &[u8], attrs: &[u8], verify: bool) {
    out.extend_from_slice(b"ITEMSPAN");
    out.extend_from_slice(&0u64.to_be_bytes());
    out.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    for (i, block) in bytes.chunks(payload::BLOCK).enumerate() {
        if i != 0 {
            out.push(1);
        }
        out.extend_from_slice(block);
    }
    if verify {
        out.extend_from_slice(b"VRFY");
        out.extend_from_slice(&xxhash_rust::xxh3::xxh3_128(bytes).to_be_bytes());
    } else {
        out.extend_from_slice(b"SENT");
    }
    out.extend_from_slice(b"ATTR");
    out.extend_from_slice(attrs);
    out.extend_from_slice(b"OKAY");
}

fn template() -> io::Result<(Stamp, Vec<u8>)> {
    let file = tempfile::NamedTempFile::new()?;
    let mut attrs = Vec::new();
    attrs::send(&mut attrs, file.as_file())?;
    let stamp = scan::metadata(rustix::fs::fstat(file.as_file())?)?;
    Ok((stamp, attrs))
}

#[test]
fn parallel_hashes_use_the_requested_range() -> io::Result<()> {
    let (mut tail, _) = template()?;
    tail.size = 16_777_216;
    let mut medium = tail.clone();
    medium.size = 1_048_576;
    let mut larger = medium.clone();
    larger.size += 1;
    let name = OsStr::new("item");
    let mut jobs = [(name, &tail); 32];
    assert!(!parallel_hashes(&jobs[..31], 0));
    assert!(parallel_hashes(&jobs, 0));
    assert!(parallel_hashes(&jobs, 1));
    assert!(!parallel_hashes(&jobs, 2));
    assert!(parallel_hashes(&jobs, 3));
    jobs[31].1 = &medium;
    assert!(parallel_hashes(&jobs, 1));
    jobs[31].1 = &larger;
    assert!(parallel_hashes(&jobs, 0));
    assert!(!parallel_hashes(&jobs, 1));
    Ok(())
}

#[test]
fn mixed_replies_keep_versions_digests_and_slots_in_order() -> io::Result<()> {
    let (mut small, attrs) = template()?;
    small.size = payload::SMALL as u64;
    let mut large = small.clone();
    large.size = (payload::BLOCK + 1) as u64;
    let mut revised = large.clone();
    revised.mtime.0 -= 1;
    let path = Path::new("item");
    let mut requests = vec![(path, &small, 0); 32];
    requests[15].1 = &large;
    assert!(!parallel_files(&requests));
    requests.push((path, &small, 0));
    assert!(parallel_files(&requests));
    let mut directory = small.clone();
    directory.kind = Kind::Dir;
    requests.push((path, &directory, 0));
    assert!(!parallel_files(&requests));
    requests.pop();
    let mut replies = Vec::new();
    for (i, request) in requests.iter_mut().enumerate() {
        request.2 = 2 * i;
        match i {
            15 => {
                // Abandon an open streaming slot and retry within this reply.
                replies.extend_from_slice(b"ITEMREDO");
                put_entry(&mut replies, path, &revised)?;
            }
            4 => {
                replies.extend_from_slice(b"GONE");
                continue;
            }
            7 => {
                replies.extend_from_slice(b"EDIT");
                continue;
            }
            _ => {}
        }
        item(
            &mut replies,
            &vec![i as u8; request.1.size as usize],
            &attrs,
            true,
        );
    }
    replies.extend_from_slice(b"NEXT");
    let temp = tempfile::tempdir()?;
    let dir = File::open(temp.path())?;
    let mut results = Vec::new();
    let source = Source::fixture(small.clone(), Cursor::new(replies));
    source.stage_batch(
        &requests,
        (&dir, None),
        true,
        &Cancellation::default(),
        &mut results,
    )?;
    source.channel()?.with(|io| expect(io, b"NEXT"))?;
    assert_eq!(requests.len(), results.len());
    for (i, (result, &(_, stamp, index))) in results.iter().zip(&requests).enumerate() {
        let slot = temp.path().join(index.to_string());
        assert_eq!(result.edited, i == 7);
        assert_eq!(result.revision.as_ref(), (i == 15).then_some(&revised));
        if matches!(i, 4 | 7) {
            assert!(result.destination.is_none() && result.digest.is_none());
            assert!(!slot.try_exists()?);
        } else {
            let bytes = vec![i as u8; stamp.size as usize];
            assert_eq!(std::fs::read(slot)?, bytes);
            assert_eq!(result.digest, Some(xxhash_rust::xxh3::xxh3_128(&bytes)));
            assert_eq!(
                result.destination.as_ref().unwrap().mtime,
                result.revision.as_ref().unwrap_or(stamp).mtime
            );
        }
    }
    Ok(())
}

// Each worker must finish its current batch before the caller releases the
// next one. Dropping the channels also wakes parked workers on failure.
fn persistent(
    batches: &[impl Fn(&mut payload::Small) -> io::Result<()> + Sync],
    width: usize,
    reuse: bool,
) -> io::Result<()> {
    let run = || {
        let mut small = payload::Small::default();
        move |batch: usize| {
            if !reuse {
                small = payload::Small::default();
            }
            batches[batch](&mut small)
        }
    };
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 1..width {
            let (start, jobs) = std::sync::mpsc::sync_channel(1);
            let (done, finished) = std::sync::mpsc::sync_channel(1);
            let mut work = run();
            scope.spawn(move || {
                while let Ok(i) = jobs.recv() {
                    if done.send(work(i)).is_err() {
                        break;
                    }
                }
            });
            workers.push((start, finished));
        }
        let mut caller = run();
        for i in 0..batches.len() {
            for (start, _) in &workers {
                start.send(i).map_err(io::Error::other)?;
            }
            caller(i)?;
            for (_, finished) in &workers {
                finished.recv().map_err(io::Error::other)??;
            }
        }
        Ok(())
    })
}

#[derive(Clone, Copy, Debug)]
enum Policy {
    Baseline,
    Mixed,
    Eight,
    Persistent(usize, bool),
}

fn trial(
    inputs: &[Arc<[u8]>],
    requests: &[(&Path, &Stamp, usize)],
    policy: Policy,
) -> io::Result<f64> {
    let temp = tempfile::tempdir()?;
    let dir = File::open(temp.path())?;
    let cancel = Cancellation::default();
    let mut streams: Vec<_> = inputs
        .iter()
        .map(|data| Connection::fixture(Cursor::new(data.clone())))
        .collect();
    let mut results: Vec<_> = requests.iter().map(|_| Staged::default()).collect();
    let start = Instant::now();
    let jobs = streams
        .iter_mut()
        .zip(requests.chunks(BATCH))
        .zip(results.chunks_mut(BATCH));
    if let Policy::Persistent(width, reuse) = policy {
        let batches: Vec<_> = jobs
            .map(|((io, batch), output)| {
                assert!(parallel_files(batch));
                receiver(io, batch, (&dir, None), false, &cancel, output)
            })
            .collect();
        persistent(&batches, width, reuse)?;
    } else {
        for ((io, batch), output) in jobs {
            let parallel = match policy {
                Policy::Baseline => {
                    batch.len() >= 32
                        && batch.iter().all(|(_, s, _)| {
                            s.kind == Kind::File && s.size <= payload::SMALL as u64
                        })
                }
                _ => parallel_files(batch),
            };
            if parallel {
                let width = if matches!(policy, Policy::Eight) {
                    8
                } else {
                    4
                };
                run_workers(
                    width,
                    receiver(io, batch, (&dir, None), false, &cancel, output),
                )?;
            } else {
                for (&(path, stamp, index), result) in batch.iter().zip(output) {
                    cancel.check()?;
                    let (parent, slot) = tree::slot(&dir, None, path, index)?;
                    *result = payload::read(io, path, stamp, &parent, &slot, false, &cancel)?;
                }
            }
        }
    }
    let ms = start.elapsed().as_secs_f64() * 1000.;
    for stream in &mut streams {
        assert_eq!(stream.read(&mut [0])?, 0);
    }
    assert_eq!(tree::count_children(&dir)?, requests.len());
    for (result, &(_, stamp, index)) in results.iter().zip(requests) {
        let slot = index.to_string();
        let actual = scan::lookup(&dir, slot.as_ref())?;
        assert_eq!(result.destination.as_ref(), Some(&actual));
        assert_eq!(
            (actual.mode, actual.mtime, actual.links),
            (stamp.mode, stamp.mtime, 1)
        );
        assert_eq!(
            std::fs::read(temp.path().join(slot))?,
            vec![index as u8; stamp.size as usize]
        );
    }
    Ok(ms)
}

#[test]
#[ignore = "release receiver benchmark; see docs/mixed-scheduling.md"]
fn paired_scheduling() -> io::Result<()> {
    use Policy::*;
    let (mut small, attrs) = template()?;
    small.size = 1024;
    let mut large = small.clone();
    large.size = 128 * 1024;
    for shape in ["mixed", "small", "large"] {
        let mut inputs = Vec::new();
        let mut requests = Vec::new();
        for _ in 0..if shape == "large" { 2 } else { 12 } {
            let mut data = Vec::new();
            for i in 0..BATCH {
                let stamp = if shape == "large" || (shape == "mixed" && i % 32 == 15) {
                    &large
                } else {
                    &small
                };
                let index = requests.len();
                requests.push((Path::new("item"), stamp, index));
                item(
                    &mut data,
                    &vec![index as u8; stamp.size as usize],
                    &attrs,
                    false,
                );
            }
            inputs.push(Arc::from(data));
        }
        let mut pairs = vec![(Baseline, Mixed, 32)];
        if shape != "large" {
            pairs.extend([1, 2, 4, 6, 8].map(|w| (Mixed, Persistent(w, true), 8)));
            pairs.push((Mixed, Eight, 16));
            for (width, fresh) in [(4, Mixed), (8, Eight)] {
                pairs.push((fresh, Persistent(width, false), 16));
                pairs.push((Persistent(width, false), Persistent(width, true), 16));
            }
        }
        for (a, b, rounds) in pairs {
            for round in 0..=rounds {
                let mut times = [0.; 2];
                for side in [round % 2, 1 - round % 2] {
                    times[side] = trial(&inputs, &requests, [a, b][side])?;
                }
                eprintln!(
                    "{shape} {a:?} {b:?} {round} {:.3} {:.3}",
                    times[0], times[1]
                );
            }
        }
    }
    Ok(())
}
