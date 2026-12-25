//! Matching for `Ctrl-f`, off the UI thread and while the walk goes on. Owner: U1.
//! Qt source: updateFinderList in mainwindow.cpp.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use scout_core::Cancel;
use scout_core::display_name;
use scout_core::finder::{Found, LIMIT, walk};
use scout_core::fuzzy::fuzzy_match;

/// The best matches shown.
pub const SHOWN: usize = 200;
/// Paths matched before looking whether the query changed.
const BLOCK: usize = 1 << 16;
/// Fewer than this aren't worth another thread.
const SHARE: usize = 1 << 12;
/// Between two reports while the walk goes on.
const REPORT_EVERY: Duration = Duration::from_millis(80);

enum News {
    Found(Vec<Found>),
    Walked {
        truncated: bool,
    },
    Query(String),
    /// The finder is closed. The walk may hold its end of the channel for long after, on a mount that hangs.
    Stop,
}

/// A walk and its matcher. Both stop when it is dropped.
pub struct Finder {
    news: Sender<News>,
    cancel: Cancel,
    query: String,
    shown: Results,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Results {
    pub query: String,
    /// The best first.
    pub rows: Vec<Row>,
    pub matches: usize,
    pub total: usize,
    pub walking: bool,
    /// The walk stopped at its limit.
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Below the root; a folder ends in "/".
    pub text: String,
    pub positions: Vec<usize>,
    /// `text`, as the bytes on disk.
    pub path: OsString,
    pub is_dir: bool,
}

impl Results {
    /// What a finder that was just opened shows.
    pub fn before_the_walk() -> Self {
        Self { walking: true, ..Self::default() }
    }
}

impl Finder {
    /// `report` runs on another thread, whenever there is something new to show.
    pub fn start(root: PathBuf, hidden: bool, report: impl Fn(Results) + Send + 'static) -> std::io::Result<Self> {
        Self::over(move |cancel, batch| walk(&root, hidden, LIMIT, cancel, batch), report)
    }

    fn over(
        walk: impl FnOnce(&Cancel, &dyn Fn(Vec<Found>)) -> bool + Send + 'static,
        report: impl Fn(Results) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (news, inbox) = mpsc::channel();
        let cancel = Cancel::default();
        let (found, stop) = (news.clone(), cancel.clone());
        std::thread::Builder::new().name("find-match".into()).spawn(move || serve(&inbox, REPORT_EVERY, &report))?;
        std::thread::Builder::new().name("find-walk".into()).spawn(move || {
            // A closed channel means the finder is gone, and so is whoever would care.
            let truncated = walk(&stop, &|batch| drop(found.send(News::Found(batch))));
            drop(found.send(News::Walked { truncated }));
        })?;
        Ok(Self { news, cancel, query: String::new(), shown: Results::before_the_walk() })
    }

    pub fn look_for(&mut self, query: &str) {
        if query != self.query {
            query.clone_into(&mut self.query);
            drop(self.news.send(News::Query(self.query.clone())));
        }
    }

    /// Notes what goes on screen next, and says whether it is for the same query as before. `None` if
    /// there is nothing to draw: it is there already, or the query has changed since.
    pub fn show(&mut self, results: &Results) -> Option<bool> {
        if results.query != self.query || *results == self.shown {
            return None;
        }
        let before = std::mem::replace(&mut self.shown, results.clone());
        Some(before.query == self.query)
    }

    /// The rows on screen are for an older query.
    pub fn is_behind(&self) -> bool {
        self.shown.query != self.query
    }

