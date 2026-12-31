//! Threads that were told to stop and may still sit in a connect or a name
//! lookup, which nothing can cut short. The interface does not wait for them;
//! they are joined here once they end, and at the latest when the program does.

use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How many may be on their way out at once. Above it the oldest is waited
/// for, so starting and stopping in a loop cannot pile up threads.
const MAX: usize = 32;

static LEAVING: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

/// Takes a thread that was already told to stop.
pub fn later(thread: JoinHandle<()>) {
    let oldest = {
        let mut leaving = LEAVING.lock().unwrap_or_else(|e| e.into_inner());
        leaving.retain(|t| !t.is_finished());
        leaving.push(thread);
        (leaving.len() > MAX).then(|| leaving.remove(0))
    };
    if let Some(t) = oldest {
        let _ = t.join();
    }
}

/// Waits for the threads still leaving, `limit` at most.
pub fn finish(limit: Duration) {
    let end = Instant::now() + limit;
    let leaving = std::mem::take(&mut *LEAVING.lock().unwrap_or_else(|e| e.into_inner()));
    for t in leaving {
        while !t.is_finished() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        if t.is_finished() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    /// One test, since the list is one for the program.
    #[test]
    fn leaving_threads_are_not_waited_for_until_there_are_too_many() {
        let go = Arc::new(AtomicBool::new(false));
        let wait = |go: &Arc<AtomicBool>| {
            let go = go.clone();
            std::thread::spawn(move || {
                while !go.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            })
        };
        let start = Instant::now();
        for _ in 0..MAX {
            later(wait(&go));
        }
        finish_takes_no_longer_than(Duration::from_millis(50));
        assert!(start.elapsed() < Duration::from_secs(1), "nobody waited for them");

        for _ in 0..MAX {
            later(wait(&go));
        }
        let release = go.clone();
        let opener = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            release.store(true, Ordering::SeqCst);
        });
        let start = Instant::now();
        later(wait(&go));
        assert!(
            start.elapsed() >= Duration::from_millis(80),
            "one too many waits for the oldest"
        );
        opener.join().unwrap();
        finish(Duration::from_secs(5));
        assert!(LEAVING.lock().unwrap().is_empty());
    }

    fn finish_takes_no_longer_than(limit: Duration) {
        let start = Instant::now();
        finish(limit);
        assert!(start.elapsed() < limit + Duration::from_millis(500));
    }
}
