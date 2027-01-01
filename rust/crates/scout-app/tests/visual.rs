mod common;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{Window, root};
use landlock::{ABI, AccessFs, PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus};
use rune::{Key, KeyEvent, Mods};

const CTRL: Mods = Mods { ctrl: true, cmd: true, ..Mods::NONE };
const SHIFT: Mods = Mods { shift: true, ..Mods::NONE };

/// alpha, beta, file2.txt, file10.txt, notes.md
fn tree() -> tempfile::TempDir {
    let root = root();
    let base = root.path().join("tree");
    fs::create_dir_all(base.join("alpha/inner")).unwrap();
    fs::create_dir(base.join("beta")).unwrap();
    for file in ["file10.txt", "file2.txt", "notes.md", ".hidden"] {
        fs::write(base.join(file), "x").unwrap();
    }
    root
}

fn marked(w: &Window) -> Vec<String> {
    w.rt.state.marks.paths().iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect()
}

fn escape(w: &mut Window) {
    w.press(Key::Escape, Mods::NONE);
}

/// The badge as drawn, which must agree with the state.
fn is_visual(w: &Window) -> bool {
    let badge = w.rect("mode").is_some();
    assert_eq!(badge, w.rt.state.is_visual());
    badge
}

#[test]
fn visual_mode_marks_a_range() {
    let mut w = Window::open(tree(), "tree");
    w.keys("vjj");
    assert!(is_visual(&w));
    assert_eq!(marked(&w), ["alpha", "beta", "file2.txt"]);
    w.keys("k");
    assert_eq!(marked(&w), ["alpha", "beta"]);
    escape(&mut w);
    assert!(!is_visual(&w));
    assert_eq!(w.rt.state.marks.len(), 2);
    escape(&mut w);
    assert!(w.rt.state.marks.is_empty());

    // Marks from before stay put while the range grows and shrinks.
    w.keys("G ");
    w.keys("ggvj");
    assert_eq!(marked(&w), ["alpha", "beta", "notes.md"]);
    w.keys("k");
    assert_eq!(marked(&w), ["alpha", "notes.md"]);
    w.click_in("current", "2", Mods::NONE);
    assert_eq!((w.under_cursor(), w.rt.state.marks.len()), ("file2.txt".into(), 4));
    w.keys("V");
    assert!(!is_visual(&w));
    assert_eq!(w.rt.state.marks.len(), 4);
    escape(&mut w);

    // A command on the targets leaves visual mode and acts on the range.
    w.keys("ggjvj");
    w.keys("yy");
    assert!(!is_visual(&w));
    assert_eq!(w.message(), "copied 2 items");
    assert_eq!(w.rt.state.files.register.paths, [w.path("tree/beta"), w.path("tree/file2.txt")]);

    // Leaving the folder ends visual mode and keeps the marks.
    w.keys("ggvj");
    w.keys("l");
    assert_eq!(w.rt.state.current.path, w.path("tree/beta"));
    assert!(!is_visual(&w));
    assert_eq!(w.rt.state.marks.len(), 2);
    w.keys("h");
    escape(&mut w);
    assert!(w.rt.state.marks.is_empty());

    w.keys("gg *");
    assert_eq!(marked(&w), ["beta", "file2.txt", "file10.txt", "notes.md"]);
    escape(&mut w);

    // Switching tabs clears the filter, which must not stretch the range over the rows it hid.
    w.keys("G");
    w.keys("gn");
    filter(&mut w, "l");
    w.keys("ggvj");
    assert_eq!(marked(&w), ["alpha", "file2.txt"]);
    w.click_in("tabs", "tab-1", Mods::NONE);
    assert!(!is_visual(&w));
    assert_eq!(marked(&w), ["alpha", "file2.txt"]);
}

/// Changes the filter under visual mode, which no command does.
fn filter(w: &mut Window, filter: &str) {
    w.rt.update(|s, tx| {
        s.current.set_filter(filter);
        s.rearrange(tx);
    });
    w.settle();
}

