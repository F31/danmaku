//! Small shared runtime helpers for connectors (stop-aware sleeping).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Sleep for `dur`, returning `true` if `stop` was set (checked every 100 ms).
pub fn wait_or_stop(stop: &AtomicBool, dur: Duration) -> bool {
    let end = Instant::now() + dur;
    while Instant::now() < end {
        if stop.load(Ordering::SeqCst) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.load(Ordering::SeqCst)
}

/// Sleep for `secs` (clamped at 0), returning `true` if stopped.
pub fn wait_or_stop_secs(stop: &AtomicBool, secs: f64) -> bool {
    wait_or_stop(stop, Duration::from_secs_f64(secs.max(0.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_when_stop_already_set() {
        let stop = AtomicBool::new(true);
        assert!(wait_or_stop(&stop, Duration::from_secs(5)));
    }

    #[test]
    fn secs_clamped() {
        let stop = AtomicBool::new(false);
        assert!(!wait_or_stop_secs(&stop, -1.0));
    }
}
