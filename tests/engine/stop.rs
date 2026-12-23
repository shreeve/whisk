//! Stopping leaves whole files, and syncing again finishes the job.
use super::*;

/// Run a job on another thread, and stop it once `ready`.
fn stop_when<T: Send>(
    cancel: &Cancellation,
    ready: impl Fn(whisk::job::Progress) -> bool,
    job: impl FnOnce() -> io::Result<T> + Send,
) -> io::Result<T> {
    act_when(cancel, ready, || cancel.cancel(), job)
}

/// Run a job on another thread, and `act` once it is `ready`.
fn act_when<T: Send>(
    cancel: &Cancellation,
    ready: impl Fn(whisk::job::Progress) -> bool,
    act: impl FnOnce(),
    job: impl FnOnce() -> io::Result<T> + Send,
) -> io::Result<T> {
    std::thread::scope(|scope| {
        let job = scope.spawn(job);
        while !ready(cancel.progress()) && !job.is_finished() {
            std::thread::yield_now();
        }
        act();
        job.join().unwrap()
    })
}

#[test]
fn stopping_among_many_files_leaves_each_old_or_new() -> io::Result<()> {
    everywhere(|p| {
        const COUNT: usize = 6000;
        for i in 0..COUNT {
            p.source(&[(&format!("{i:04}"), "contents")])?;
            p.destination(&[(&format!("{i:04}"), "old")])?;
        }
        let cancel = Cancellation::default();
        let review = p.compare_with(&cancel)?;
        let ready = |now: whisk::job::Progress| now.items_done >= 100;
        let result = stop_when(&cancel, ready, || p.apply(review));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        p.tidy()?;
        let mut old = 0;
        for i in 0..COUNT {
            let data = fs::read(p.dst(&format!("{i:04}")))?;
            assert!(data == b"old" || data == b"contents");
            old += usize::from(data == b"old");
        }
        assert!(old > 0, "{}: stopped too late", p.name());
        p.sync()?;
        p.settled()
    })
}

#[test]
fn stopping_inside_a_large_file_leaves_nothing_behind() -> io::Result<()> {
    for verify in [false, true] {
        for route in [Direction::Push, Direction::Pull] {
            let mut p = Pair::new(Some(route))?;
            p.request.verify_content = verify;
            let data = vec![7; 256 << 20];
            fs::write(p.src("long"), data)?;
            p.select(&["long"]);
            p.request.mode = Mode::Copy;
            let cancel = Cancellation::default();
            let ready = |now: whisk::job::Progress| now.bytes_done > 0;
            let result = stop_when(&cancel, ready, || {
                transfer::copy(&p.request, p.peer.as_ref(), &cancel)
            });
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
            p.tidy()?;
            assert!(!p.dst("long").exists());
        }
    }
    Ok(())
}

/// A file that loses its end while Whisk reads it is probably being written
/// again. The good copy stays.
#[test]
fn a_file_that_becomes_shorter_does_not_replace_its_copy() -> io::Result<()> {
    for verify in [false, true] {
        for route in [Direction::Push, Direction::Pull] {
            let mut p = Pair::new(Some(route))?;
            p.request.verify_content = verify;
            let size = 256 << 20;
            fs::write(p.src("long"), vec![7; size])?;
            p.destination(&[("long", "a good copy")])?;
            let cancel = Cancellation::default();
            let review = p.compare_with(&cancel)?;
            let outcome = act_when(
                &cancel,
                |now| now.bytes_done > 0,
                || {
                    let file = fs::OpenOptions::new().write(true).open(p.src("long"));
                    file.and_then(|f| f.set_len((size - (1 << 19)) as u64))
                        .unwrap();
                },
                || p.apply(review),
            )?;
            let left = [("long", "became shorter while Whisk read it")];
            assert_eq!(skips(&outcome), left, "{}", p.name());
            assert_eq!(fs::read(p.dst("long"))?, b"a good copy");
            p.tidy()?;
            assert_eq!(skips(&p.sync()?), []);
            p.settled()?;
        }
    }
    Ok(())
}

#[test]
fn a_cancelled_job_never_starts() -> io::Result<()> {
    everywhere(|p| {
        p.source(&[("file", "data")])?;
        let cancel = Cancellation::default();
        let review = p.compare_with(&cancel)?;
        cancel.cancel();
        let stopped = io::ErrorKind::Interrupted;
        assert_eq!(p.apply(review).unwrap_err().kind(), stopped);
        assert_eq!(p.compare_with(&cancel).err().unwrap().kind(), stopped);
        assert!(!p.dst("file").exists());
        Ok(())
    })
}

/// Progress reaches the end, and never passes it.
#[test]
fn progress_adds_up() -> io::Result<()> {
    everywhere(|p| {
        for i in 0..500 {
            p.source(&[(&format!("{i}"), "contents")])?;
        }
        fs::write(p.src("large"), vec![1; 12 << 20])?;
        let cancel = Cancellation::default();
        let review = p.compare_with(&cancel)?;
        let bytes = review.summary().bytes_to_copy;
        p.apply(review)?;
        let last = cancel.progress();
        assert_eq!((last.items, last.items_done), (501, 501), "{}", p.name());
        assert_eq!((last.bytes, last.bytes_done), (bytes, bytes));
        Ok(())
    })
}
