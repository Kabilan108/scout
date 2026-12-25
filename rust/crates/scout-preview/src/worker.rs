//! Runs decoders on threads of their own, so that whoever waits for one can leave at once.
//!
//! Decoders stop when cancelled as far as they can. Some libraries decode in a single call, and an abandoned
//! one holds its memory until that returns, so every job states what it may need and the total is bounded.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use scout_core::Cancel;

/// How long a cancelled load may take to notice.
pub const POLL: Duration = Duration::from_millis(10);
/// Deeply nested SVGs recurse.
const STACK: usize = 16 * 1024 * 1024;

const MB: u64 = 1024 * 1024;
/// What all jobs may hold together, and the part of it large ones may take, so that small ones never wait for them.
const MOST_HELD: u64 = 1024 * MB;
const MOST_HELD_BY_LARGE: u64 = 768 * MB;
/// Icons, pages, video stills, listings, and photos that are scaled while they are read.
pub const SMALL: u64 = 64 * MB;
/// While a large decode nobody waits for is still running, another one starts only when its file has been
/// selected this long. Holding a key down through photos then leaves one behind instead of a queue.
const SETTLED: Duration = Duration::from_millis(100);

struct Job {
    id: u64,
    cost: u64,
    abandoned: bool,
}

struct Pool {
    next_id: u64,
    jobs: Vec<Job>,
}

static POOL: Mutex<Pool> = Mutex::new(Pool { next_id: 0, jobs: Vec::new() });
static FINISHED: Condvar = Condvar::new();

struct Slot(u64);

