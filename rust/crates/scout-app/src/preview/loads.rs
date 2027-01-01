//! The previews being loaded: of the file under the cursor, and of files it passed.
//!
//! With `j` held down the cursor is on a file for less time than a photo takes to load. Dropping each load for the next
//! would show nothing until the key goes up. So a load that has begun is finished and shown, and the next to be kept is
//! that of the file the cursor is on by then. Pictures follow each other as fast as they load, a little behind the cursor.
//! The file under the cursor always loads beside those, so it never waits for one that was passed.

use std::io;
use std::path::{Path, PathBuf};

use scout_core::Cancel;
use scout_core::diagnostics::{Timer, Wait};

use super::load::Job;
use crate::diagnostics::preview_of;
use crate::latest::Latest;

/// A passed file that takes longer lets another one load beside it.
const PATIENCE: f64 = 0.3;
/// When both take long, the older one is given up after this. A photo is done by then.
const ENOUGH: f64 = 1.0;
const PASSED: usize = 2;

struct Load {
    id: u64,
    path: PathBuf,
    cancel: Cancel,
    lane: usize,
    since: f64,
    timer: Timer,
    what: Wait,
}

pub struct Loads {
    /// Of the file under the cursor. Newer than all in `passed`.
    wanted: Option<Load>,
    /// Oldest first.
    passed: Vec<Load>,
    /// Each does one thing at a time.
    lanes: [Latest<(u64, Job)>; PASSED + 1],
    last_id: u64,
}

/// Whose preview has arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrived {
    Wanted,
    Passed,
}

impl Loads {
    pub fn new(mut lane: impl FnMut() -> Latest<(u64, Job)>) -> Self {
        Self { wanted: None, passed: Vec::new(), lanes: std::array::from_fn(|_| lane()), last_id: 0 }
    }

    pub fn are_done(&self) -> bool {
        self.wanted.is_none() && self.passed.is_empty()
    }

    pub fn is_wanted(&self, path: &Path) -> bool {
        self.wanted.as_ref().is_some_and(|load| load.path == path)
    }

    pub fn wanted(&self) -> Option<&Path> {
        self.wanted.as_ref().map(|load| load.path.as_path())
    }

    /// Starts a load for the file under the cursor, in place of another for it.
    pub fn start(&mut self, path: PathBuf, now: f64, job: impl FnOnce(Cancel) -> Job) -> io::Result<()> {
        let timer = Timer::start();
        if let Some(other) = self.wanted.take() {
            self.give_up(&other);
        }
        self.last_id += 1;
        let (id, cancel) = (self.last_id, Cancel::default());
        // In turns, since one that was just given up may take a moment to notice.
        let lane = (0..self.lanes.len())
            .map(|i| (id as usize + i) % self.lanes.len())
            .find(|lane| self.passed.iter().all(|load| load.lane != *lane))
            .unwrap_or_default();
        let job = job(cancel.clone());
        let what = preview_of(&job.entry);
        self.lanes[lane].send((id, job))?;
        self.wanted = Some(Load { id, path, cancel, lane, since: now, timer, what });
        Ok(())
    }

    /// The cursor is on another file, or on none. `is_shown`: the pane already has it. True when that file is still
    /// loading from an earlier visit.
    pub fn cursor_moved(&mut self, to: Option<&Path>, is_shown: bool, now: f64) -> bool {
        if to.is_some_and(|path| self.is_wanted(path)) {
            return false;
        }
        if let Some(i) = self.passed.iter().position(|load| Some(load.path.as_path()) == to) {
            let back = self.passed.remove(i);
            self.stop();
            self.wanted = Some(back);
            return true;
        }
        if is_shown || to.is_none() {
            // Whatever still arrives would be older than what the pane has.
            self.stop();
        } else if let Some(left) = self.wanted.take() {
            self.pass(left, now);
        }
        false
    }

    fn pass(&mut self, left: Load, now: f64) {
        let is_full = self.passed.len() == PASSED;
        if self.passed.first().is_some_and(|oldest| now - oldest.since < if is_full { ENOUGH } else { PATIENCE }) {
            return self.give_up(&left);
        }
        if is_full {
            let oldest = self.passed.remove(0);
            self.give_up(&oldest);
        }
        self.passed.push(left);
    }

    /// Something is there to show. `None` for a load that was given up. Older ones are, so that they never replace it.
    pub fn arrived(&mut self, id: u64, last: bool) -> Option<Arrived> {
        if self.wanted.as_ref().is_some_and(|load| load.id == id) {
            self.stop_passed();
            if last {
                self.wanted = None;
            }
            return Some(Arrived::Wanted);
        }
        let i = self.passed.iter().position(|load| load.id == id)?;
        for older in self.passed.drain(..i).collect::<Vec<_>>() {
            self.give_up(&older);
        }
        if last {
            self.passed.remove(0);
        }
        Some(Arrived::Passed)
    }

    /// Counts a load whose last part is there. Call it before [`Loads::arrived`].
    pub fn count(&self, id: u64, worked: bool) {
        if let Some(load) = self.wanted.iter().chain(&self.passed).find(|load| load.id == id) {
            load.timer.done(load.what, worked);
        }
    }

    pub fn stop_passed(&mut self) {
        for load in std::mem::take(&mut self.passed) {
            self.give_up(&load);
        }
    }

    pub fn stop(&mut self) {
        self.stop_passed();
        if let Some(load) = self.wanted.take() {
            self.give_up(&load);
        }
    }

    fn give_up(&self, load: &Load) {
        load.timer.left(load.what);
        load.cancel.cancel();
        self.lanes[load.lane].clear();
    }

