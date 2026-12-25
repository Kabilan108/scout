mod common;

use std::cell::{Cell, RefCell};
use std::fs;
use std::rc::Rc;

use common::{Window, root};
use rune::{Key, Mods};
use scout_app::overlays::{TaskHooks, TaskRow};
use scout_core::fileops::{TaskId, TaskState};

const CTRL: Mods = Mods { ctrl: true, cmd: true, ..Mods::NONE };

fn window(config: &str) -> Window {
    let root = root();
    for folder in ["alpha", "beta"] {
        fs::create_dir(root.path().join("home").join(folder)).unwrap();
    }
    for i in 0..40 {
        fs::write(root.path().join(format!("home/file{i:02}")), "").unwrap();
    }
    fs::write(root.path().join("config/scout.conf"), config).unwrap();
    Window::open(root, "home")
}

fn escape(w: &mut Window) {
    w.press(Key::Escape, Mods::NONE);
}

/// Inside the window, clear of the header and the status bar.
fn assert_fits(w: &Window, key: &str) {
    let [x, y, width, height] = w.rect(key).unwrap_or_else(|| panic!("no {key}"));
    let (window, bar) = (w.rt.viewport(), w.rt.state.look.bar_height());
    let fits = x >= 0.0 && x + width <= window.0 && y >= bar && y + height <= window.1 - bar;
    assert!(fits, "{key} at {x},{y} {width}x{height} in {window:?}");
}

fn middle([x, y, width, height]: [f32; 4]) -> (f32, f32) {
    (x + width / 2.0, y + height / 2.0)
}

fn click_row(w: &mut Window, row: usize) {
    let [x, y, ..] = w.rect("current").unwrap();
    let height = w.rt.state.look.row_height();
    w.click(x + 60.0, y + (row as f32 + 0.5) * height);
}

#[test]
fn which_key_skips_counts_and_fits_small_windows() {
    let mut w = window("");
    w.resize(500.0, 300.0);
    w.keys("12");
    assert!(w.rt.state.keys.is_pending());
    w.wait(0.5);
    assert!(w.rect("which-key").is_none(), "a bare count lists nothing");
    escape(&mut w);
    assert!(!w.rt.state.keys.is_pending());

    w.keys("g");
    w.wait(0.4);
    assert_fits(&w, "which-key");
    assert!(w.texts_in("which-key").last().unwrap().0.ends_with(" more"));

    let (x, y) = middle(w.rect("which-key").unwrap());
    w.click(x, y);
    assert!(w.rect("which-key").is_none() && !w.rt.state.keys.is_pending(), "a click drops the half-typed sequence");
    assert_eq!(w.under_cursor(), "alpha", "and doesn't go through the card");
    w.keys("5g");
    w.wait(0.4);
    assert!(w.shows("which-key", "5g") && w.shows("which-key", "go"));
    escape(&mut w);
    assert!(w.rect("which-key").is_none() && !w.rt.state.keys.is_pending());

    w.resize(1200.0, 760.0);
    w.keys("g");
    w.wait(0.4);
    assert_fits(&w, "which-key");
    assert!(!w.texts_in("which-key").iter().any(|(text, _)| text.ends_with(" more")), "everything fits");
    click_row(&mut w, 1);
    assert!(w.rect("which-key").is_none() && !w.rt.state.keys.is_pending());
    assert_eq!(w.under_cursor(), "beta", "the click still selects");
    w.keys("g");
    w.wait(0.4);
    w.rt.window_focus(true);
    w.frame();
    w.rt.window_focus(false);
    w.frame();
    assert!(w.rect("which-key").is_none() && !w.rt.state.keys.is_pending(), "another window took the keys");
}

#[test]
fn which_key_waits_then_follows_the_keys() {
    let mut w = window("map gab bottom\nmap gac top\n");
    w.keys("g");
    w.wait(0.25);
    assert!(w.rect("which-key").is_none(), "too early");
    w.wait(0.15);
    assert!(w.shows("which-key", "+2 more"), "a longer family shows its size");
    w.keys("a");
    assert!(w.shows("which-key", "ga") && w.shows("which-key", "b") && !w.shows("which-key", "+2 more"));
    w.keys("b");
    assert!(w.rect("which-key").is_none());
    assert_eq!(w.under_cursor(), "file39");

    w.keys("gg");
    w.wait(0.5);
    assert!(w.rect("which-key").is_none(), "a finished command leaves nothing behind");
    w.keys("g");
    w.wait(0.4);
    w.keys("?");
    assert!(w.rect("which-key").is_none(), "nor does a sequence that means nothing");
}

