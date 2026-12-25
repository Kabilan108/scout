mod common;

use std::cell::{Cell, RefCell};
use std::fs;
use std::rc::Rc;

use common::{Window, root};
use rune::{Key, KeyEvent, Mods, PointerButton};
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

/// Nothing is on its way to another place, size or color.
fn assert_still(w: &Window, what: &str) {
    let moving: Vec<String> = w.rt.elements().into_iter().filter(|e| e.moving).map(|e| e.path).collect();
    assert!(moving.is_empty() && !w.rt.animating(), "{what} animates: {moving:?}");
}

/// Sends a key and draws one frame, which must show the result at once.
fn key_at_once(w: &mut Window, key: Key) {
    w.rt.key(KeyEvent { key: key.clone(), mods: Mods::NONE });
    w.frame();
    assert_still(w, &format!("{key:?}"));
}

/// How often the view was built while `f` ran.
fn rebuilds(w: &mut Window, f: impl FnOnce(&mut Window)) -> u64 {
    w.rt.check_live_only(false);
    let before = w.rt.stats.rebuilds;
    f(w);
    w.rt.stats.rebuilds - before
}

fn click_with(w: &mut Window, button: PointerButton, x: f32, y: f32) {
    w.rt.pointer_move(x, y);
    if button == PointerButton::Secondary {
        w.rt.secondary_down(x, y);
        w.frame();
        w.rt.secondary_up(x, y);
    } else {
        w.rt.button_down(x, y, button);
        w.frame();
        w.rt.button_up(x, y, button);
    }
    w.settle();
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

fn sheet_top(w: &Window) -> f32 {
    w.texts_in("key-map-groups").iter().find(|(text, _)| text == "Move").unwrap().1[1]
}

#[test]
fn the_key_map_scrolls_and_the_list_stays() {
    let mut w = window("");
    w.resize(500.0, 320.0);
    w.run("keymap");
    assert_fits(&w, "key-map");
    let top = sheet_top;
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
    w.wait(1.0);
    assert_eq!(reads.get(), 0, "nothing is read for a closed card");
    w.keys("w");
    let (drawn, read) = (w.rt.stats.rebuilds, reads.get());
    for i in 1..=125 {
        tasks.borrow_mut()[0].fraction = f64::from(i) / 125.0;
        w.rt.update_if(|s, tx| s.tasks_changed(tx));
        w.frame();
        assert_still(&w, "progress");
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
    w.rt.update(|s, tx| s.show_failure("Send failed", "exit 1", output, tx));
    w.settle();
}

#[test]
fn a_failure_shows_until_dismissed() {
    let mut w = window("");
    fail(&mut w, OUTPUT);
    assert_fits(&w, "failure");
    let texts: Vec<String> = w.texts_in("failure").into_iter().map(|(text, _)| text).collect();
    assert_eq!(texts[..8], ["Send failed", "exit 1", "step 2", "step 3", "step 4", "step 5", "step 6", "no route"]);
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

#[test]
fn typing_animates_nothing() {
    let mut w = window("map m down\nmap mm bottom\n");
    // The scroll bars fade in with the window.
    w.wait(1.0);
    assert_still(&w, "an idle window");
    let typed = |c: &str| Key::Text(c.into());
    key_at_once(&mut w, typed("g"));
    key_at_once(&mut w, Key::Escape);
    key_at_once(&mut w, typed("1"));
    key_at_once(&mut w, typed("2"));
    key_at_once(&mut w, typed("g"));
    key_at_once(&mut w, typed("?"));
}

#[test]
fn what_comes_by_itself_animates_nothing() {
    let mut w = window("map m down\nmap mm bottom\n");
    w.wait(1.0);
    for key in ["g", "m"] {
        w.keys(key);
        w.wait(0.2);
        for _ in 0..40 {
            w.frame();
            assert_still(&w, "the which-key card or a binding that waited");
        }
        escape(&mut w);
        w.wait(1.0);
    }
    let (tasks, _) = with_tasks(&mut w, vec![task(1, "Copying", TaskState::Running)]);
    w.keys("w");
    w.wait(1.0);
    tasks.borrow_mut().push(task(2, "Moving", TaskState::Running));
    w.rt.update_if(|s, tx| s.tasks_changed(tx));
    for _ in 0..12 {
        w.frame();
        assert_still(&w, "a card that grows");
    }
    assert!(w.rect("task-2").is_some());
}

#[test]
fn a_binding_that_waited_leaves_the_screen_at_once() {
    let mut w = window("map m down\nmap mm bottom\n");
    // On the last row the cursor can't move, so nothing else would redraw the window.
    w.keys("G");
    w.rt.check_live_only(false);
    w.keys("m");
    w.wait(0.55);
    assert!(w.rect("which-key").is_some() && w.shows("status", "m"));
    w.wait(0.1);
    assert!(w.rect("which-key").is_none() && !w.shows("status", "m"));
}

#[test]
fn another_card_takes_over_from_what_was_waiting() {
    let mut w = window("");
    let (tasks, reads) = with_tasks(&mut w, vec![task(1, "Copying", TaskState::Running)]);
    w.keys("w");
    tasks.borrow_mut()[0].fraction = 0.5;
    w.rt.update(|s, tx| {
        s.tasks_changed(tx);
        s.run_line("keymap", None, tx);
    });
    let read = reads.get();
    w.wait(0.5);
    assert!(w.rect("key-map").is_some() && w.rect("tasks").is_none());
    assert_eq!(reads.get(), read, "the tasks aren't read behind the key map");
}

#[test]
fn a_waiting_binding_does_not_run_behind_a_card() {
    let mut w = window("map m down\nmap mm bottom\n");
    w.keys("m");
    w.run("keymap");
    assert!(!w.rt.state.keys.is_pending());
    w.wait(1.0);
    assert_eq!(w.under_cursor(), "alpha", "a waiting binding doesn't run behind the card");
    assert!(w.rect("which-key").is_none());
}

#[test]
fn focus_redraws_nothing_unless_keys_wait() {
    let mut w = window("");
    assert_eq!(rebuilds(&mut w, |w| w.rt.window_focus(true)), 0);
    let blurred = rebuilds(&mut w, |w| {
        w.rt.window_focus(false);
        w.settle();
    });
    assert_eq!(blurred, 0, "nothing was half typed");
}

#[test]
fn keys_that_change_nothing_redraw_nothing() {
    let mut w = window("");
    with_tasks(&mut w, vec![task(1, "Copying", TaskState::Running), task(2, "Moving", TaskState::Running)]);
    w.keys("w");
    assert_eq!(rebuilds(&mut w, |w| w.keys("kkzy")), 0);
    assert_eq!(rebuilds(&mut w, |w| w.keys("j")), 1);
    assert_eq!(rebuilds(&mut w, |w| w.keys("jj")), 0, "the last task is selected");
}

#[test]
fn scrolling_the_key_map_builds_no_view() {
    let mut w = window("");
    w.run("keymap");
    let start = sheet_top(&w);
    assert_eq!(rebuilds(&mut w, |w| w.keys("jjjkz")), 0, "scrolling needs no new view");
    let row = w.rt.state.look.row_height() + 2.0;
    assert_eq!(start - sheet_top(&w), 2.0 * row);
}

#[test]
fn a_key_that_does_nothing_does_not_hide_what_came_before_it() {
    let mut w = window("");
    w.rt.check_live_only(false);
    // A folder that never answers: after a second, the next key runs together with those that waited.
    w.rt.state.current.loaded = false;
    let press = |w: &mut Window, key: &str| {
        w.rt.key(KeyEvent { key: Key::Text(key.into()), mods: Mods::NONE });
        w.wait(0.1);
    };
    press(&mut w, "w");
    assert!(w.rect("tasks").is_none(), "it waits for the listing");
    w.wait(1.2);
    press(&mut w, "z");
    assert!(w.rect("tasks").is_some());
}

#[test]
fn which_key_does_not_open_when_nothing_can_follow() {
    let mut w = window("map bx top\n");
    w.keys("b");
    w.run("unmap bx");
    w.wait(0.5);
    assert!(w.rect("which-key").is_none());
}

#[test]
fn which_key_goes_when_nothing_can_follow() {
    let mut w = window("map bx top\n");
    w.keys("b");
    w.wait(0.4);
    assert!(w.rect("which-key").is_some());
    w.run("unmap bx");
    assert!(w.rect("which-key").is_none());
}

const BUTTONS: [PointerButton; 4] =
    [PointerButton::Middle, PointerButton::Secondary, PointerButton::Back, PointerButton::Forward];

#[test]
fn any_mouse_button_closes_the_card() {
    let mut w = window("");
    for button in BUTTONS {
        w.keys("w");
        let (x, y) = middle(w.rect("tasks").unwrap());
        click_with(&mut w, button, x, y);
        assert!(w.rect("tasks").is_some(), "{button:?} on the card closed it");
        click_with(&mut w, button, 300.0, 500.0);
        assert!(w.rect("tasks").is_none() && w.rect("scrim").is_none(), "{button:?} beside the card");
    }
}

#[test]
fn any_mouse_button_dismisses_a_failure() {
    let mut w = window("");
    for button in BUTTONS {
        fail(&mut w, OUTPUT);
        let (x, y) = middle(w.rect("failure").unwrap());
        click_with(&mut w, button, x, y);
        assert!(w.rect("failure").is_none(), "{button:?} on the failure");
    }
    assert_eq!(w.under_cursor(), "alpha");
}

#[test]
fn both_cards_know_the_arrows_and_the_page_keys() {
    let mut w = window("");
    with_tasks(&mut w, vec![task(1, "one", TaskState::Running), task(2, "two", TaskState::Running)]);
    for close in [Key::Escape, Key::Text("q".into())] {
        w.keys("w");
        assert!(w.rect("tasks").is_some());
        w.press(close, Mods::NONE);
        assert!(w.rect("tasks").is_none());
    }
    w.keys("w");
    let selected = |w: &Window| w.rt.state.overlays.selected_task();
    for (key, row) in [(Key::Down, 1), (Key::Up, 0), (Key::PageDown, 0), (Key::Down, 1), (Key::PageUp, 1)] {
        w.press(key.clone(), Mods::NONE);
        assert_eq!(selected(&w), row, "{key:?}; pages mean nothing here, as in Qt");
    }
    escape(&mut w);

    w.resize(500.0, 320.0);
    w.run("keymap");
    let start = sheet_top(&w);
    let row = w.rt.state.look.row_height() + 2.0;
    w.press(Key::Down, Mods::NONE);
    assert_eq!(start - sheet_top(&w), row);
    w.press(Key::Up, Mods::NONE);
    assert_eq!(sheet_top(&w), start);
    w.press(Key::PageDown, Mods::NONE);
    let page = start - sheet_top(&w);
    w.press(Key::PageUp, Mods::NONE);
    assert_eq!(sheet_top(&w), start);
    w.press(Key::Command('d'), CTRL);
    assert_eq!(start - sheet_top(&w), page);
    assert_eq!((w.under_cursor(), w.rt.state.current.viewport.offset.get()), ("alpha".into(), 0.0));
}

#[test]
fn tasks_that_do_not_fit_are_left_out() {
    let mut w = window("");
    with_tasks(&mut w, (0..30).map(|i| task(i, "Copying", TaskState::Running)).collect());
    w.resize(500.0, 320.0);
    w.keys("w");
    assert_fits(&w, "tasks");
    let shown = (0..30).filter(|i| w.rect(&format!("task-{i}")).is_some()).count();
    assert!((1..5).contains(&shown), "{shown} tasks shown");
    let [_, y, _, height] = w.rect(&format!("task-{}", shown - 1)).unwrap();
    let hint = w.texts_in("tasks").into_iter().find(|(text, _)| text == "j/k").unwrap().1;
    assert!(y + height <= hint[1], "the last one is clear of the hint");
}

#[test]
fn a_fraction_out_of_range_stays_in_the_bar() {
    let mut w = window("");
    let wild = |id, fraction| TaskRow { fraction, ..task(id, "Copying", TaskState::Running) };
    with_tasks(&mut w, vec![wild(1, 1.7), wild(2, -0.3)]);
    w.keys("w");
    assert!(w.shows("task-1", "100%") && w.shows("task-2", "0%"), "{:?}", w.texts_in("tasks"));
}

#[test]
fn the_key_map_stays_in_place_when_the_window_changes() {
    let mut w = window("");
    w.resize(500.0, 320.0);
    w.run("keymap");
    w.keys(&"j".repeat(150));
    w.resize(1200.0, 700.0);
    assert_fits(&w, "key-map");
    let [_, top, _, height] = w.rect("key-map-groups").unwrap();
    let lowest = w.texts_in("key-map-groups").iter().map(|(_, [_, y, _, h])| y + h).fold(0.0, f32::max);
    assert!(lowest > top && lowest <= top + height, "still at the end, not past it");
    let before = sheet_top(&w);
    w.keys("k");
    assert_eq!(sheet_top(&w) - before, w.rt.state.look.row_height() + 2.0, "and the next key moves from there");
}

#[test]
fn a_family_without_bindings_is_not_listed() {
    let mut w = window("");
    w.run("keymap");
    assert!(w.shows("key-map", " sort"));
    escape(&mut w);
    let sorts: Vec<String> = w.rt.state.keys.bindings().filter(|b| b.keys[0] == "s").map(|b| b.keys.concat()).collect();
    assert!(!sorts.is_empty());
    for keys in sorts {
        w.run(&format!("unmap {keys}"));
    }
    w.run("keymap");
    assert!(!w.shows("key-map", " sort") && w.shows("key-map", " view"));
}

/// The texts and boxes inside a card that can be seen outside it.
fn assert_inside(w: &Window, card: &str, size: (f32, f32)) {
    let elements = w.rt.elements();
    let at = elements.iter().position(|e| e.key.as_deref() == Some(card)).unwrap_or_else(|| panic!("no {card}"));
    let [left, top, width, height] = elements[at].rect;
    let path = format!("{}/", elements[at].path);
    for e in elements.iter().filter(|e| e.path.starts_with(&path)) {
        let [x, y, w, h] = e.visible;
        assert!(e.rect[2] >= 0.0 && e.rect[3] >= 0.0, "{} has a negative size at {size:?}", e.path);
        let inside = x >= left - 0.5 && y >= top - 0.5 && x + w <= left + width + 0.5 && y + h <= top + height + 0.5;
        assert!(w <= 0.0 || h <= 0.0 || inside, "{:?} {} sticks out of {card} at {size:?}", e.text, e.path);
    }
}

const TINY: [(f32, f32); 4] = [(240.0, 200.0), (180.0, 120.0), (130.0, 90.0), (40.0, 40.0)];

#[test]
fn a_tiny_failure_keeps_everything_on_the_card() {
    let mut w = window("");
    fail(&mut w, OUTPUT);
    for size in TINY {
        w.resize(size.0, size.1);
        assert_inside(&w, "failure", size);
    }
}

#[test]
fn a_tiny_key_map_keeps_everything_on_the_card() {
    let mut w = window("map <C-S-PageDown>x top\nmap <C-S-PageDown>y top\n");
    w.run("keymap");
    for size in TINY {
        w.resize(size.0, size.1);
        assert_inside(&w, "key-map", size);
    }
}

#[test]
fn tiny_tasks_keep_everything_on_the_card() {
    let mut w = window("");
    let running = TaskRow { total_bytes: 9, current: "film.mkv".into(), ..task(1, "Copying", TaskState::Running) };
    with_tasks(&mut w, vec![running]);
    w.keys("w");
    for size in TINY {
        w.resize(size.0, size.1);
        assert_inside(&w, "tasks", size);
    }
}

#[test]
fn a_tiny_which_key_keeps_everything_on_the_card() {
    let mut w = window("map b<C-S-PageDown> top\n");
    for size in TINY {
        w.resize(size.0, size.1);
        for typed in ["g", "b", "12345g"] {
            w.keys(typed);
            w.wait(0.4);
            assert_inside(&w, "which-key", size);
            escape(&mut w);
        }
    }
}
