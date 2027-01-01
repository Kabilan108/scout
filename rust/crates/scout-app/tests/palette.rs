mod common;

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::sync::Mutex;

use common::{CTRL, Window, plain, root};
use rune::{Key, Mods};
use scout_app::prompt::Item;
use scout_core::desktop::DesktopApps;
use scout_core::launcher::{Launch, clear_filter, set_filter};
use scout_core::listing::SortKey;

/// alpha (inner/deep.txt), beta, file2.txt, file10.txt and notes.md.
fn tree() -> tempfile::TempDir {
    let root = root();
    let home = root.path().join("home");
    fs::create_dir_all(home.join("alpha/inner")).unwrap();
    fs::create_dir(home.join("beta")).unwrap();
    for name in ["file2.txt", "file10.txt", "notes.md", "alpha/inner/deep.txt"] {
        fs::write(home.join(name), "").unwrap();
    }
    root
}

fn window() -> Window {
    Window::open(tree(), "home")
}

fn items(w: &Window) -> &[Item] {
    w.rt.state.prompt.as_ref().expect("no prompt is open").picker.items()
}

fn first(w: &Window) -> &str {
    &items(w)[0].description
}

fn texts(w: &Window) -> Vec<&str> {
    items(w).iter().map(|i| i.text.as_str()).collect()
}

fn message(w: &Window) -> &str {
    w.rt.state.message.as_ref().map_or("", |m| &m.text)
}

fn clear(w: &mut Window) {
    w.ctrl('u');
}

/// Opens the palette and types.
fn command(w: &mut Window, line: &str) {
    w.ctrl('k');
    w.keys(line);
}

const ENTER: (Key, Mods) = (Key::Enter, Mods::NONE);

#[test]
fn keys_from_the_config_are_marked() {
    let root = tree();
    fs::write(root.path().join("config/scout.conf"), "map zw cd /tmp\n").unwrap();
    let mut w = Window::open(root, "home");
    w.ctrl('k');
    assert!(items(&w).iter().any(|i| i.keys.contains("•zw")));
    let copy = items(&w).iter().find(|i| i.description == "copy").unwrap();
    assert!(copy.keys.contains("yy") && !copy.keys.contains('•'));
    assert!(w.rt.state.prompt.as_ref().unwrap().picker.footer.ends_with("• from scout.conf"));
}

#[test]
fn rows_hold_every_key_and_are_found_by_them() {
    let mut w = window();
    w.rt.update(|s, tx| {
        s.run_line("map <A-q> leave", None, tx);
    });
    w.ctrl('k');
    let row = |name: &str| items(&w).iter().find(|i| i.description == name).cloned();
    let hidden = row("toggle-hidden").unwrap();
    assert!(hidden.keys.contains("zh") && hidden.keys.contains("Ctrl-h"), "{}", hidden.keys);
    let sort = row("sort name").unwrap();
    assert_eq!((sort.text.as_str(), sort.keys.as_str()), ("Sort by name", "sn"));
    assert!(row("command").is_none() && row("help").is_none());
    let names: Vec<String> = texts(&w).iter().map(|t| t.to_lowercase()).collect();
    assert!(names.is_sorted());
    assert_eq!(w.rt.state.prompt.as_ref().unwrap().picker.meta, format!("{} commands", names.len()));
    w.keys("zh");
    assert_eq!(first(&w), "toggle-hidden");
    clear(&mut w);
    w.keys("Alt-q");
    assert_eq!(first(&w), "leave");
    clear(&mut w);
    w.keys("copy path");
    assert_eq!(first(&w), "copy-path");
}

#[test]
fn typed_lines_run_and_rows_that_need_more_ask_for_it() {
    let mut w = window();
    command(&mut w, "sort size");
    w.press(Key::Enter, Mods::NONE);
    assert!(w.rt.state.prompt.is_none());
    assert_eq!(w.rt.state.options.sort, SortKey::Size);
    command(&mut w, "mkdir");
    assert_eq!(first(&w), "mkdir");
    w.press(Key::Enter, Mods::NONE);
    assert_eq!(w.typed(), "mkdir ");
    assert_eq!(w.rt.state.prompt.as_ref().unwrap().picker.meta, "mkdir <name>");
    w.press(Key::Escape, Mods::NONE);
    command(&mut w, "hidd");
    assert_eq!(first(&w), "toggle-hidden");
    w.press(Key::Enter, Mods::NONE);
    assert!(w.rt.state.options.show_hidden);
    // A row the user went to wins over the typed line.
    command(&mut w, "sort n");
    w.press(Key::Down, Mods::NONE);
    w.press(Key::Enter, Mods::NONE);
    assert!(w.rt.state.prompt.is_none());
    assert_eq!(w.rt.state.options.sort, SortKey::Extension);
    let beta = w.path("home/beta");
    w.run(&format!("map gw 'cd {}'", beta.display()));
    w.keys("gw");
    assert_eq!(w.rt.state.current.path, beta);
}

