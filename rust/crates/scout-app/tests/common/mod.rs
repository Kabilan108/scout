//! A window with no display, on folders of its own.
#![allow(dead_code, reason = "each test file uses a part")]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rune::{Env, Key, KeyEvent, Mods, Runtime};
use scout_app::window::{Places, SIZE, Scout, app};

pub struct Window {
    pub rt: Runtime<Scout>,
    pub root: tempfile::TempDir,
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
        let app = app(places(root.path()), &root.path().join(start));
        let rt = app.headless_runtime(SIZE, Env { system_dark: true, scale: 1.0 });
        let mut window = Self { rt, root };
        window.settle();
        window
    }

    pub fn path(&self, below: &str) -> PathBuf {
        self.root.path().join(below)
    }

    pub fn frame(&mut self) {
        self.rt.frame(0.016);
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

    /// Draws until it is so.
    pub fn wait(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done(self) {
            assert!(Instant::now() < deadline, "never happened: {what}");
            std::thread::sleep(Duration::from_millis(2));
            self.frame();
        }
    }

    /// Goes to a file as the palette's `cd` does.
    pub fn go(&mut self, below: &str) {
        let path = self.path(below);
        self.rt.update(move |s, tx| {
            s.cd(&path, None, true, tx);
        });
        self.settle();
    }

    pub fn command(&mut self, line: &str) {
        self.rt.update(|s, tx| {
            s.run_line(line, None, tx);
        });
        self.settle();
    }

    /// The texts drawn inside the element with this key, top to bottom, and where they are.
    pub fn texts(&self, key: &str) -> Vec<(String, [f32; 4])> {
        let inside = format!("{key}/");
        let elements = self.rt.elements();
        let found = elements.into_iter().filter(|e| e.path.contains(&inside) || e.path.ends_with(key));
        found.filter_map(|e| Some((e.text?, e.rect))).collect()
    }

    pub fn rect(&self, key: &str) -> Option<[f32; 4]> {
        self.rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect)
    }

    pub fn under_cursor(&self) -> String {
        self.rt.state.current.at_cursor().map(|e| e.name.to_string_lossy().into_owned()).unwrap_or_default()
    }

    pub fn names(&self) -> Vec<String> {
        self.rt.state.current.rows().map(|e| e.name.to_string_lossy().into_owned()).collect()
    }
}