#[test]
fn a_binding_that_starts_longer_ones_runs_after_a_pause() {
    let mut w = window("map m down\nmap mm bottom\nmap mxy top\n");
    w.keys("m");
    w.wait(0.5);
    assert_eq!(w.under_cursor(), "alpha");
    assert!(w.rect("which-key").is_some());
    w.wait(0.15);
    assert_eq!(w.under_cursor(), "beta");
    assert!(w.rect("which-key").is_none() && !w.rt.state.keys.is_pending());
    assert!(!w.shows("status", "m"));

    w.keys("mm");
    assert_eq!(w.under_cursor(), "file39", "the longer one doesn't wait");
    w.wait(0.7);
    assert_eq!(w.under_cursor(), "file39");
    w.keys("gg3m");
    w.wait(0.7);
    assert_eq!(w.under_cursor(), "file01", "the count is kept");
    w.keys("m");
    escape(&mut w);
    w.wait(0.7);
    assert_eq!(w.under_cursor(), "file01", "Esc drops it");
}

fn sheet_rows(w: &Window) -> Vec<(String, String)> {
    let groups = &w.rt.state.overlays.sheet.groups;
    groups.iter().flat_map(|g| &g.rows).map(|r| (r.key_labels.join(" "), r.description.clone())).collect()
}

#[test]
fn key_map_sheet_follows_the_bindings() {
    let mut w = window("map <C-y> copy\nunmap yy\nmap <A-q> leave\n");
    w.run("keymap");
    assert_fits(&w, "key-map");
    let titles: Vec<String> = w.rt.state.overlays.sheet.groups.iter().map(|g| g.title.clone()).collect();
    let expected = ["Move", "Go", "Select", "Copy & move", "Remove & undo", "Open & change", "Find", "View", "Tabs"];
    assert_eq!(titles[..9], expected);
    for title in expected {
        assert!(w.shows("key-map", title), "{title} isn't drawn");
    }
    let keys_of = |w: &Window, what: &str| sheet_rows(w).into_iter().find(|r| r.1 == what).unwrap().0;
    let copy = keys_of(&w, "Copy to the clipboard");
    assert!(copy.contains("Ctrl-y") && !copy.contains("yy"), "{copy}");
    assert!(keys_of(&w, "Go to the parent folder").contains("Alt-q"), "a fifth key still shows");
    assert!(w.texts_in("key-map").iter().any(|(text, _)| text.contains("Alt-q")));
    let tabs = |w: &Window| sheet_rows(w).into_iter().filter(|r| r.1.starts_with("Go to tab")).collect::<Vec<_>>();
    assert_eq!(tabs(&w), [("Alt-1…Alt-9".into(), "Go to tab N".into())]);
    escape(&mut w);
    assert!(w.rect("key-map").is_none() && w.rect("scrim").is_none());

    // A remapped tab key breaks the range up rather than hiding behind it.
    w.run("unmap <A-5>");
    w.run("map X tab 5");
    w.run("keymap");
    assert!(tabs(&w).contains(&("X".into(), "Go to tab 5".into())));
    assert!(!tabs(&w).iter().any(|(keys, _)| keys.contains("Alt-5")));
    assert!(w.shows("key-map", "Go to tab 5"));
}

#[test]
fn the_key_map_scrolls_and_the_list_stays() {
    let mut w = window("");
    w.resize(500.0, 320.0);
    w.run("keymap");
    assert_fits(&w, "key-map");
    let top = |w: &Window| w.texts_in("key-map").iter().find(|(text, _)| text == "Move").unwrap().1[1];
    let start = top(&w);
    let row = w.rt.state.look.row_height() + 2.0;
    w.keys("jjj");
    assert_eq!(start - top(&w), 3.0 * row, "three keys in one frame");
    w.keys("kkkkk");
    assert_eq!(top(&w), start);
    w.press(Key::Command('d'), CTRL);
    let page = start - top(&w);
    assert!(page >= row, "a page is {page}");
    w.press(Key::Command('u'), CTRL);
    assert_eq!(top(&w), start);
    w.keys(" ");
    assert_eq!(start - top(&w), page);
    w.keys(&"j".repeat(150));
    let end = top(&w);
    w.keys("k");
    assert_eq!(top(&w) - end, row, "going past the end isn't remembered");

    let (x, y) = middle(w.rect("key-map-groups").unwrap());
    let before = top(&w);
    w.rt.pointer_move(x, y);
    w.rt.wheel(x, y, 60.0);
    w.wait(0.5);
    assert!(top(&w) > before, "the wheel scrolls it: {before} {}", top(&w));
    assert_eq!((w.under_cursor(), w.rt.state.current.viewport.offset.get()), ("alpha".into(), 0.0));
    w.keys("q");
    assert!(w.rect("key-map").is_none());
}