#[test]
fn one_palette_after_another_loses_no_key() {
    let mut w = window();
    let reopen = [(Key::Escape, Mods::NONE), (Key::Command('k'), CTRL), plain('s'), plain('e'), plain('t'), plain(' ')];
    command(&mut w, "x");
    w.burst(&reopen);
    assert_eq!(w.typed(), "set ");
    for (key, mods) in reopen {
        w.rt.key(rune::KeyEvent { key, mods });
        w.frame();
    }
    assert_eq!(w.typed(), "set ");
}

#[test]
fn a_search_without_a_match_runs_nothing() {
    let mut w = window();
    command(&mut w, "qqxqz");
    assert!(items(&w).is_empty());
    assert!(w.shows("card", "No commands match “qqxqz”"));
    w.press(Key::Escape, Mods::NONE);
    command(&mut w, "toggle-hidden xyz");
    assert!(items(&w).is_empty());
    w.press(Key::Enter, Mods::NONE);
    assert!(w.rt.state.prompt.is_none() && !w.rt.state.options.show_hidden);
    assert_eq!(message(&w), "no command matches “toggle-hidden xyz”");
}

#[test]
fn the_old_names_open_the_palette() {
    let mut w = window();
    for name in ["help", "command"] {
        w.rt.update(|s, tx| {
            s.run_line(name, None, tx);
        });
        w.settle();
        assert_eq!(w.rt.state.prompt.as_ref().unwrap().picker.header, "Commands");
        w.press(Key::Escape, Mods::NONE);
    }
}

#[test]
fn options_are_completed() {
    let mut w = window();
    command(&mut w, "set ");
    let all = [
        "hidden",
        "theme",
        "font",
        "font-size",
        "sort",
        "reverse",
        "dirs-first",
        "preview",
        "line-numbers",
        "editor",
        "diagnostics",
    ];
    assert_eq!(texts(&w)[..11], all);
    assert_eq!(items(&w).len(), 16, "and five commands");
    w.keys("the");
    w.press(Key::Tab, Mods::NONE);
    assert_eq!(w.typed(), "set theme");
    w.keys(" ");
    assert_eq!(texts(&w)[..3], ["auto", "dark", "light"]);
    w.keys("li");
    w.press(Key::Enter, Mods::NONE);
    assert_eq!(message(&w), "theme takes auto, dark or light", "a typed line runs as typed");
}

#[test]
fn folders_are_completed_one_after_the_other() {
    let mut w = window();
    fs::create_dir_all(w.path("home/beta/with space/.git")).unwrap();
    command(&mut w, "cd al");
    assert_eq!(texts(&w)[0], "alpha/");
    assert_eq!(items(&w)[0].highlights, [0, 1]);
    // Tab waits for a folder that isn't listed yet, and the keys after it wait too.
    let mut keys = vec![(Key::Tab, Mods::NONE)];
    keys.extend("in".chars().map(plain));
    keys.extend([(Key::Tab, Mods::NONE), ENTER]);
    w.burst(&keys);
    assert_eq!(w.rt.state.current.path, w.path("home/alpha/inner"));
    command(&mut w, "cd ../../beta/w");
    assert_eq!((texts(&w)[0], &items(&w)[0].highlights[..]), ("../../beta/with space/", &[11][..]));
    w.press(Key::Tab, Mods::NONE);
    assert_eq!(w.typed(), "cd '../../beta/with space/'");
    w.keys(" ");
    clear(&mut w);
    w.keys("cd ~/beta/with\\ space/");
    assert_eq!(texts(&w)[0], "cd <path>", "hidden folders stay hidden");
    w.keys(".");
    assert_eq!(texts(&w)[0], "~/beta/with space/.git/");
    clear(&mut w);
    w.keys("cd ~/none/x");
    assert_eq!(texts(&w)[0], "cd <path>");
}

#[test]
fn the_finder_goes_to_what_it_found() {
    let mut w = window();
    w.ctrl('f');
    assert_eq!(items(&w).len(), 7);
    assert!(w.shows("card", "7 of 7 files and folders in ~"));
    w.keys("deep");
    assert_eq!(texts(&w), ["alpha/inner/deep.txt"]);
    w.press(Key::Enter, Mods::NONE);
    assert_eq!((w.rt.state.current.path.clone(), w.under_cursor()), (w.path("home/alpha/inner"), "deep.txt".into()));
    w.keys("H");
    w.ctrl('f');
    w.keys("inner");
    assert_eq!(texts(&w)[0], "alpha/inner/");
    w.press(Key::Enter, Mods::NONE);
    assert_eq!(w.rt.state.current.path, w.path("home/alpha/inner"), "into a folder");
    w.keys("H");
    w.ctrl('f');
    w.keys("zzz");
    assert!(w.shows("card", "Nothing matches “zzz”"));
    w.press(Key::Enter, Mods::NONE);
    assert_eq!((w.rt.state.prompt.is_none(), w.rt.state.current.path.clone()), (true, w.path("home")));
}