#[test]
fn moves_and_commands_typed_in_one_go_mark_what_they_should() {
    let mut w = Window::open(tree(), "tree");
    // No frame between the keys, so the moves are still waiting when the next command comes.
    w.keys("vjjv");
    assert_eq!((is_visual(&w), marked(&w).len()), (false, 3));
    escape(&mut w);
    w.keys("ggjvjj j");
    assert_eq!(marked(&w), ["beta", "file2.txt"], "the space took the last one of the range out again");
    escape(&mut w);
    w.keys("Gvkkgg");
    assert!(is_visual(&w));
    assert_eq!(marked(&w).len(), 5);
}

#[test]
fn clicks_with_ctrl_shift_or_twice_end_visual_mode() {
    let mut w = Window::open(tree(), "tree");
    w.keys("vj");
    w.click_in("current", "3", CTRL);
    assert!(!is_visual(&w));
    assert_eq!((marked(&w), w.under_cursor()), (vec!["alpha".into(), "beta".into(), "file10.txt".into()], "beta".into()));
    escape(&mut w);
    w.keys("v");
    w.click_in("current", "3", SHIFT);
    assert!(!is_visual(&w));
    assert_eq!(marked(&w), ["beta", "file2.txt", "file10.txt"]);
    w.keys("k");
    assert_eq!(marked(&w).len(), 3);
}

#[test]
fn a_right_click_ends_visual_mode_with_the_range_it_had() {
    let mut w = Window::open(tree(), "tree");
    w.keys("vj");
    let [x, y, ..] = w.rect("current").unwrap();
    let row = w.rt.state.look.row_height();
    w.right_click(x + 60.0, y + 3.5 * row);
    assert!(!is_visual(&w));
    assert!(w.rt.state.menu.open.is_some());
    assert_eq!((w.under_cursor(), marked(&w)), ("file10.txt".into(), vec!["alpha".into(), "beta".into()]));
}

#[test]
fn the_range_follows_its_anchor_when_the_rows_change() {
    let mut w = Window::open(tree(), "tree");
    w.keys("jjvj");
    assert_eq!(marked(&w), ["file2.txt", "file10.txt"]);
    fs::create_dir(w.path("tree/aaa")).unwrap();
    w.until("the new folder", |w| w.rt.state.current.len() == 6);
    w.settle();
    assert!(is_visual(&w));
    assert_eq!((marked(&w), w.under_cursor()), (vec!["file2.txt".into(), "file10.txt".into()], "file10.txt".into()));

    // The anchor is gone: the row it was on stands in for it, now the one of `beta`.
    filter(&mut w, "e");
    w.keys("gg");
    fs::remove_file(w.path("tree/file2.txt")).unwrap();
    w.until("the file to go", |w| w.rt.state.current.row_of("file2.txt".as_ref()).is_none());
    w.settle();
    assert_eq!(w.names(), ["beta", "file10.txt", "notes.md"]);
    assert_eq!(marked(&w), ["beta", "file10.txt", "notes.md"]);

    // Nothing left to mark, and then something again.
    filter(&mut w, "zzz");
    assert!(is_visual(&w) && w.rt.state.marks.is_empty());
    filter(&mut w, "");
    assert!(is_visual(&w) && !w.rt.state.marks.is_empty());

    // Sorting is a command.
    w.keys("ss");
    assert!(!is_visual(&w));
}

#[test]
fn searching_moves_the_end_of_the_range() {
    let mut w = Window::open(tree(), "tree");
    w.keys("v/notes");
    assert_eq!((w.under_cursor(), marked(&w).len()), ("notes.md".into(), 5));
    escape(&mut w);
    assert!(is_visual(&w));
    assert_eq!(marked(&w), ["alpha"], "leaving the search takes the range back");
    w.keys("/file");
    w.press(Key::Enter, Mods::NONE);
    assert_eq!(marked(&w), ["alpha", "beta", "file2.txt"]);
    w.keys("n");
    assert!(is_visual(&w));
    assert_eq!(marked(&w).len(), 4);
}

#[test]
fn visual_mode_needs_something_under_the_cursor() {
    let mut w = Window::open(tree(), "tree/beta");
    w.keys("v");
    assert!(!is_visual(&w));
}

const CHILD: &str = "SCOUT_STRESS_CHILD";
const SEEDS: std::ops::RangeInclusive<u64> = 1..=12;

