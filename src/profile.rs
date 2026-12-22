//! Process-wide diagnostics for isolated one-job benchmarks. Run one trial at a
//! time. Timers include waiting; overlapping worker totals can exceed wall time.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

macro_rules! counters {
    ($($key:ident),+ $(,)?) => {
        $(pub(crate) static $key: AtomicU64 = AtomicU64::new(0);)+

        /// Read and reset the process's counters after joining all workers.
        pub fn take() -> serde_json::Value {
            let mut result = serde_json::Value::Object([
                $((stringify!($key).to_owned(), $key.swap(0, Relaxed).into())),+
            ].into_iter().collect());
            result["PEAK_RSS_BYTES"] = peak_rss().into();
            result
        }
    };
}

counters!(
    SETUP_NS,
    PREFLIGHT_NS,
    JOURNAL_NS,
    INSTALL_NS,
    PREPARE_NS,
    VALIDATE_NS,
    SEAL_NS,
    PUBLISH_NS,
    RECONCILE_NS,
    LIST_NS,
    METADATA_NS,
    METADATA_COMPARE_NS,
    METADATA_APPLY_NS,
    WORKER_NS,
    READER_WAIT_NS,
    WORKERS,
    WORKER_ITEMS,
    WORKER_BYTES,
    RPC_NS,
    LOOKUPS,
    OPENS,
    LISTINGS,
    METADATA_READS,
    BATCHES,
    BATCH_ITEMS,
    STAT,
    MISS,
    NEXT,
    HASH,
    DATA,
    LIST,
    META,
    CLONES,
);

// Process lifetime high-water mark, including the disposable fixture.
fn peak_rss() -> Option<u64> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage initializes the whole output on success.
    let usage = unsafe {
        if libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) != 0 {
            return None;
        }
        usage.assume_init()
    };
    let unit = if cfg!(target_os = "linux") { 1024 } else { 1 };
    u64::try_from(usage.ru_maxrss).ok()?.checked_mul(unit)
}

pub(crate) fn worker() -> Timer {
    count(&WORKERS, 1);
    Timer::start(&WORKER_NS)
}

pub(crate) fn count(counter: &AtomicU64, n: usize) {
    counter.fetch_add(n as u64, Relaxed);
}

pub(crate) struct Timer(&'static AtomicU64, Instant);

impl Timer {
    pub(crate) fn start(counter: &'static AtomicU64) -> Self {
        Self(counter, Instant::now())
    }

    pub(crate) fn next(&mut self, counter: &'static AtomicU64) {
        let now = Instant::now();
        self.0.fetch_add((now - self.1).as_nanos() as u64, Relaxed);
        self.0 = counter;
        self.1 = now;
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        self.0
            .fetch_add(self.1.elapsed().as_nanos() as u64, Relaxed);
    }
}