#[test]
fn enter_waits_for_the_finder_to_catch_up() {
    let mut w = window();
    let mut keys = vec![(Key::Command('f'), CTRL)];
    keys.extend("notes".chars().map(plain));
    // The walk may not have come to it yet, so only the letters race here.
    w.burst(&keys);
    let mut keys = vec![(Key::Command('u'), CTRL)];
    keys.extend("file10".chars().map(plain));
    keys.extend([ENTER, plain('j')]);
    w.burst(&keys);
    assert_eq!(w.under_cursor(), "notes.md", "file10.txt, then one down");
}

#[test]
fn a_name_that_is_not_utf8_is_found() {
    let root = tree();
    let odd = std::ffi::OsStr::from_bytes(b"odd\xff");
    fs::write(root.path().join("home/alpha").join(odd), "").unwrap();
    let mut w = Window::open(root, "home");
    w.ctrl('f');
    w.keys("odd");
    w.press(Key::Enter, Mods::NONE);
    assert_eq!(w.rt.state.current.at_cursor().unwrap().name, odd);
}

const DOWN: (Key, Mods) = (Key::Down, Mods::NONE);

fn queue(w: &mut Window, keys: &[(Key, Mods)]) {
    for (key, mods) in keys {
        w.rt.key(rune::KeyEvent { key: key.clone(), mods: *mods });
    }
}

fn typing(text: &str) -> Vec<(Key, Mods)> {
    text.chars().map(plain).collect()
}

#[test]
fn a_click_that_closes_a_card_drops_the_keys_that_waited() {
    let mut w = window();
    // Reading the apps takes until the test says so.
    let apps = w.rt.state.apps.clone();
    let (release, held) = std::sync::mpsc::channel::<()>();
    let (started, starts) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        apps.get_or_init(|| {
            started.send(()).unwrap();
            let _released = held.recv();
            DesktopApps::default()
        });
    });
    starts.recv().unwrap();
    queue(&mut w, &[plain('o'), ENTER, plain('x')]);
    w.frame();
    assert!(w.rt.state.prompt.is_some(), "Enter waits for the rows");
    let [x, y, ..] = w.rect("card").unwrap();
    w.click(x - 20.0, y + 60.0);
    assert!(w.rt.state.prompt.is_none());
    w.keys("j");
    assert_eq!((w.rt.state.current.path.clone(), w.under_cursor()), (w.path("home"), "beta".into()));
    drop(release);
    reader.join().unwrap();
}

#[test]
fn leaving_a_folder_that_is_not_listed_frees_the_arrows() {
    let mut w = window();
    w.ctrl('k');
    let mut keys = typing("cd beta/");
    keys.push((Key::Command('u'), CTRL));
    keys.extend(typing("copy"));
    keys.push(DOWN);
    queue(&mut w, &keys);
    // One frame: the listing can't have come back in it.
    w.rt.frame(0.016);
    assert_eq!(w.typed(), "copy");
    assert_eq!(w.rt.state.prompt.as_ref().unwrap().picker.selected_row(), 1);
    // For a command that takes other arguments, too.
    clear(&mut w);
    let mut keys = typing("cd alpha/");
    keys.push((Key::Command('u'), CTRL));
    keys.extend(typing("set "));
    keys.push(DOWN);
    queue(&mut w, &keys);
    w.rt.frame(0.016);
    assert_eq!(w.rt.state.prompt.as_ref().unwrap().picker.selected_row(), 1);
}

#[test]
fn a_command_that_needs_more_asks_for_it() {
    let root = tree();
    fs::create_dir(root.path().join("home/empty")).unwrap();
    let mut w = Window::open(root, "home/empty");
    w.run("mkdir");
    assert_eq!(w.typed(), "mkdir ");
    w.press(Key::Enter, Mods::NONE);
    assert_eq!(w.typed(), "mkdir ", "it asks again");
    w.keys("made");
    w.press(Key::Enter, Mods::NONE);
    assert!(w.path("home/empty/made").is_dir());
    assert_eq!(w.under_cursor(), "made");
}

/// The launcher's filter is one for the whole process.
static LAUNCHES: Mutex<()> = Mutex::new(());

