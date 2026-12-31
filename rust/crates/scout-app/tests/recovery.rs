//! What the card says about files that a failed bulk rename couldn't put back. Alone here, as a process has one log.

mod common;

use std::fs;

use common::{Window, root};
use rune::{Key, Mods};
use scout_core::logging;

/// What the card has: its title, what is right of it, and the lines.
fn card(w: &Window) -> Vec<String> {
    w.texts_in("failure").into_iter().map(|(text, _)| text).collect()
}

fn fail(w: &mut Window, stranded: &[String]) {
    let problems = [&["last → fail: Permission denied".to_owned()], stranded].concat();
    w.rt.update(|s, tx| assert!(!s.renamed(&[], &problems, false, tx)));
    w.settle();
}

/// In a window that is too low for the list.
fn shows_all_by_scrolling(w: &mut Window) {
    let height = w.rt.viewport().1;
    w.resize(1280.0, 220.0);
    assert_eq!(card(w)[1], "9 files, scroll to see all");
    let [_, top, _, card_height] = w.rect("failure").unwrap();
    let seen = |w: &Window, words: &str| {
        let texts = w.texts_in("failure");
        let (_, [_, y, _, h]) = texts.iter().find(|(text, _)| text.contains(words)).unwrap();
        *y >= top && y + h <= top + card_height
    };
    assert!(seen(w, "/m/f1 ") && !seen(w, "/m/f9 "));
    let [x, y, width, _] = w.rect("failure-list").unwrap();
    w.rt.pointer_move(x + width / 2.0, y + 5.0);
    w.rt.wheel(x + width / 2.0, y + 5.0, -2000.0);
    w.wait(0.5);
    assert!(seen(w, "/m/f9 ") && !seen(w, "/m/f1 "));
    assert!(w.rect("failure").is_some(), "the wheel doesn't close it");
    w.resize(1280.0, height);
}

#[test]
fn a_failed_rollback_shows_the_start_of_its_list_and_logs_all_of_it() {
    let mut w = Window::open(root(), "home");
    // Short enough for one row each.
    let stranded: Vec<String> = (1..=9).map(|i| format!("recovery needed: /m/f{i} is now at /m/g{i}")).collect();
    // Without a log, the card is the only place, so it has them all.
    fail(&mut w, &stranded);
    assert_eq!(card(&w)[..2], ["rename failed: last → fail: Permission denied", "9 files"]);
    assert_eq!(card(&w)[2..11], stranded);
    shows_all_by_scrolling(&mut w);

    // The same where the disk of the log is full.
    let full = w.path("state/full.log");
    std::os::unix::fs::symlink("/dev/full", &full).unwrap();
    logging::open(&full, logging::MAX_BYTES).unwrap();
    fail(&mut w, &stranded);
    assert_eq!((card(&w)[1].as_str(), &card(&w)[2..11]), ("9 files", &stranded[..]));
    shows_all_by_scrolling(&mut w);
    logging::close();

    let log = w.path("state/scout.log");
    logging::open(&log, logging::MAX_BYTES).unwrap();
    fail(&mut w, &stranded);
    assert_eq!(card(&w)[1], "9 files, all listed in scout.log");
    assert_eq!(card(&w)[2..8], stranded[..6]);
    let logged = fs::read_to_string(&log).unwrap();
    assert!(stranded.iter().all(|line| logged.contains(line)), "{logged}");

    // Two lines fit, until the card is too short for them. Then the first ones stay.
    fail(&mut w, &stranded[..2]);
    assert_eq!(card(&w)[1..4], [&["2 files".to_owned()], &stranded[..2]].concat());
    let height = w.rt.viewport().1;
    let short = (10..=height as u16).rev().step_by(10).map(f32::from).find(|&height| {
        w.resize(1280.0, height);
        card(&w).iter().filter(|text| text.starts_with("recovery")).count() < 2
    });
    assert!(short.is_some(), "it never gets too short");
    assert_eq!(card(&w)[1..3], ["2 files, all listed in scout.log".to_owned(), stranded[0].clone()]);
    w.resize(1280.0, height);
    assert_eq!(card(&w)[1], "2 files");

    // One that is too long for the card is shortened.
    let long = format!("recovery needed: /m/{} is now at /m/x", "y".repeat(500));
    fail(&mut w, &[long]);
    assert_eq!(card(&w)[1], "1 file, listed in scout.log");
    assert!(card(&w)[2].starts_with('…'));
    fail(&mut w, &stranded[..1]);
    assert_eq!(card(&w)[1], "1 file");
    logging::close();

    // A program's output still shows its end.
    w.press(Key::Escape, Mods::NONE);
    w.rt.update(|s, tx| s.show_failure("Send failed", "exit 1", b"1\n2\n3\n4\n5\n6\n7\n", tx));
    w.settle();
    assert_eq!(card(&w)[1..8], ["exit 1", "2", "3", "4", "5", "6", "7"]);
}
