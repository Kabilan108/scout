//! A window with no display, on folders of its own.
#![allow(dead_code, reason = "each test file uses a part")]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rune::{Env, Key, KeyEvent, Mods, Runtime};
use scout_app::window::{Places, SIZE, Scout, app};

pub struct Window {
    pub rt: Runtime<Scout>,
    pub root: tempfile::TempDir,
    clock: f64,
}

pub fn root() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    for folder in ["home", "state", "config"] {
        std::fs::create_dir(root.path().join(folder)).unwrap();
    }
    root
}

pub fn places(root: &Path) -> Places {
    Places {
        home: root.join("home"),
        here: root.join("home"),
        downloads: root.join("home/Downloads"),
        config: Some(root.join("config/scout.conf")),
        state: root.join("state/state.json"),
        trash: root.join("Trash"),
        stylix: root.join("config/palette.json"),
    }
}

impl Window {
    /// `start` is relative to the test's root.
    pub fn open(root: tempfile::TempDir, start: &str) -> Self {
        let start = root.path().join(start);
        Self::open_at(root, Some(&start))
    }

    /// Without a path, it restores the saved session.
    pub fn open_at(root: tempfile::TempDir, start: Option<&Path>) -> Self {
        let app = app(places(root.path()), start);
        let rt = app.headless_runtime(SIZE, Env { system_dark: true, scale: 1.0 });
        let mut window = Self { rt, root, clock: 0.0 };
        window.settle();
        window
    }

    pub fn path(&self, below: &str) -> PathBuf {
        self.root.path().join(below)
    }

    pub fn frame(&mut self) {
        self.clock += 0.016;
        self.rt.frame(self.clock);
    }

    /// Draws until every folder is listed.
    pub fn settle(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        self.frame();
        self.frame();
        while !self.rt.state.is_idle() {
            assert!(Instant::now() < deadline, "the window never settled");
            std::thread::sleep(Duration::from_millis(2));
            self.frame();
        }
        self.frame();
    }

    /// Draws until something done in the background shows.
    pub fn wait_for(&mut self, what: &str, there: impl Fn(&Scout) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !there(&self.rt.state) {
            assert!(Instant::now() < deadline, "still waiting for {what}");
            std::thread::sleep(Duration::from_millis(2));
            self.frame();
        }
        self.settle();
    }

    /// Types characters, then settles.
    pub fn keys(&mut self, text: &str) {
        for c in text.chars() {
            self.rt.key(KeyEvent { key: Key::Text(c.into()), mods: Mods::NONE });
        }
        self.settle();
    }

    pub fn press(&mut self, key: Key, mods: Mods) {
        self.rt.key(KeyEvent { key, mods });
        self.settle();
    }

    pub fn under_cursor(&self) -> String {
        self.rt.state.current.at_cursor().map(|e| e.name.to_string_lossy().into_owned()).unwrap_or_default()
    }

    pub fn names(&self) -> Vec<String> {
        self.rt.state.current.rows().map(|e| e.name.to_string_lossy().into_owned()).collect()
    }
}