#[test]
fn an_open_card_takes_the_keys_and_the_pointer() {
    let mut w = window("");
    click_row(&mut w, 1);
    assert_eq!(w.under_cursor(), "beta");
    // Typed in one frame: the card has the keys before it is drawn.
    w.keys("wjjG l");
    assert!(w.rect("tasks").is_some());
    assert_eq!((w.under_cursor(), w.rt.state.marks.len()), ("beta".into(), 0));
    w.press(Key::Enter, Mods::NONE);
    w.press(Key::Tab, Mods::NONE);
    assert_eq!(w.rt.state.current.path, w.path("home"));

    let (x, y) = middle(w.rect("tasks").unwrap());
    w.click(x, y);
    assert!(w.rect("tasks").is_some(), "a click on the card stays there");
    w.rt.wheel(20.0, 400.0, -200.0);
    w.rt.wheel(500.0, 600.0, -200.0);
    w.wait(0.5);
    assert_eq!(w.rt.state.current.viewport.offset.get(), 0.0);
    let [x, y, ..] = w.rect("current").unwrap();
    w.click(x + 60.0, y + 5.0);
    assert!(w.rect("tasks").is_none() && w.rect("scrim").is_none(), "a click beside it closes it");
    assert_eq!(w.under_cursor(), "beta", "and does nothing else");
    w.keys("j");
    assert_eq!(w.under_cursor(), "file00");
}

fn task(id: u64, title: &str, state: TaskState) -> TaskRow {
    TaskRow {
        id: TaskId(id),
        title: title.into(),
        state,
        fraction: 0.0,
        done_bytes: 0,
        total_bytes: 0,
        current: String::new(),
        errors: Vec::new(),
    }
}

type Shared = Rc<RefCell<Vec<TaskRow>>>;

/// Made-up tasks. Also counts how often they were read.
fn with_tasks(w: &mut Window, tasks: Vec<TaskRow>) -> (Shared, Rc<Cell<usize>>) {
    let shared = Rc::new(RefCell::new(tasks));
    let reads = Rc::new(Cell::new(0));
    let (listed, cancelled, cleared, count) = (shared.clone(), shared.clone(), shared.clone(), reads.clone());
    w.rt.state.overlays.task_hooks = TaskHooks {
        list: Rc::new(move |_| {
            count.set(count.get() + 1);
            listed.borrow().clone()
        }),
        cancel: Rc::new(move |_, id, _| {
            cancelled.borrow_mut().iter_mut().filter(|t| t.id == id).for_each(|t| t.state = TaskState::Cancelled);
        }),
        clear_finished: Rc::new(move |_, _| cleared.borrow_mut().retain(|t| t.state == TaskState::Running)),
    };
    (shared, reads)
}

#[test]
fn tasks_show_their_state_and_take_commands() {
    let mut w = window("");
    w.keys("w");
    assert!(w.shows("tasks", "No tasks") && w.shows("tasks", "Copies, moves and deletes show their progress here"));
    w.keys("w");
    assert!(w.rect("tasks").is_none(), "w closes it too");

    let copying = TaskRow {
        fraction: 0.424,
        done_bytes: 1536,
        total_bytes: 4096,
        current: "film.mkv".into(),
        ..task(1, "Copying 2 items to beta", TaskState::Running)
    };
    let failed = TaskRow {
        errors: vec!["a: Permission denied".into(), "b: Permission denied".into()],
        ..task(3, "Deleting 2 items", TaskState::Failed)
    };
    let tasks = vec![copying, task(2, "Moving one", TaskState::Running), failed, task(4, "Trashing one", TaskState::Done)];
    with_tasks(&mut w, tasks);
    w.keys("w");
    assert_fits(&w, "tasks");
    for words in ["2 running", "42%", "1.5 K of 4.0 K  film.mkv", "2 errors", "a: Permission denied", "done"] {
        assert!(w.shows("tasks", words), "no {words:?} in {:?}", w.texts_in("tasks"));
    }
    w.keys("kjx");
    assert!(w.shows("task-2", "cancelled") && w.shows("tasks", "1 running"));
    w.keys("c");
    assert!(w.rect("task-1").is_some());
    assert!(["task-2", "task-3", "task-4"].iter().all(|key| w.rect(key).is_none()));
    w.keys("x");
    assert!(w.shows("task-1", "cancelled"), "the selection is on what is left");

    w.resize(500.0, 320.0);
    assert_fits(&w, "tasks");
}