impl Slot {
    fn wait(cancel: &Cancel, cost: u64) -> Option<Self> {
        let asked = Instant::now();
        let small = cost <= SMALL;
        let most = if small { MOST_HELD } else { MOST_HELD_BY_LARGE };
        let mut pool = POOL.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if cancel.is_cancelled() {
                return None;
            }
            let held: u64 = pool.jobs.iter().map(|job| job.cost).sum();
            let left_behind = pool.jobs.iter().any(|job| job.abandoned && job.cost > SMALL);
            let settled = small || !left_behind || asked.elapsed() >= SETTLED;
            if pool.jobs.is_empty() || (settled && held + cost <= most) {
                let id = pool.next_id;
                pool.next_id += 1;
                pool.jobs.push(Job { id, cost, abandoned: false });
                return Some(Self(id));
            }
            pool = FINISHED.wait_timeout(pool, POLL).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn abandon(id: u64) {
        let mut pool = POOL.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(job) = pool.jobs.iter_mut().find(|job| job.id == id) {
            job.abandoned = true;
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        POOL.lock().unwrap_or_else(PoisonError::into_inner).jobs.retain(|job| job.id != self.0);
        FINISHED.notify_all();
    }
}

/// Decoders run one after another on the same thread where they can. A held key would otherwise start one for
/// every photo it passes.
mod threads {
    use std::io;
    use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use std::time::Duration;

    use super::STACK;

    type Work = Box<dyn FnOnce() + Send>;

    /// Threads with nothing to do, and how to give them something.
    static IDLE: Mutex<Vec<(u64, Sender<Work>)>> = Mutex::new(Vec::new());
    /// How many of those are kept, and for how long.
    const KEPT: usize = 2;
    const REST: Duration = Duration::from_secs(10);

    fn idle() -> MutexGuard<'static, Vec<(u64, Sender<Work>)>> {
        IDLE.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn run(work: impl FnOnce() + Send + 'static) -> io::Result<()> {
        static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let mut work: Work = Box::new(work);
        loop {
            let Some((_, thread)) = idle().pop() else { break };
            match thread.send(work) {
                Ok(()) => return Ok(()),
                Err(refused) => work = refused.0,
            }
        }
        let number = LAST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (sender, jobs) = channel();
        let thread = std::thread::Builder::new().name("preview-decode".into()).stack_size(STACK);
        thread.spawn(move || serve(number, work, &sender, &jobs)).map(drop)
    }

    fn serve(number: u64, first: Work, sender: &Sender<Work>, jobs: &Receiver<Work>) {
        let mut work = first;
        loop {
            work();
            {
                let mut idle = idle();
                if idle.len() >= KEPT {
                    return;
                }
                idle.push((number, sender.clone()));
            }
            work = match jobs.recv_timeout(REST) {
                Ok(next) => next,
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    let mut idle = idle();
                    if let Some(at) = idle.iter().position(|(other, _)| *other == number) {
                        idle.remove(at);
                        return;
                    }
                    drop(idle);
                    // Someone took it from the list just now, and its job is on the way.
                    let Ok(next) = jobs.recv() else { return };
                    next
                }
            };
        }
    }
}

enum Message<T> {
    Early(T),
    Done(Option<T>),
}

/// Runs `work`, which may use `cost` bytes and hand out early results, given to `early` on this thread.
/// `None` once cancelled. `Some(None)` when `work` failed or panicked, or no thread could start.
pub fn run<T: Send + 'static>(
    cancel: &Cancel,
    cost: u64,
    early: &mut dyn FnMut(T),
    work: impl FnOnce(&mut dyn FnMut(T)) -> Option<T> + Send + 'static,
) -> Option<Option<T>> {
    let slot = Slot::wait(cancel, cost)?;
    let id = slot.0;
    let (sender, receiver) = channel();
    let started = threads::run(move || {
        let _slot = slot;
        // Nobody is listening after a cancel, so a failed send doesn't matter.
        let mut hand_out = |value| drop(sender.send(Message::Early(value)));
        if let Ok(value) = catch_unwind(AssertUnwindSafe(|| work(&mut hand_out))) {
            let _ = sender.send(Message::Done(value));
        }
    });
    if started.is_err() {
        return Some(None);
    }
    loop {
        let message = receiver.recv_timeout(POLL);
        if cancel.is_cancelled() {
            Slot::abandon(id);
            return None;
        }
        match message {
            Ok(Message::Early(value)) => early(value),
            Ok(Message::Done(value)) => return Some(value),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Some(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pool is shared, so these tests take turns.
    static TURN: Mutex<()> = Mutex::new(());

    fn leave_behind(cost: u64, lasting: Duration) {
        let cancel = Cancel::default();
        let stop = cancel.clone();
        let left = run(&cancel, cost, &mut |()| {}, move |_| {
            stop.cancel();
            std::thread::sleep(lasting);
            Some(())
        });
        assert_eq!(left, None);
    }

    #[test]
    fn returns_early_when_cancelled_and_survives_panics() {
        let cancel = Cancel::default();
        let mut early = Vec::new();
        let work = |hand_out: &mut dyn FnMut(i32)| {
            hand_out(1);
            hand_out(2);
            Some(3)
        };
        assert_eq!(run(&cancel, 0, &mut |value| early.push(value), work), Some(Some(3)));
        assert_eq!(early, [1, 2]);
        assert_eq!(run(&cancel, 0, &mut |_: i32| {}, |_| panic!("a decoder bug")), Some(None));

        let started = Instant::now();
        leave_behind(0, Duration::from_secs(2));
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    }

    #[test]
    fn one_decode_after_another_uses_the_same_thread() {
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let threads: std::collections::HashSet<_> = (0..50)
            .map(|_| {
                let thread = run(&Cancel::default(), 0, &mut |_| {}, |_| Some(std::thread::current().id()));
                std::thread::sleep(Duration::from_millis(1));
                thread.unwrap().unwrap()
            })
            .collect();
        // The other tests decode at the same time.
        assert!(threads.len() < 10, "{}", threads.len());
    }

    #[test]
    fn nothing_early_arrives_after_a_cancel() {
        let cancel = Cancel::default();
        let stop = cancel.clone();
        let mut early = 0;
        let result = run(&cancel, 0, &mut |()| early += 1, move |hand_out| {
            stop.cancel();
            hand_out(());
            Some(())
        });
        assert_eq!((result, early), (None, 0));
    }

    #[test]
    fn abandoned_decodes_do_not_hold_up_the_live_one() {
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let slow = Duration::from_secs(3);
        // As when a key is held: each is selected for less than it takes to settle.
        for _ in 0..30 {
            let cancel = Cancel::default();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    run(&cancel, 300 * MB, &mut |()| {}, move |_| {
                        std::thread::sleep(slow);
                        Some(())
                    })
                });
                std::thread::sleep(Duration::from_millis(5));
                cancel.cancel();
            });
        }
        let started = Instant::now();
        assert_eq!(run(&Cancel::default(), SMALL, &mut |_| {}, |_| Some(1)), Some(Some(1)));
        assert!(started.elapsed() < Duration::from_millis(500), "small: {:?}", started.elapsed());
        assert_eq!(run(&Cancel::default(), 300 * MB, &mut |_| {}, |_| Some(2)), Some(Some(2)));
        assert!(started.elapsed() < Duration::from_secs(1), "large: {:?}", started.elapsed());
    }

    #[test]
    fn jobs_wait_when_memory_would_pass_the_limit() {
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        leave_behind(700 * MB, Duration::from_millis(600));
        let started = Instant::now();
        assert_eq!(run(&Cancel::default(), 700 * MB, &mut |_| {}, |_| Some(1)), Some(Some(1)));
        assert!(started.elapsed() > Duration::from_millis(400), "{:?}", started.elapsed());
    }
}