    pub fn is_done(&self) -> bool {
        !self.shown.walking && !self.is_behind()
    }
}

impl Drop for Finder {
    fn drop(&mut self) {
        self.cancel.cancel();
        drop(self.news.send(News::Stop));
    }
}

struct Candidate {
    text: String,
    /// In UTF-16, as Qt counts when it puts the shorter of two equals first.
    length: u32,
    path: OsString,
    is_dir: bool,
}

impl From<Found> for Candidate {
    fn from(found: Found) -> Self {
        let mut path = found.path.into_os_string();
        if found.is_dir {
            path.push("/");
        }
        let text = display_name(&path);
        Self { length: text.encode_utf16().count() as u32, text, path, is_dir: found.is_dir }
    }
}

#[derive(Clone, Copy)]
struct Hit {
    score: i32,
    index: u32,
}

#[derive(Default)]
struct Matching {
    query: String,
    candidates: Vec<Candidate>,
    hits: Vec<Hit>,
    /// Matched an earlier query that this one goes on from, so nothing else can match.
    again: Vec<u32>,
    /// Candidates from here on are still to be matched.
    next: usize,
    /// How many there were when the query came. An answer covers at least these.
    owed: usize,
    walked: bool,
    truncated: bool,
}

impl Matching {
    fn take(&mut self, news: News) {
        match news {
            News::Found(batch) => self.candidates.extend(batch.into_iter().map(Candidate::from)),
            News::Walked { truncated } => (self.walked, self.truncated) = (true, truncated),
            News::Query(query) => {
                let narrower = !self.query.is_empty() && query.starts_with(&self.query);
                if narrower {
                    self.again.extend(self.hits.iter().map(|hit| hit.index));
                } else {
                    self.again.clear();
                    self.next = 0;
                }
                self.hits.clear();
                self.query = query;
                self.owed = self.candidates.len();
            }
            News::Stop => {}
        }
    }

    fn has_work(&self) -> bool {
        !self.query.is_empty() && (!self.again.is_empty() || self.next < self.candidates.len())
    }

    /// Everything there was when the query came is matched, so the best row can be chosen.
    fn is_answer(&self) -> bool {
        self.query.is_empty() || (self.again.is_empty() && self.next >= self.owed)
    }

    /// Matches one block. False when there was nothing left to do.
    fn step(&mut self) -> bool {
        if !self.has_work() {
            return false;
        }
        let block: Vec<u32> = if self.again.is_empty() {
            let end = self.candidates.len().min(self.next + BLOCK);
            let block = self.next as u32..end as u32;
            self.next = end;
            block.collect()
        } else {
            self.again.split_off(self.again.len().saturating_sub(BLOCK))
        };
        let (query, candidates) = (&self.query, &self.candidates);
        let score = |share: &[u32]| -> Vec<Hit> {
            let hit = |&index: &u32| fuzzy_match(query, &candidates[index as usize].text).map(|m| Hit { score: m.score, index });
            share.iter().filter_map(hit).collect()
        };
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
        let share = block.len().div_ceil(threads).max(SHARE);
        let found: Vec<Vec<Hit>> = std::thread::scope(|scope| {
            let mut shares = block.chunks(share);
            let own = shares.next().unwrap_or_default();
            let others: Vec<_> = shares.map(|s| (s, std::thread::Builder::new().spawn_scoped(scope, move || score(s)))).collect();
            let mut found = vec![score(own)];
            // Without a thread, or if it died, this one does its share.
            found.extend(others.into_iter().map(|(s, t)| t.ok().and_then(|t| t.join().ok()).unwrap_or_else(|| score(s))));
            found
        });
        self.hits.extend(found.into_iter().flatten());
        true
    }

