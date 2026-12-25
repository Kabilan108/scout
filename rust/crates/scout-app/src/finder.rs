//! Matching for `Ctrl-f`, off the UI thread and while the walk goes on. Owner: U1.
//! Qt source: updateFinderList in mainwindow.cpp.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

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

enum News {
    Found(Vec<Found>),
    Walked { truncated: bool },
    Query(String),
}

/// A walk and its matcher. Both stop when it is dropped.
pub struct Finder {
    news: Sender<News>,
    cancel: Cancel,
    query: String,
    /// The query on screen, once there is one.
    shown: Option<String>,
    walking: bool,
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

impl Finder {
    /// `report` runs on another thread, once for the empty query and after every change.
    pub fn start(root: PathBuf, hidden: bool, report: impl Fn(Results) + Send + 'static) -> std::io::Result<Self> {
        let (news, inbox) = mpsc::channel();
        let cancel = Cancel::default();
        let (found, stop) = (news.clone(), cancel.clone());
        std::thread::Builder::new().name("find-match".into()).spawn(move || serve(&inbox, &report))?;
        std::thread::Builder::new().name("find-walk".into()).spawn(move || {
            // A closed channel means the finder is gone, and so is whoever would care.
            let truncated = walk(&root, hidden, LIMIT, &stop, &|batch| drop(found.send(News::Found(batch))));
            drop(found.send(News::Walked { truncated }));
        })?;
        Ok(Self { news, cancel, query: String::new(), shown: None, walking: true })
    }

    pub fn look_for(&mut self, query: &str) {
        if query != self.query {
            query.clone_into(&mut self.query);
            drop(self.news.send(News::Query(self.query.clone())));
        }
    }

    /// Notes what is on screen. True if it shows the same query as before.
    pub fn show(&mut self, results: &Results) -> bool {
        self.walking = results.walking;
        self.shown.replace(results.query.clone()).is_some_and(|before| before == results.query)
    }

    /// The rows on screen are for an older query.
    pub fn is_behind(&self) -> bool {
        self.shown.as_ref() != Some(&self.query)
    }

    pub fn is_done(&self) -> bool {
        !self.walking && !self.is_behind()
    }
}

impl Drop for Finder {
    fn drop(&mut self) {
        self.cancel.cancel();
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
            }
        }
    }

    /// Matches one block. False when there was nothing left to do.
    fn step(&mut self) -> bool {
        if self.query.is_empty() {
            self.next = 0;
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
        if block.is_empty() {
            return false;
        }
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
            walking: !self.walked,
            truncated: self.truncated,
        }
    }
}

fn serve(inbox: &Receiver<News>, report: &dyn Fn(Results)) {
    let mut matching = Matching::default();
    report(matching.results());
    while let Ok(news) = inbox.recv() {
        matching.take(news);
        loop {
            while let Ok(news) = inbox.try_recv() {
                matching.take(news);
            }
            if !matching.step() {
                break;
            }
        }
        report(matching.results());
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
