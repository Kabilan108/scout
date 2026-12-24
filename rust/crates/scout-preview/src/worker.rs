//! Runs decoders that can't be interrupted, so that whoever waits for one still can be.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

use scout_core::Cancel;

/// How long a cancelled load may take to notice.
pub const POLL: Duration = Duration::from_millis(10);
/// Abandoned decoders finish on their own. This bounds how many hold memory at once.
const MOST_AT_ONCE: usize = 3;
/// Deeply nested SVGs recurse.
const STACK: usize = 16 * 1024 * 1024;

static RUNNING: Mutex<usize> = Mutex::new(0);
static FINISHED: Condvar = Condvar::new();

struct Slot;

impl Slot {
    fn wait(cancel: &Cancel) -> Option<Self> {
        let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        while *running >= MOST_AT_ONCE {
            if cancel.is_cancelled() {
                return None;
            }
            running = FINISHED.wait_timeout(running, POLL).unwrap_or_else(PoisonError::into_inner).0;
        }
        *running += 1;
        Some(Self)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        FINISHED.notify_one();
    }
}

/// `None` once cancelled. `Some(None)` when `work` panicked or no thread could start.
pub fn run<T: Send + 'static>(cancel: &Cancel, work: impl FnOnce() -> T + Send + 'static) -> Option<Option<T>> {
    let slot = Slot::wait(cancel)?;
    let (sender, receiver) = channel();
    let started = std::thread::Builder::new().name("preview-decode".into()).stack_size(STACK).spawn(move || {
        let _slot = slot;
        if let Ok(value) = catch_unwind(AssertUnwindSafe(work)) {
            // Nobody is listening after a cancel.
            let _ = sender.send(value);
        }
    });
    if started.is_err() {
        return Some(None);
    }
    loop {
        if cancel.is_cancelled() {
            return None;
        }
        match receiver.recv_timeout(POLL) {
            Ok(value) => return Some(Some(value)),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Some(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn returns_early_when_cancelled_and_survives_panics() {
        let cancel = Cancel::default();
        assert_eq!(run(&cancel, || 7), Some(Some(7)));
        assert_eq!(run(&cancel, || -> i32 { panic!("a decoder bug") }), Some(None));

        let stop = cancel.clone();
        let started = Instant::now();
        let result = run(&cancel, move || {
            stop.cancel();
            std::thread::sleep(Duration::from_secs(2));
        });
        assert_eq!(result, None);
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    }
}