/// Runs in a child that can only change its own temporary folder and start nothing, so that random navigation never
/// acts on anything else. A child and not a thread, because Rune's workers are shared by the whole process.
#[test]
fn visual_mode_survives_random_use() {
    if let Some(own) = std::env::var_os(CHILD) {
        return random_use_in_child(Path::new(&own));
    }
    let own = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "visual_mode_survives_random_use", "--nocapture"])
        .env(CHILD, own.path())
        .env("TMPDIR", own.path())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    text.lines().filter(|l| l.contains("visual-mode checks") || l.contains("skipped")).for_each(|l| println!("{l}"));
    assert!(output.status.success() && (text.contains("visual-mode checks") || text.contains("skipped")), "{text}");
}

fn confine(folder: &Path) -> bool {
    let changes = AccessFs::from_write(ABI::V3);
    let ruleset = Ruleset::default().handle_access(changes | AccessFs::Execute).unwrap().create().unwrap();
    let null = PathBeneath::new(PathFd::new("/dev/null").unwrap(), AccessFs::WriteFile);
    let own = PathBeneath::new(PathFd::new(folder).unwrap(), changes);
    ruleset.add_rule(own).unwrap().add_rule(null).unwrap().restrict_self().unwrap().ruleset == RulesetStatus::FullyEnforced
}

fn random_use_in_child(own: &Path) {
    if !confine(own) {
        return println!("skipped: needs Landlock with the truncate right, Linux 6.2 or later");
    }
    let mut probe = own.as_os_str().to_owned();
    probe.push("-escaped");
    assert!(fs::write(&probe, "").is_err(), "the confinement doesn't work");
    static LAUNCHES: AtomicUsize = AtomicUsize::new(0);
    scout_core::launcher::set_filter(|_| {
        LAUNCHES.fetch_add(1, Ordering::SeqCst);
        false
    });
    std::thread::scope(|scope| {
        let walks: Vec<_> = SEEDS.map(|seed| (seed, scope.spawn(move || random_walk(seed)))).collect();
        let (mut checks, mut listings) = (0, 0);
        for (seed, walk) in walks {
            let walked = walk.join().unwrap_or_else(|_| panic!("seed {seed} failed"));
            checks += walked.0;
            listings += walked.1;
        }
        println!("visual-mode checks: {checks}, changes of the rows: {listings}");
        assert!(checks > 600 && listings > 200, "hardly tested anything");
    });
    assert_eq!(LAUNCHES.load(Ordering::SeqCst), 0);
}

