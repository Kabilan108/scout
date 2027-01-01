mod common;

use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once, OnceLock};

use common::{Window, root};
use rune::{Key, Mods};
use scout_core::desktop::{self, DesktopApps};
use scout_core::launcher::{self, Launch};

static LAUNCHES: Mutex<Vec<Launch>> = Mutex::new(Vec::new());

/// Notes every launch of these tests, and starts only what a test wrote.
fn watch_launches() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        launcher::set_filter(|launch| {
            LAUNCHES.lock().unwrap().push(launch.clone());
            PathBuf::from(&launch.program).starts_with(std::env::temp_dir()) || launch.program == "scout-no-such-program"
        });
    });
}

fn window() -> Window {
    watch_launches();
    let root = root();
    let home = root.path().join("home");
    fs::create_dir(home.join("alpha")).unwrap();
    fs::write(home.join("file2.txt"), "2").unwrap();
    fs::write(home.join("notes.md"), "#").unwrap();
    let mut w = Window::open(root, "home");
    w.rt.window_focus(true);
    w.settle();
    w
}

fn script(w: &Window, name: &str, body: &str) -> String {
    let path = w.path(name);
    fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

fn finished(w: &mut Window, message: &str) {
    w.until(message, |w| w.message() == message);
}

/// What was copied since the last time, in the formats Qt offers.
fn copied(w: &mut Window) -> Option<Vec<u8>> {
    let write = w.rt.take_copy_request()?;
    let offer = write.clipboard_offer().expect("bytes, not text");
    let read = |format| offer.resolve(format).expect("the format");
    assert_eq!(read("text/plain"), read("text/plain;charset=utf-8"));
    Some(read("text/plain"))
}

#[test]
fn actions_run_on_the_selection() {
    let mut w = window();
    let home = w.path("home");
    let odd = home.join("$(touch pwned) 'a' \"b\".txt");
    fs::write(&odd, "").unwrap();
    // Or its row could come in under a click meant for another.
    w.until("the new file shows", |w| w.names().len() == 4);
    let seen = w.path("seen");
    let show = format!("pwd > '{0}'; printf '%s\\n' \"$@\" >> '{0}'\n", seen.display());
    let show = script(&w, "show", &show);
    w.run(&format!("action show Show {show} 'two words'"));
    w.rt.state.marks.add([odd.clone(), home.join("alpha")]);
    w.run("run-action show");
    finished(&mut w, "Show: done");
    let read = || fs::read_to_string(&seen).unwrap_or_default();
    let got = read();
    let mut lines = got.lines();
    assert_eq!(lines.next().map(PathBuf::from), Some(home.canonicalize().unwrap()));
    assert_eq!(lines.next(), Some("two words"));
    let mut rest: Vec<_> = lines.map(PathBuf::from).collect();
    rest.sort();
    assert_eq!(rest, [odd, home.join("alpha")]);
    assert!(!home.join("pwned").exists());

    // The menu's action keeps the file it was opened on, though the row now holds another.
    w.rt.state.marks.clear();
    fs::remove_file(&seen).unwrap();
    let (x, y) = w.row_at("file2.txt");
    w.right_click(x, y);
    fs::rename(home.join("file2.txt"), home.join("zz.txt")).unwrap();
    w.until("the row is gone", |w| !w.names().contains(&"file2.txt".into()));
    w.keys("jjj");
    w.press(Key::Enter, Mods::NONE);
    w.until("it ran", |w| w.rt.state.programs.running.is_empty() && read().ends_with("/file2.txt\n"));

    // --files-only refuses the folder, and --confirm waits for y.
    fs::rename(home.join("zz.txt"), home.join("file2.txt")).unwrap();
    fs::remove_file(&seen).unwrap();
    w.rt.state.marks.add([home.join("alpha")]);
    w.run(&format!("action show Show --files-only --confirm {show}"));
    w.run("run-action show");
    assert_eq!(w.message(), "Show takes files, not folders");
    w.rt.state.marks.clear();
    w.rt.state.marks.add([home.join("file2.txt")]);
    w.run("run-action show");
    assert!(w.shows("card", "Show?") && w.shows("card", "1 item") && w.shows("card", "file2.txt"));
    w.keys("n");
    assert_eq!(w.message(), "Show cancelled");
    assert!(w.rt.state.programs.running.is_empty() && !seen.exists());
    w.run("run-action show");
    w.keys("y");
    w.until("it ran", |w| w.rt.state.programs.running.is_empty() && read().ends_with("/file2.txt\n"));

    w.run("run-action gone");
    assert_eq!(w.message(), "no action named gone");
    w.rt.state.marks.clear();
    w.run("filter nothing-has-this-name");
    w.run("run-action show");
    assert_eq!(w.message(), "nothing selected for Show");
    w.rt.state.in_chooser = true;
    w.run("run-action show");
    assert_eq!(w.message(), "actions don't run in file dialogs");
}

#[test]
fn action_output_is_copied() {
    let mut w = window();
    let link = script(&w, "link", "echo https://example.com/a\n");
    w.run(&format!("action link Link --copy-output {link}"));
    w.run("run-action link");
    finished(&mut w, "Link: link copied");
    assert_eq!(copied(&mut w).unwrap(), b"https://example.com/a");

    // In another window the copy waits until this one is active again.
    w.rt.window_focus(false);
    w.run("run-action link");
    finished(&mut w, "Link: done, copies when you return here");
    assert_eq!(copied(&mut w), None);
    assert!(w.shows("status", "Link: done, copies when you return here"));
    w.rt.check_live_only(false);
    w.rt.window_focus(true);
    w.settle();
    assert!(w.shows("status", "Link: link copied"), "on the screen, not only in mind");
    assert_eq!(copied(&mut w).unwrap(), b"https://example.com/a");

    let two = script(&w, "two", "echo http://a; echo b\n");
    w.run(&format!("action two Two --copy-output {two}"));
    w.run("run-action two");
    finished(&mut w, "Two: output copied");
    assert_eq!(copied(&mut w).unwrap(), b"http://a\nb");
    let quiet = script(&w, "quiet", "exit 0\n");
    w.run(&format!("action quiet Quiet --copy-output {quiet}"));
    w.run("run-action quiet");
    finished(&mut w, "Quiet: done, but it printed nothing to copy");
    let loud = script(&w, "loud", "echo text; head -c 1100000 /dev/zero | tr '\\0' ' '\n");
    w.run(&format!("action loud Loud --copy-output {loud}"));
    w.run("run-action loud");
    finished(&mut w, "Loud: done, but it printed too much to copy");
    assert_eq!(copied(&mut w), None);
}

#[test]
fn running_actions_show_in_the_status_bar() {
    let mut w = window();
    let wait = script(&w, "wait", "while [ ! -e \"$1\" ]; do sleep 0.02; done\n");
    let go = w.path("go");
    w.run(&format!("action a Send {wait} {}", go.display()));
    w.run(&format!("action b Pack {wait} {}", go.display()));
    w.run("run-action a");
    assert!(w.shows("status", "Send…"));
    w.run("run-action b");
    assert!(w.shows("status", "2 actions running…"));
    fs::write(&go, "").unwrap();
    w.until("both end", |w| w.rt.state.programs.running.is_empty());
    w.frame();
    assert!(!w.shows("status", "Send…") && !w.shows("status", "Pack…"));
}

#[test]
fn a_failed_action_shows_why() {
    let mut w = window();
    let card = |w: &Window| w.rt.state.overlays.failure.as_ref().map(|f| (f.title.clone(), f.meta.clone(), f.lines.clone()));
    let fail = script(&w, "fail", "echo unrelated\necho 'no route' >&2\nexit 3\n");
    w.run(&format!("action fail Send {fail}"));
    w.run("run-action fail");
    w.until("the card shows", |w| card(w).is_some());
    assert_eq!(card(&w), Some(("Send failed".into(), "exit 3".into(), vec!["no route".into()])));
    w.press(Key::Escape, Mods::NONE);
    assert_eq!(card(&w), None);
    let quiet = script(&w, "quiet", "echo only this\nkill -KILL $$\n");
    w.run(&format!("action quiet Quiet {quiet}"));
    w.run("run-action quiet");
    w.until("the card shows", |w| card(w).is_some());
    assert_eq!(card(&w), Some(("Quiet failed".into(), "crashed".into(), vec!["only this".into()])));
    w.press(Key::Escape, Mods::NONE);
    w.run("action gone Gone scout-no-such-program");
    w.run("run-action gone");
    w.until("the card shows", |w| card(w).is_some());
    let why = vec!["scout-no-such-program isn't on scout's PATH".into()];
    assert_eq!(card(&w), Some(("Gone failed".into(), "didn't start".into(), why)));
    assert!(w.rt.state.programs.running.is_empty());
}

#[test]
fn an_action_outlives_its_window() {
    let mut w = window();
    let (go, done) = (w.path("go"), w.path("done"));
    let slow = script(&w, "slow", "while [ ! -e \"$1\" ]; do sleep 0.05; done\necho out\necho err >&2\ntouch \"$2\"\n");
    w.run(&format!("action slow Slow --copy-output {slow} {} {}", go.display(), done.display()));
    w.run("run-action slow");
    assert!(w.shows("status", "Slow…"));
    let Window { rt, root, .. } = w;
    drop(rt);
    assert!(!done.exists());
    fs::write(&go, "").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !done.exists() {
        assert!(std::time::Instant::now() < deadline, "the action stopped with its window");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    drop(root);
}

#[test]
fn names_paths_and_the_folder_are_copied_as_text() {
    let mut w = window();
    let odd = PathBuf::from(std::ffi::OsStr::from_bytes(b"caf\xe9"));
    fs::write(w.path("home").join(&odd), "").unwrap();
    w.until("it is listed", |w| w.names().len() == 4);
    w.keys("ggjyp");
    assert_eq!(w.message(), "copied ~/caf\u{fffd}");
    let home = w.path("home").into_os_string().into_encoded_bytes();
    assert_eq!(copied(&mut w).unwrap(), [&home[..], b"/caf\xe9"].concat());
    w.rt.state.marks.add([w.root.path().join("home/file2.txt"), w.root.path().join("home/notes.md")]);
    w.keys("yn");
    assert_eq!(w.message(), "copied file2.txt, notes.md");
    assert_eq!(copied(&mut w).unwrap(), b"file2.txt\nnotes.md");
    w.keys("yp");
    assert_eq!(w.message(), "copied 2 paths");
    assert_eq!(copied(&mut w).unwrap(), [&home[..], b"/file2.txt\n", &home, b"/notes.md"].concat());
    w.keys("yd");
    assert_eq!(w.message(), "copied ~");
    assert_eq!(copied(&mut w).unwrap(), home);
}

#[test]
fn the_debug_report_is_copied() {
    let mut w = window();
    fs::write(w.path("config/scout.conf"), "set nonsense 1\n").unwrap();
    fs::write(w.path("state/scout.log"), "a line of this test's log\n").unwrap();
    w.run("copy-debug-report");
    finished(&mut w, "copied the debug report; paste it into a bug report");
    let text = String::from_utf8(copied(&mut w).unwrap()).unwrap();
    assert!(text.contains("platform: wayland") && text.contains("nonsense"), "{text}");
    assert!(text.contains("a line of this test's log"), "{text}");
    assert!(!text.contains(&w.root.path().join("home").display().to_string()));
}

#[test]
fn terminals_and_windows_open_here() {
    let mut w = window();
    let home = w.path("home");
    let find = |wanted: &dyn Fn(&Launch) -> bool| LAUNCHES.lock().unwrap().iter().find(|l| wanted(l)).cloned();
    let terminal = script(&w, "terminal", "exit 0\n");
    w.keys("T");
    w.until("the terminal starts", |_| find(&|l| l.folder == home).is_some());
    let launch = find(&|l| l.folder == home).unwrap();
    assert_eq!(launch.program, OsString::from(&terminal));
    assert_eq!(launch.arguments, desktop::terminal_folder_args(&terminal, &home));
    w.ctrl('n');
    let here = [home.clone().into_os_string()];
    w.until("the window starts", |_| find(&|l| l.arguments == here).is_some());
    assert_eq!(find(&|l| l.arguments == here).unwrap().program, std::env::args_os().next().unwrap());
}

#[test]
fn a_program_that_cannot_start_says_so() {
    let mut w = window();
    let terminal = script(&w, "terminal", "exit 0\n");
    w.go("home/alpha");
    fs::remove_dir(w.path("home/alpha")).unwrap();
    w.keys("T");
    finished(&mut w, &format!("could not start {terminal}: No such file or directory"));
}

#[test]
fn odd_names_reach_an_action_as_they_are() {
    let mut w = window();
    let home = w.path("home");
    let names: [&[u8]; 3] = [b"-rf", b"two\nlines", b"caf\xe9"];
    let paths = names.map(|name| home.join(std::ffi::OsStr::from_bytes(name)));
    paths.iter().for_each(|path| fs::write(path, "").unwrap());
    let seen = w.path("seen");
    let show = script(&w, "show", &format!("printf '%s\\0' \"$@\" > '{}'\n", seen.display()));
    w.run(&format!("action show Show {show}"));
    w.rt.state.marks.add(paths.clone());
    w.run("run-action show");
    finished(&mut w, "Show: done");
    let seen = fs::read(&seen).unwrap();
    let mut got: Vec<_> = seen.split(|b| *b == 0).filter(|p| !p.is_empty()).collect();
    let mut expected = paths.each_ref().map(|p| p.as_os_str().as_bytes());
    got.sort_unstable();
    expected.sort_unstable();
    assert_eq!(got, expected);
}

#[test]
fn actions_are_replaced_by_name_and_counted_by_run() {
    let mut w = window();
    let (go, wait) = (w.path("go"), script(&w, "wait", "while [ ! -e \"$1\" ]; do sleep 0.02; done\n"));
    w.run("action a Old scout-no-such-program");
    w.run(&format!("action a Send {wait} {}", go.display()));
    w.run(&format!("action b Send --icon {} {wait} {}", w.path("none.svg").display(), go.display()));
    assert_eq!(w.rt.state.actions.len(), 2);
    w.run("run-action a");
    w.run("run-action b");
    assert!(w.shows("status", "2 actions running…"));
    fs::write(&go, "").unwrap();
    finished(&mut w, "Send: done");
    w.until("both end", |w| w.rt.state.programs.running.is_empty());

    // An icon that can't be read takes no room.
    let (x, y) = w.row_at("file2.txt");
    w.right_click(x, y);
    w.until("the icon was looked for", |w| w.rt.state.menu.icons.values().any(Option::is_none));
    w.frame();
    let words = w.texts_in("menu-3").first().unwrap().1[0] - w.rect("menu-3").unwrap()[0];
    assert!(words < 25.0, "{words}");
}

#[test]
fn an_empty_folder_has_no_names_to_copy() {
    let mut w = window();
    w.go("home/alpha");
    w.keys("yp");
    assert_eq!(w.message(), "copied 0 paths");
    w.keys("yn");
    assert_eq!(w.message(), "copied ");
}

#[test]
fn open_and_other_application_keep_to_the_clicked_file() {
    for label in ["Open", "Other Application…"] {
        let mut w = window();
        let folder = w.path("share/applications");
        fs::create_dir_all(&folder).unwrap();
        let app = "[Desktop Entry]\nType=Application\nName=Editor\nExec=scout-test-editor %F\nMimeType=text/plain;\n";
        fs::write(folder.join("editor.desktop"), app).unwrap();
        w.rt.state.apps = Arc::new(OnceLock::from(DesktopApps::load_from(&[w.path("share")], &[], &[])));
        let (x, y) = w.row_at("file2.txt");
        w.right_click(x, y);
        fs::rename(w.path("home/file2.txt"), w.path("elsewhere")).unwrap();
        w.until("the row is gone", |w| !w.names().contains(&"file2.txt".into()));
        if label == "Open" {
            w.keys("j");
            w.press(Key::Enter, Mods::NONE);
        } else {
            w.keys("jj");
            w.keys("l");
            w.keys("k");
            w.press(Key::Enter, Mods::NONE);
            assert!(w.shows("card", "Open file2.txt with"));
            w.press(Key::Enter, Mods::NONE);
        }
        let file = w.path("home/file2.txt").into_os_string();
        let started = |l: &Launch| l.program == "scout-test-editor" && l.arguments == [file.clone()];
        w.until(label, |_| LAUNCHES.lock().unwrap().iter().any(started));
    }
}
