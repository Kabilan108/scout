//! Lets two tasks run at once. The others wait, and start in the order they were given.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use super::TaskId;
use crate::Cancel;

const AT_ONCE: usize = 2;

static QUEUE: Queue = Queue { state: Mutex::new(State { running: 0, waiting: VecDeque::new() }), changed: Condvar::new() };

struct Queue {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    running: usize,
    waiting: VecDeque<TaskId>,
}

fn state() -> MutexGuard<'static, State> {
    QUEUE.state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A place in the queue, and then permission to run. Dropping it lets the next task start.
pub(super) struct Turn {
    id: TaskId,
    running: bool,
}

impl Turn {
    pub fn queue(id: TaskId) -> Self {
        state().waiting.push_back(id);
        Self { id, running: false }
    }

    /// Returns when it is this task's turn, or when the task is cancelled.
    pub fn wait(&mut self, cancel: &Cancel) {
        let mut state = state();
        while !cancel.is_cancelled() {
            if state.running < AT_ONCE && state.waiting.front() == Some(&self.id) {
                state.waiting.pop_front();
                state.running += 1;
                self.running = true;
                break;
            }
            // Cancelling wakes nobody up.
            let woken = QUEUE.changed.wait_timeout(state, Duration::from_millis(50));
            state = woken.unwrap_or_else(PoisonError::into_inner).0;
        }
        drop(state);
        QUEUE.changed.notify_all();
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut state = state();
        if self.running {
            state.running -= 1;
        } else {
            state.waiting.retain(|id| *id != self.id);
        }
        drop(state);
        QUEUE.changed.notify_all();
    }
}