/// xorshift64*
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        ((self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize) % n
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

/// What visual mode started from, to work out the marks it should give.
struct Range {
    before: BTreeSet<PathBuf>,
    anchor: OsString,
    row: usize,
}

fn all_marks(w: &Window) -> BTreeSet<PathBuf> {
    w.rt.state.marks.iter().map(Path::to_owned).collect()
}

fn random_walk(seed: u64) -> (usize, u64) {
    let root = root();
    let base = root.path().join("stress");
    for folder in 0..4 {
        fs::create_dir_all(base.join(format!("dir{folder}"))).unwrap();
        (0..15).for_each(|i| fs::write(base.join(format!("dir{folder}/g{i}")), "").unwrap());
    }
    (0..60).for_each(|i| fs::write(base.join(format!("f{i}.txt")), "").unwrap());
    let mut w = Window::open(root, "stress");
    let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let (mut range, mut checks, mut created): (Option<Range>, usize, usize) = (None, 0, 0);
    let first_version = w.rt.state.current.version;
    for step in 0..400 {
        let before = all_marks(&w);
        let was_visual = w.rt.state.is_visual();
        let was_ready = w.rt.state.current.loaded;
        let mut motion = false;
        match random.below(20) {
            0..8 => {
                motion = true;
                type_keys(&mut w, random.pick(&["j", "k", "G", "gg", "5j", "3k", "12j", "2G"]));
            }
            8 => {
                motion = true;
                let key = if random.below(2) == 0 { 'd' } else { 'u' };
                w.rt.key(KeyEvent { key: Key::Command(key), mods: CTRL });
            }
            9 | 10 if !was_visual => type_keys(&mut w, random.pick(&["v", "V"])),
            11 => {
                let filter = if random.below(2) == 0 { String::new() } else { random.below(10).to_string() };
                w.rt.update(|s, tx| {
                    s.current.set_filter(&filter);
                    if s.current.loaded {
                        s.rearrange(tx);
                    }
                });
            }
            12..15 => change_files(&base, &mut random, &mut created),
            15 => stop_visual(&mut w, &base, &mut random),
            _ => std::thread::sleep(Duration::from_millis(random.below(12) as u64)),
        }
        w.frame();

        let s = &w.rt.state;
        let at = format!("seed {seed}, step {step}");
        assert!(s.current.path.starts_with(&base), "{at}: got out to {}", s.current.path.display());
        assert!(s.tabs.count() >= 1 && s.tabs.active() < s.tabs.count() && s.closing.is_none(), "{at}");
        assert!(s.current.is_empty() || s.current.cursor < s.current.len(), "{at}");
        if !s.is_visual() {
            range = None;
            assert!(was_visual || !motion || !was_ready || all_marks(&w) == before, "{at}: a motion changed the marks");
            continue;
        }
        if !was_visual {
            // Keys that waited for a listing may have changed the marks first.
            range = (was_ready && s.current.loaded).then(|| Range {
                before,
                anchor: s.current.name_at_cursor().unwrap(),
                row: s.current.cursor,
            });
        }
        let Some(range) = range.as_ref().filter(|_| s.current.loaded) else { continue };
        let mut expected = range.before.clone();
        if !s.current.is_empty() {
            let anchor = s.current.row_of(&range.anchor).unwrap_or(range.row.min(s.current.len() - 1));
            let rows = anchor.min(s.current.cursor)..=anchor.max(s.current.cursor);
            expected.extend(rows.map(|row| s.current.entry(row).unwrap().path.clone()));
            assert!(s.marks.contains(&s.current.at_cursor().unwrap().path), "{at}: the cursor's file isn't marked");
        }
        assert_eq!(all_marks(&w), expected, "{at}");
        checks += 1;
    }
    (checks, w.rt.state.current.version - first_version)
}

fn type_keys(w: &mut Window, text: &str) {
    for c in text.chars() {
        w.rt.key(KeyEvent { key: Key::Text(c.into()), mods: Mods::NONE });
    }
}

fn change_files(base: &Path, random: &mut Random, created: &mut usize) {
    let folder = if random.below(2) == 0 { base.to_owned() } else { base.join(format!("dir{}", random.below(4))) };
    if random.below(2) == 0 {
        *created += 1;
        fs::write(folder.join(format!("new{created}")), "").unwrap();
        return;
    }
    let mut files: Vec<PathBuf> = fs::read_dir(&folder).unwrap().map(|e| e.unwrap().path()).filter(|p| !p.is_dir()).collect();
    files.sort();
    if !files.is_empty() {
        fs::remove_file(&files[random.below(files.len())]).unwrap();
    }
}

/// Things that end visual mode, kept rarer so that most steps run inside it.
fn stop_visual(w: &mut Window, base: &Path, random: &mut Random) {
    match random.below(9) {
        0 => type_keys(w, " "),
        1 => {
            // Never above `base`, and never `l` on a file, which would open it. Keys that wait would run elsewhere.
            w.settle();
            let at_base = w.rt.state.current.path == base;
            let on_folder = w.rt.state.current.at_cursor().is_some_and(|e| e.is_dir);
            if on_folder && (random.below(3) > 0 || at_base) {
                type_keys(w, "l");
            } else if !at_base {
                type_keys(w, "h");
            }
        }
        2 => type_keys(w, "H"),
        3 => match (w.rt.state.tabs.count(), random.below(2)) {
            (..4, 0) => w.run_now("new-tab"),
            (2.., 1) if random.below(2) == 0 => w.run_now("close-tab"),
            _ => w.run_now("next-tab"),
        },
        4 => w.run_now(random.pick(&["invert-marks", "unmark-all"])),
        5 => w.rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE }),
        6 => w.run_now("reload"),
        7 => w.run_now("sort reverse"),
        _ => type_keys(w, "V"),
    }
}