    /// Call when a load should have begun by now. See [`Latest::hurry`].
    pub fn hurry(&self) -> io::Result<()> {
        self.lanes.iter().try_for_each(Latest::hurry)
    }
}

#[cfg(test)]
mod tests {
    use scout_core::entry::FileEntry;
    use scout_core::listing::ViewOptions;
    use scout_preview::PreviewOptions;

    use super::*;

    struct Started {
        loads: Loads,
        cancels: Vec<Cancel>,
    }

    impl Started {
        fn new() -> Self {
            Self { loads: Loads::new(|| Latest::new("test-loads", |_| {})), cancels: Vec::new() }
        }

        /// Loads the file with this number, as the pane does when the cursor is on it. They count from 1, as the loads do.
        fn load(&mut self, number: usize, now: f64) {
            assert_eq!(number, self.cancels.len() + 1);
            let options = PreviewOptions { width: 9, height: 9, font: None };
            self.loads
                .start(number.to_string().into(), now, |cancel| {
                    self.cancels.push(cancel.clone());
                    let (sorting, family) = (ViewOptions::default(), rune::tok::Family::SystemMono);
                    Job { entry: FileEntry::default(), page: 1, pages: None, known: None, options, sorting, family, cancel }
                })
                .expect("a thread");
        }

        fn move_to(&mut self, number: usize, now: f64) {
            assert!(!self.loads.cursor_moved(Some(number.to_string().as_ref()), false, now));
        }

        /// The numbers of the loads that go on.
        fn going(&self) -> Vec<usize> {
            (1..).zip(&self.cancels).filter(|(_, cancel)| !cancel.is_cancelled()).map(|(number, _)| number).collect()
        }
    }

    #[test]
    fn a_load_that_was_passed_is_finished_and_later_ones_make_way() {
        let mut s = Started::new();
        s.load(1, 0.0);
        s.move_to(2, 0.03);
        s.load(2, 0.04);
        assert_eq!(s.going(), [1, 2]);
        s.move_to(3, 0.06);
        assert_eq!(s.going(), [1], "one passed load at a time");
        s.load(3, 0.07);
        assert_eq!(s.loads.arrived(1, true), Some(Arrived::Passed));
        // The next to be kept is where the cursor is by now.
        s.move_to(4, 0.1);
        s.load(4, 0.11);
        assert_eq!(s.going(), [1, 3, 4]);
        assert_eq!(s.loads.arrived(3, true), Some(Arrived::Passed));
        assert_eq!(s.loads.arrived(4, true), Some(Arrived::Wanted));
        assert!(s.loads.are_done());
    }

    #[test]
    fn a_slow_load_does_not_hold_up_the_ones_after_it() {
        let mut s = Started::new();
        s.load(1, 0.0);
        s.move_to(2, 0.03);
        s.load(2, PATIENCE);
        s.move_to(3, PATIENCE + 0.01);
        s.load(3, PATIENCE + 0.02);
        assert_eq!(s.going(), [1, 2, 3], "the first took too long, so another is kept as well");
        assert_eq!(s.loads.arrived(2, true), Some(Arrived::Passed));
        assert_eq!(s.going(), [2, 3], "the first would now replace a newer one");
        assert_eq!(s.loads.arrived(1, true), None);

        // Two slow ones are left to finish, but not for ever.
        let mut s = Started::new();
        for number in 1..=9 {
            let now = number as f64 * PATIENCE / 2.0;
            s.load(number, now);
            s.move_to(number + 1, now + 0.01);
            let expected: &[usize] = match number {
                1 | 2 => &[1],
                3..=7 => &[1, 3],
                _ => &[3, 8],
            };
            assert_eq!(s.going(), expected, "after {number}");
        }
    }

    #[test]
    fn the_file_under_the_cursor_ends_what_was_passed() {
        let mut s = Started::new();
        s.load(1, 0.0);
        s.move_to(2, 0.03);
        s.load(2, 0.04);
        // Shown in part, as a PDF's page is before its pages are counted.
        assert_eq!(s.loads.arrived(2, false), Some(Arrived::Wanted));
        assert_eq!(s.going(), [2]);
        assert_eq!(s.loads.arrived(1, true), None);
        assert!(s.loads.is_wanted("2".as_ref()));
        assert_eq!(s.loads.arrived(2, true), Some(Arrived::Wanted));
        assert!(s.loads.are_done());
    }

    #[test]
    fn coming_back_takes_up_the_load_and_drops_the_others() {
        let mut s = Started::new();
        s.load(1, 0.0);
        s.move_to(2, 0.03);
        s.load(2, 0.04);
        assert!(s.loads.cursor_moved(Some("1".as_ref()), false, 0.05));
        assert_eq!((s.going(), s.loads.wanted()), (vec![1], Some("1".as_ref())));
        // Back on a file the pane still shows, or on none.
        for (to, is_shown) in [(Some(Path::new("9")), true), (None, false)] {
            let mut s = Started::new();
            s.load(1, 0.0);
            s.move_to(2, 0.03);
            s.load(2, 0.04);
            assert!(!s.loads.cursor_moved(to, is_shown, 0.05));
            assert!(s.going().is_empty() && s.loads.are_done());
        }
    }

    #[test]
    fn loads_that_go_on_have_a_lane_each() {
        let mut s = Started::new();
        for number in 1..60 {
            let now = number as f64 * PATIENCE / 3.0;
            s.load(number, now);
            s.move_to(number + 1, now + 0.01);
            let mut lanes: Vec<_> = s.loads.passed.iter().map(|load| load.lane).collect();
            lanes.dedup();
            assert_eq!(lanes.len(), s.loads.passed.len());
            assert!(s.going().len() <= PASSED);
        }
    }
}