fn with_apps(root: tempfile::TempDir) -> Window {
    let apps = root.path().join("data/applications");
    fs::create_dir_all(&apps).unwrap();
    for (id, name, types) in
        [("a", "Zed", "text/markdown"), ("b", "Writer", "text/markdown;text/plain"), ("c", "Image Viewer", "image/png")]
    {
        let entry = format!("[Desktop Entry]\nType=Application\nName={name}\nExec=true %F\nMimeType={types}\n");
        fs::write(apps.join(format!("{id}.desktop")), entry).unwrap();
    }
    let found = DesktopApps::load_from(&[root.path().join("data")], &[], &[]);
    let w = Window::open(root, "home");
    assert!(w.rt.state.apps.set(found).is_ok());
    w
}

#[test]
fn open_with_puts_the_apps_that_fit_first() {
    let _one_at_a_time = LAUNCHES.lock();
    let launched: &'static Mutex<Vec<Launch>> = Box::leak(Box::default());
    set_filter(|launch| {
        launched.lock().unwrap().push(launch.clone());
        false
    });
    let mut w = with_apps(tree());
    w.keys("Go");
    assert!(w.shows("card", "Open notes.md with") && w.shows("card", "3 apps"));
    let rows: Vec<_> = items(&w).iter().map(|i| (i.text.as_str(), i.description.as_str(), i.hint.as_str())).collect();
    assert_eq!(
        rows,
        [("Zed", "default", "a.desktop"), ("Writer", "recommended", "b.desktop"), ("Image Viewer", "", "c.desktop")]
    );
    w.keys("e");
    assert!(w.shows("card", "3 of 3"));
    assert_eq!(texts(&w)[2], "Image Viewer", "a fitting app stays ahead");
    w.keys("xx");
    assert!(w.shows("card", "No applications match “exx”"));
    w.press(Key::Escape, Mods::NONE);
    // All in one frame, before the apps are read.
    let mut keys: Vec<_> = "owri".chars().map(plain).collect();
    keys.push(ENTER);
    w.burst(&keys);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while message(&w) != "opened with Writer" {
        assert!(std::time::Instant::now() < deadline, "{:?}", message(&w));
        std::thread::sleep(std::time::Duration::from_millis(2));
        w.frame();
    }
    clear_filter();
    let launched = launched.lock().unwrap();
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].arguments, [w.path("home/notes.md")]);
    assert_eq!(launched[0].folder, w.path("home"));
}

/// `cargo test --release -p scout-app --test palette -- --ignored --nocapture typing_over`
#[test]
#[ignore = "measures"]
fn typing_over_300_000_paths() {
    use std::time::{Duration, Instant};
    let root = root();
    for folder in 0..300 {
        let folder = root.path().join(format!("home/project-{}/module_{folder}", folder % 17));
        fs::create_dir_all(&folder).unwrap();
        for file in 0..1000 {
            fs::File::create(folder.join(format!("source_file_{file}.rs"))).unwrap();
        }
    }
    let mut w = Window::open(root, "home");
    let mut slowest = Duration::ZERO;
    // One letter, then frames until its rows are shown, as at a screen's 60 Hz.
    let mut type_letter = |w: &mut Window, key: Key, mods: Mods| {
        let typed = Instant::now();
        w.rt.key(rune::KeyEvent { key, mods });
        loop {
            let frame = Instant::now();
            w.frame();
            slowest = slowest.max(frame.elapsed());
            let query = w.typed().to_owned();
            let picker = &w.rt.state.prompt.as_ref().unwrap().picker;
            if picker.empty.contains(&format!("“{query}”")) || picker.items().iter().any(|i| !i.highlights.is_empty()) {
                let looks_current = picker.items().iter().all(|i| i.highlights.len() == query.chars().count());
                if looks_current {
                    return (typed.elapsed(), picker.header.clone(), picker.meta.clone());
                }
            }
            assert!(typed.elapsed() < Duration::from_secs(20), "{query}: {}", picker.header);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let opened = Instant::now();
    w.rt.key(rune::KeyEvent { key: Key::Command('f'), mods: CTRL });
    w.frame();
    for c in "source29".chars() {
        let (took, header, meta) = type_letter(&mut w, Key::Text(c.to_string()), Mods::NONE);
        println!("{c}: {took:?}, {header} {meta}");
    }
    while !w.rt.state.is_idle() {
        w.frame();
        std::thread::sleep(Duration::from_millis(1));
    }
    println!("walked in {:?}: {}", opened.elapsed(), w.rt.state.prompt.as_ref().unwrap().picker.header);
    clear(&mut w);
    for c in "module_299file".chars() {
        let (took, header, _) = type_letter(&mut w, Key::Text(c.to_string()), Mods::NONE);
        println!("{c}: {took:?}, {header}");
    }
    println!("slowest frame while typing: {slowest:?}");
}