    fn results(&mut self) -> Results {
        let row = |index: usize, positions: Vec<usize>| {
            let Candidate { text, path, is_dir, .. } = &self.candidates[index];
            Row { text: text.clone(), positions, path: path.clone(), is_dir: *is_dir }
        };
        let (matches, rows) = if self.query.is_empty() {
            let shown = 0..self.candidates.len().min(SHOWN);
            (self.candidates.len(), shown.map(|i| row(i, Vec::new())).collect())
        } else {
            let rank = |hit: &Hit| (-i64::from(hit.score), self.candidates[hit.index as usize].length, hit.index);
            if self.hits.len() > SHOWN {
                self.hits.select_nth_unstable_by_key(SHOWN, rank);
            }
            let shown = self.hits.len().min(SHOWN);
            self.hits[..shown].sort_unstable_by_key(rank);
            let positions = |i: usize| fuzzy_match(&self.query, &self.candidates[i].text).unwrap_or_default().positions;
            let best = self.hits[..shown].iter().map(|hit| hit.index as usize);
            (self.hits.len(), best.map(|i| row(i, positions(i))).collect())
        };
        Results {
            query: self.query.clone(),
            rows,
            matches,
            total: self.candidates.len(),
            walking: !self.walked || self.has_work(),
            truncated: self.truncated,
        }
    }
}

/// Answers a query as soon as it can, and reports what else is found at most every `every`.
fn serve(inbox: &Receiver<News>, every: Duration, report: &dyn Fn(Results)) {
    let mut matching = Matching::default();
    let mut reported: Option<Instant> = None;
    let (mut changed, mut asked) = (false, false);
    loop {
        let rest = reported.map_or(Duration::ZERO, |at| every.saturating_sub(at.elapsed()));
        let done = matching.walked && !matching.has_work();
        let due = changed && matching.is_answer() && (asked || done || rest.is_zero());
        let news = if matching.has_work() || due {
            inbox.try_recv().ok()
        } else if changed {
            inbox.recv_timeout(rest).ok()
        } else {
            let Ok(news) = inbox.recv() else { return };
            Some(news)
        };
        match news {
            Some(News::Stop) => return,
            Some(news) => {
                asked |= matches!(news, News::Query(_));
                changed = true;
                matching.take(news);
            }
            None if due => {
                report(matching.results());
                reported = Some(Instant::now());
                (changed, asked) = (false, false);
            }
            None => changed |= matching.step(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(paths: &[&str]) -> News {
        News::Found(paths.iter().map(|p| Found { path: p.trim_end_matches('/').into(), is_dir: p.ends_with('/') }).collect())
    }

    fn texts(matching: &mut Matching) -> Vec<String> {
        while matching.step() {}
        matching.results().rows.into_iter().map(|r| r.text).collect()
    }

    #[test]
    fn narrowing_a_query_gives_what_a_fresh_one_does() {
        let paths = ["src/main.rs", "Main.md", "domain/", "a/b/ma/in", "x", "MAIN"];
        let mut typed = Matching::default();
        typed.take(found(&paths[..3]));
        for query in ["m", "ma", "mai"] {
            typed.take(News::Query(query.into()));
            texts(&mut typed);
        }
        // More arrives between two letters, and the last two are typed before any matching.
        typed.take(found(&paths[3..]));
        typed.take(News::Query("main".into()));
        let after = texts(&mut typed);
        let mut fresh = Matching::default();
        fresh.take(found(&paths));
        fresh.take(News::Query("main".into()));
        assert_eq!(after, texts(&mut fresh));
        assert_eq!(after.len(), 5);
        typed.take(News::Query("mainM".into()));
        typed.take(News::Query("M".into()));
        assert_eq!(texts(&mut typed).len(), 2, "a shorter query looks at everything again");
    }

    #[test]
    fn equals_go_by_length_and_then_by_the_walk() {
        let mut matching = Matching::default();
        matching.take(found(&["q/zebra", "zz", "bbbb/x", "aaaa/x", "a/x"]));
        assert_eq!(texts(&mut matching).len(), 5);
        matching.take(News::Query("x".into()));
        assert_eq!(texts(&mut matching), ["a/x", "bbbb/x", "aaaa/x"]);
    }

    /// Reports until the walk is over and everything is matched.
    fn reports(news: Vec<News>, pause: Duration, every: Duration) -> Vec<Results> {
        let (sender, inbox) = mpsc::channel();
        let stop = sender.clone();
        let reports = std::cell::RefCell::new(Vec::new());
        std::thread::scope(|scope| {
            scope.spawn(move || {
                for news in news {
                    sender.send(news).unwrap();
                    std::thread::sleep(pause);
                }
            });
            serve(&inbox, every, &|results| {
                if !results.walking {
                    stop.send(News::Stop).unwrap();
                }
                reports.borrow_mut().push(results);
            });
        });
        reports.into_inner()
    }

    fn many(count: usize) -> News {
        News::Found((0..count).map(|i| Found { path: format!("x{i}").into(), is_dir: false }).collect())
    }

    #[test]
    fn a_long_match_reports_on_the_way() {
        let walked = News::Walked { truncated: false };
        let reports = reports(vec![News::Query("x".into()), many(5 * BLOCK), walked], Duration::ZERO, Duration::ZERO);
        assert!(reports.len() >= 5, "{}", reports.len());
        assert!(reports.iter().rev().skip(1).all(|r| r.walking));
        let last = reports.last().unwrap();
        assert_eq!((last.matches, last.total, last.walking), (5 * BLOCK, 5 * BLOCK, false));
    }

    #[test]
    fn a_fast_walk_reports_now_and_then() {
        let mut news: Vec<News> = (0..50).map(|_| many(10)).collect();
        news.push(News::Walked { truncated: false });
        let reports = reports(news, Duration::from_millis(1), Duration::from_secs(60));
        assert!(reports.len() <= 2, "{}", reports.len());
        assert_eq!(reports.last().unwrap().total, 500);
    }

    #[test]
    fn an_answer_covers_everything_known_when_it_was_asked_for() {
        let news = vec![many(3 * BLOCK), News::Query("x".into()), News::Walked { truncated: false }];
        for report in reports(news, Duration::ZERO, Duration::ZERO).iter().filter(|r| r.query == "x") {
            assert_eq!(report.matches, 3 * BLOCK);
        }
    }

    #[test]
    fn only_news_for_the_query_is_shown() {
        let mut finder = Finder::over(|_, _| false, |_| {}).unwrap();
        assert_eq!(finder.show(&Results::before_the_walk()), None, "it is there already");
        let some = |query: &str| Results { query: query.into(), total: 3, ..Results::default() };
        assert_eq!(finder.show(&some("")), Some(true));
        finder.look_for("ab");
        assert!(finder.is_behind());
        assert_eq!(finder.show(&some("a")), None);
        assert!(finder.is_behind());
        assert_eq!(finder.show(&some("ab")), Some(false));
        assert_eq!(finder.show(&some("ab")), None);
        assert!(finder.is_done());
    }

    #[test]
    fn a_walk_that_hangs_keeps_nothing_else_alive() {
        let (release, hung) = mpsc::channel::<()>();
        let held = std::sync::Arc::new(());
        let reporter = held.clone();
        let walk = move |_: &Cancel, batch: &dyn Fn(Vec<Found>)| {
            batch(vec![Found { path: "a".into(), is_dir: false }]);
            // As a dead mount does, whatever is cancelled.
            hung.recv().is_err()
        };
        let finder = Finder::over(walk, move |_| drop(reporter.clone())).unwrap();
        drop(finder);
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::sync::Arc::strong_count(&held) > 1 {
            assert!(Instant::now() < deadline, "the matcher is still there");
            std::thread::sleep(Duration::from_millis(2));
        }
        drop(release);
    }

    /// `cargo test --release -p scout-app --lib -- --ignored --nocapture matching_speed`
    #[test]
    #[ignore = "measures"]
    fn matching_speed() {
        let mut matching = Matching::default();
        let batch = (0..LIMIT).map(|i| Found {
            path: format!("projects/scout-{}/crates/module_{}/src/file_{i}.rs", i % 97, i % 1013).into(),
            is_dir: false,
        });
        matching.take(News::Found(batch.collect()));
        for query in ["s", "sc", "sco", "scou", "scout", "file_29", "zq", "module_1012/file"] {
            let start = std::time::Instant::now();
            matching.take(News::Query(query.into()));
            let mut blocks = Vec::new();
            loop {
                let block = std::time::Instant::now();
                if !matching.step() {
                    break;
                }
                blocks.push(block.elapsed());
            }
            let results = matching.results();
            let longest = blocks.iter().max().copied().unwrap_or_default();
            println!("{query}: {} of {} in {:?}, longest block {longest:?}", results.matches, results.total, start.elapsed());
        }
    }
}
