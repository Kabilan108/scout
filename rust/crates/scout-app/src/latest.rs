//! A thread that only ever does the newest of the jobs given to it. Owner: U3.
//!
//! Holding a key down asks for a preview and a description of every row it passes. None of those is worth a thread
//! of its own, and most aren't worth starting.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

type Work<J> = dyn Fn(J) + Send + Sync;

pub struct Latest<J> {
    name: &'static str,
    shared: Arc<Shared<J>>,
}

struct Shared<J> {
    state: Mutex<State<J>>,
    news: Condvar,
    work: Box<Work<J>>,
}

struct State<J> {
    waiting: Option<J>,
    /// The thread that takes the next job. One with an older number ends after what it is doing.
    thread: u64,
    has_thread: bool,
}

impl<J> Shared<J> {
    fn state(&self) -> MutexGuard<'_, State<J>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn serve(&self, thread: u64) {
        loop {
            let mut state = self.state();
            let job = loop {
                if state.thread != thread {
                    return;
                }
                match state.waiting.take() {
                    Some(job) => break job,
                    None => state = self.news.wait(state).unwrap_or_else(PoisonError::into_inner),
                }
            };
            drop(state);
            (self.work)(job);
        }
    }
}

impl<J: Send + 'static> Latest<J> {
    pub fn new(name: &'static str, work: impl Fn(J) + Send + Sync + 'static) -> Self {
        let state = Mutex::new(State { waiting: None, thread: 0, has_thread: false });
        Self { name, shared: Arc::new(Shared { state, news: Condvar::new(), work: Box::new(work) }) }
    }

    /// Does this next, instead of any other job still waiting. Never waits itself.
    pub fn send(&self, job: J) -> std::io::Result<()> {
        let mut state = self.shared.state();
        // Dropped after the lock is let go.
        let _superseded = state.waiting.replace(job);
        let has_thread = state.has_thread;
        drop(state);
        if !has_thread {
            return self.start();
        }
        self.shared.news.notify_all();
        Ok(())
    }

    /// Forgets a job that waits.
    pub fn clear(&self) {
        let _superseded = self.shared.state().waiting.take();
    }

    /// Call when a job should have been taken by now. If it still waits, the one before hangs, as on a dead network
    /// mount, or can't be stopped. Then another thread takes over, and that one ends whenever it can.
    pub fn hurry(&self) -> std::io::Result<()> {
        if self.shared.state().waiting.is_some() { self.start() } else { Ok(()) }
    }

    fn start(&self) -> std::io::Result<()> {
        let mut state = self.shared.state();
        state.thread += 1;
        let (thread, shared) = (state.thread, Arc::clone(&self.shared));
        drop(state);
        let started = std::thread::Builder::new().name(self.name.into()).spawn(move || shared.serve(thread));
        self.shared.state().has_thread = started.is_ok();
        started.map(drop)
    }
}

impl<J> Drop for Latest<J> {
    fn drop(&mut self) {
        let mut state = self.shared.state();
        state.waiting = None;
        state.thread += 1;
        drop(state);
        self.shared.news.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};
    use std::thread::ThreadId;
    use std::time::Duration;

    use super::*;

    const SOON: Duration = Duration::from_secs(10);

    /// Says which job it starts and on which thread, then waits to be let go.
    fn slow() -> (Latest<u32>, Receiver<(u32, ThreadId)>, std::sync::mpsc::Sender<()>) {
        let (started, starts) = channel();
        let (go, gate) = channel();
        let gate = Mutex::new(gate);
        let latest = Latest::new("test-latest", move |job| {
            started.send((job, std::thread::current().id())).unwrap();
            // Fails once the test is over.
            let _ = gate.lock().unwrap().recv();
        });
        (latest, starts, go)
    }

    #[test]
    fn jobs_overtaken_while_one_runs_are_never_started() {
        let (latest, starts, go) = slow();
        latest.send(0).unwrap();
        let (first, thread) = starts.recv_timeout(SOON).unwrap();
        (1..100).for_each(|job| latest.send(job).unwrap());
        go.send(()).unwrap();
        assert_eq!((first, starts.recv_timeout(SOON).unwrap()), (0, (99, thread)));
        latest.send(100).unwrap();
        latest.clear();
        go.send(()).unwrap();
        assert!(starts.recv_timeout(Duration::from_millis(50)).is_err());
    }

    #[test]
    fn a_job_that_hangs_does_not_hold_up_the_next() {
        let (started, starts) = channel();
        let hung = Arc::new(Mutex::new(()));
        let (held, inner) = (hung.lock().unwrap(), Arc::clone(&hung));
        let latest = Latest::new("test-latest", move |job: u32| {
            started.send(job).unwrap();
            if job == 0 {
                drop(inner.lock());
            }
        });
        latest.send(0).unwrap();
        assert_eq!(starts.recv_timeout(SOON), Ok(0));
        latest.hurry().unwrap();
        latest.send(1).unwrap();
        assert!(starts.recv_timeout(Duration::from_millis(50)).is_err());
        latest.hurry().unwrap();
        assert_eq!(starts.recv_timeout(SOON), Ok(1));
        drop(held);
        latest.send(2).unwrap();
        assert_eq!(starts.recv_timeout(SOON), Ok(2));
        assert!(starts.try_recv().is_err(), "the thread that hung takes no more jobs");
    }

    #[test]
    fn dropping_it_ends_the_thread() {
        let (latest, starts, go) = slow();
        latest.send(1).unwrap();
        starts.recv_timeout(SOON).unwrap();
        drop(latest);
        go.send(()).unwrap();
        // The channel closes when the thread lets go of the work.
        assert!(matches!(starts.recv_timeout(SOON), Err(std::sync::mpsc::RecvTimeoutError::Disconnected)));
    }
}