#[test]
fn progress_redraws_ten_times_a_second_at_most() {
    let mut w = window("");
    let (tasks, reads) = with_tasks(&mut w, vec![task(1, "Copying", TaskState::Running)]);
    w.rt.check_live_only(false);
    w.rt.update_if(|s, tx| s.tasks_changed(tx));
    w.wait(0.5);
    assert_eq!(reads.get(), 0, "nothing is read for a closed card");
    w.keys("w");
    let (drawn, read) = (w.rt.stats.rebuilds, reads.get());
    for i in 1..=125 {
        tasks.borrow_mut()[0].fraction = f64::from(i) / 125.0;
        w.rt.update_if(|s, tx| s.tasks_changed(tx));
        w.frame();
    }
    let redraws = w.rt.stats.rebuilds - drawn;
    assert!((10..=21).contains(&redraws), "{redraws} redraws in two seconds");
    w.wait(0.2);
    assert!(w.shows("tasks", "100%"), "the last change is drawn");
    assert!(reads.get() - read <= 22);

    let (drawn, read) = (w.rt.stats.rebuilds, reads.get());
    w.rt.update_if(|s, tx| s.tasks_changed(tx));
    w.wait(2.0);
    assert_eq!(w.rt.stats.rebuilds, drawn, "no change, no redraw");
    assert_eq!(reads.get(), read + 1, "and nothing is polled");
}

const OUTPUT: &[u8] = b"unrelated\nstep 1\nstep 2\nstep 3\nstep 4\nstep 5\nstep 6\n\x1b[31mno route\x1b[0m\n";

fn fail(w: &mut Window, output: &[u8]) {
    w.rt.update(|s, tx| s.show_failure("Send failed", "exit code 3", output, tx));
    w.settle();
}

#[test]
fn a_failure_shows_until_dismissed() {
    let mut w = window("");
    fail(&mut w, OUTPUT);
    assert_fits(&w, "failure");
    let texts: Vec<String> = w.texts_in("failure").into_iter().map(|(text, _)| text).collect();
    assert_eq!(texts[..8], ["Send failed", "exit code 3", "step 2", "step 3", "step 4", "step 5", "step 6", "no route"]);
    w.keys("j ");
    assert!(w.rect("failure").is_some(), "the keys still move the cursor");
    assert_eq!(w.rt.state.marks.len(), 1);
    escape(&mut w);
    assert!(w.rect("failure").is_none());
    assert_eq!(w.rt.state.marks.len(), 1, "Esc closes the card before it touches the marks");

    fail(&mut w, OUTPUT);
    let under = w.under_cursor();
    let (x, y) = middle(w.rect("failure").unwrap());
    w.click(x, y);
    assert!(w.rect("failure").is_none());
    assert_eq!(w.under_cursor(), under);
}

#[test]
fn long_failures_wrap_and_keep_their_end() {
    let mut w = window("");
    fail(&mut w, format!("{} permission denied", "x".repeat(500)).as_bytes());
    let lines = w.texts_in("failure");
    assert!(lines.len() > 6);
    let [left, _, width, _] = w.rect("failure").unwrap();
    for (text, [x, _, w, _]) in &lines {
        assert!(*x >= left + 14.0 && x + w <= left + width - 14.0, "{text:?} sticks out");
    }
    w.resize(500.0, 200.0);
    assert_fits(&w, "failure");
    assert!(w.texts_in("failure").iter().any(|(text, _)| text.ends_with("permission denied")));
    w.resize(240.0, 200.0);
    assert_fits(&w, "failure");
}
