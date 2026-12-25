mod common;

use std::fs;
use std::path::PathBuf;

use common::{CTRL, SHIFT, Window, root};
use rune::{DragItem, DragOperation, DragOperations, DragOutcome, Key, Mods};
use scout_core::clipboard::{GNOME_COPIED, PLAIN, URI_LIST};
use scout_core::fileops::{Job, TaskKind, TaskState};

const BOTH: DragOperations = DragOperations::COPY.union(DragOperations::MOVE);

fn window() -> Window {
    let root = root();
    let home = root.path().join("home");
    for folder in ["alpha/deep", "beta"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    for file in ["alpha/inner.txt", "file1.txt", "file2.txt"] {
        fs::write(home.join(file), file).unwrap();
    }
    fs::write(root.path().join("outside.txt"), "x").unwrap();
    Window::open(root, "home")
}

/// What a press and a pull hand to the compositor, and the name Rune ends the drag by.
fn pull(w: &mut Window, (x, y): (f32, f32)) -> Option<(DragItem, String)> {
    w.rt.set_os_drag(true);
    w.rt.pointer_move(x, y);
    w.rt.pointer_down(x, y);
    w.frame();
    w.rt.pointer_move(x + 9.0, y);
    assert!(w.rt.take_drag_out().is_none(), "too short for a drag");
    w.frame();
    w.rt.pointer_move(x + 12.0, y);
    let start = w.rt.take_drag_out();
    w.frame();
    if start.is_none() {
        w.rt.pointer_up(x + 12.0, y);
        w.settle();
    }
    start.map(|start| (start.item, start.path))
}

fn end(w: &mut Window, drag: String) {
    end_as(w, drag, DragOutcome::Cancelled);
}

fn end_as(w: &mut Window, drag: String, outcome: DragOutcome) {
    w.rt.drag_end_sink().borrow_mut().push((drag, outcome));
    w.settle();
}

/// Drags the files somewhere and nowhere, and says what they were.
fn dragged(w: &mut Window, at: (f32, f32)) -> Vec<PathBuf> {
    let (item, drag) = pull(w, at).expect("a drag");
    end(w, drag);
    item.paths().to_vec()
}

type Transfer = (TaskKind, Vec<PathBuf>, PathBuf);

/// The transfers since `before` tasks, all of them done.
fn transfers(w: &Window, before: usize) -> Vec<Transfer> {
    let tasks = w.rt.state.files.tasks[before..].iter();
    let read = tasks.map(|task| match task.job() {
        Job::Copy { sources, into } | Job::Move { sources, into } | Job::Link { sources, into } => {
            assert_eq!(task.progress().state, TaskState::Done, "{:?}", task.progress());
            (task.kind(), sources.clone(), into.clone())
        }
        other => panic!("{:?}", other.kind()),
    });
    read.collect()
}

fn drop_at(w: &mut Window, files: &[PathBuf], (x, y): (f32, f32), mods: Mods, offered: DragOperations) -> Transfer {
    let before = w.rt.state.files.tasks.len();
    w.rt.drag_files_with(files.to_vec(), Some((x - 5.0, y)), mods, offered);
    w.frame();
    w.rt.drag_files_to_with(Some((x, y)), mods, offered);
    w.frame();
    w.rt.drop_files_with(files.to_vec(), Some((x, y)), mods, offered, None);
    w.settle();
    let mut done = transfers(w, before);
    assert_eq!(done.len(), 1);
    done.remove(0)
}

fn highlighted(w: &Window) -> Option<PathBuf> {
    w.rt.state.drag.over.as_ref().map(|(_, path)| path.clone())
}

#[test]
fn rows_and_marks_are_dragged_out() {
    let mut w = window();
    let at = w.row_at("file1.txt");
    let (item, drag) = pull(&mut w, at).unwrap();
    let file = w.path("home/file1.txt");
    assert_eq!(item.paths(), std::slice::from_ref(&file));
    assert!(item.offers(DragOperation::Copy) && item.offers(DragOperation::Move) && item.drops_within_app());
    assert_eq!(item.data_for(PLAIN).unwrap(), file.display().to_string().as_bytes());
    assert_eq!(item.data_for("text/plain;charset=utf-8"), item.data_for(PLAIN));
    assert_eq!(item.data_for(GNOME_COPIED).unwrap(), format!("copy\nfile://{}", file.display()).as_bytes());
    assert_eq!(item.data_for(URI_LIST), None, "Rune's own list keeps the portal working");
    let picture = item.drag_image().unwrap();
    assert_eq!(picture.hotspot_point(), Some((0.0, 0.0)));
    let (width, height) = picture.points().unwrap();
    assert!(width > 80.0 && width < 200.0 && height > 20.0, "{width}x{height}");
    end(&mut w, drag);
    assert_eq!(w.under_cursor(), "file1.txt", "the cursor goes where the drag began");

    let both = [w.path("home/beta"), w.path("home/file2.txt")];
    w.rt.state.marks.add(both.clone());
    w.settle();
    let (beta, file1) = (w.row_at("beta"), w.row_at("file1.txt"));
    assert_eq!(dragged(&mut w, beta), both);
    assert_eq!(dragged(&mut w, file1), [file]);
    let [x, y, width, height] = w.rect("drag-chip").unwrap();
    assert!(w.shows("status", "⠿ drag 2"));
    assert_eq!(dragged(&mut w, (x + width / 2.0, y + height / 2.0)), both);

    // With Ctrl or Shift held a press marks files.
    w.rt.physical_input(rune::PhysicalInput::Modifiers(CTRL));
    w.settle();
    assert!(pull(&mut w, file1).is_none());
}

#[test]
fn drops_go_where_they_fall() {
    let mut w = window();
    let (home, file) = (w.path("home"), w.path("outside.txt"));
    let outside = [file.clone()];
    let copy = |into: PathBuf| (TaskKind::Copy, outside.to_vec(), into);
    let bottom = |[x, y, w, h]: [f32; 4]| (x + w / 2.0, y + h - 10.0);
    let inside = w.rect("inside-column").unwrap();
    let (beta, file1) = (w.row_at("beta"), w.row_at("file1.txt"));
    let places = [
        (beta, home.join("beta")),
        (bottom(inside), home.join("alpha")),
        ((inside[0] + 40.0, inside[1] + 5.0), home.join("alpha/deep")),
        (bottom(w.rect("current-column").unwrap()), home.clone()),
    ];
    for (at, into) in places {
        assert_eq!(drop_at(&mut w, &outside, at, Mods::NONE, BOTH), copy(into.clone()));
        assert_eq!(fs::read_to_string(into.join("outside.txt")).unwrap(), "x");
        assert!(file.exists(), "another program's files stay");
    }
    assert_eq!(drop_at(&mut w, &outside, file1, Mods::NONE, BOTH), copy(home.clone()), "a file's row is the folder");
    let parent = bottom(w.rect("parent-column").unwrap());
    let inner = [home.join("alpha/inner.txt")];
    assert_eq!(drop_at(&mut w, &inner, parent, Mods::NONE, BOTH), (TaskKind::Copy, inner.to_vec(), w.root.path().into()));
    assert!(w.path("inner.txt").exists());
}

#[test]
fn the_keys_held_at_the_drop_choose() {
    let mut w = window();
    let (file, beta) = (w.path("outside.txt"), w.row_at("beta"));
    let landed = w.path("home/beta/outside.txt");
    let both = Mods { shift: true, ..CTRL };
    for (mods, offered, kind) in [
        (SHIFT, BOTH, TaskKind::Move),
        (CTRL, BOTH, TaskKind::Copy),
        (both, BOTH, TaskKind::Link),
        // The source keeps its files.
        (SHIFT, DragOperations::COPY, TaskKind::Copy),
    ] {
        fs::write(&file, "x").unwrap();
        assert_eq!(drop_at(&mut w, std::slice::from_ref(&file), beta, mods, offered).0, kind);
        assert_eq!((file.exists(), landed.is_symlink()), (kind != TaskKind::Move, kind == TaskKind::Link));
        fs::remove_file(&landed).unwrap();
    }
}

#[test]
fn the_folder_under_the_drag_is_marked_unless_it_is_dragged_itself() {
    let mut w = window();
    let (alpha, beta) = (w.path("home/alpha"), w.path("home/beta"));
    let (on_alpha, on_beta, on_file) = (w.row_at("alpha"), w.row_at("beta"), w.row_at("file1.txt"));
    w.rt.drag_files_with(vec![alpha.clone()], Some(on_beta), Mods::NONE, BOTH);
    w.frame();
    assert_eq!(highlighted(&w), Some(beta));
    w.rt.drag_files_to_with(Some(on_file), Mods::NONE, BOTH);
    w.frame();
    assert_eq!(highlighted(&w), None);
    w.rt.drag_files_to_with(Some(on_alpha), Mods::NONE, BOTH);
    w.frame();
    assert_eq!(highlighted(&w), None);
    w.rt.drop_files_with(vec![alpha], Some(on_alpha), Mods::NONE, BOTH, None);
    w.settle();
    assert_eq!(transfers(&w, 0), []);
}

#[test]
fn a_row_dropped_inside_scout_moves() {
    let mut w = window();
    let file = [w.path("home/file1.txt")];
    let at = w.row_at("file1.txt");
    let (_, drag) = pull(&mut w, at).unwrap();
    let beta = w.row_at("beta");
    w.rt.drag_files_with(file.to_vec(), Some(beta), Mods::NONE, BOTH);
    w.frame();
    // As on Wayland: the drag leaves before it drops, and may end for its source first.
    end_as(&mut w, drag, DragOutcome::Moved);
    w.rt.drag_files_leave();
    w.frame();
    w.rt.drop_files_with(file.to_vec(), Some(beta), Mods::NONE, BOTH, None);
    w.settle();
    assert_eq!(transfers(&w, 0), [(TaskKind::Move, file.to_vec(), w.path("home/beta"))]);
    assert!(!file[0].exists() && w.path("home/beta/file1.txt").exists());
    let another = [w.path("home/file2.txt")];
    assert_eq!(drop_at(&mut w, &another, beta, Mods::NONE, BOTH).0, TaskKind::Copy, "not a row's drag");
}

#[test]
fn folders_are_not_listed_again_under_a_drag() {
    let mut w = window();
    let beta = w.row_at("beta");
    w.rt.drag_files_with(vec![w.path("outside.txt")], Some(beta), Mods::NONE, BOTH);
    w.frame();
    fs::create_dir(w.path("home/aaa")).unwrap();
    for _ in 0..100 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        w.frame();
    }
    assert!(!w.names().contains(&"aaa".into()), "the rows moved under the pointer");
    assert_eq!(highlighted(&w), Some(w.path("home/beta")));
    w.rt.drag_files_leave();
    w.until("the folder shows", |w| w.names().contains(&"aaa".into()));
}

#[test]
fn the_preview_image_is_dragged_out() {
    let mut w = window();
    let image = w.path("home/zz.svg");
    fs::write(&image, "<svg xmlns='http://www.w3.org/2000/svg' width='80' height='80'><path d='M0 0h80v80H0z'/></svg>").unwrap();
    w.until("it is listed", |w| w.names().contains(&"zz.svg".into()));
    w.keys("G");
    w.until("the image shows", |w| w.rect("preview-image").is_some());
    let [x, y, width, height] = w.rect("preview-image").unwrap();
    assert_eq!(dragged(&mut w, (x + width / 2.0, y + height / 2.0)), std::slice::from_ref(&image));
    // Unlike a row, it copies in scout too.
    let beta = w.row_at("beta");
    assert_eq!(drop_at(&mut w, &[image], beta, Mods::NONE, BOTH).0, TaskKind::Copy);
}

#[test]
fn only_the_drag_of_a_row_itself_moves() {
    let mut w = window();
    let beta = w.row_at("beta");
    let file1 = [w.path("home/file1.txt")];
    let back = |w: &Window| {
        let _ = fs::remove_file(w.path("home/beta/file1.txt"));
        assert!(w.path("home/file1.txt").exists());
    };
    // Cancelled, or dropped into another program: the next drag of the same file is another's.
    for outcome in [DragOutcome::Cancelled, DragOutcome::NotAccepted, DragOutcome::Escaped, DragOutcome::Copied] {
        let at = w.row_at("file1.txt");
        let (_, drag) = pull(&mut w, at).unwrap();
        end_as(&mut w, drag, outcome);
        assert_eq!(drop_at(&mut w, &file1, beta, Mods::NONE, BOTH).0, TaskKind::Copy, "{outcome:?}");
        back(&w);
    }
    // From the chip, right after the row.
    w.rt.state.marks.add(file1.clone());
    w.settle();
    let at = w.row_at("file1.txt");
    let (_, drag) = pull(&mut w, at).unwrap();
    end_as(&mut w, drag, DragOutcome::Copied);
    let [x, y, width, height] = w.rect("drag-chip").unwrap();
    let (_, drag) = pull(&mut w, (x + width / 2.0, y + height / 2.0)).unwrap();
    assert_eq!(drop_at(&mut w, &file1, beta, Mods::NONE, BOTH).0, TaskKind::Copy);
    end_as(&mut w, drag, DragOutcome::Copied);
    back(&w);
}

#[test]
fn the_cursor_refuses_a_folder_over_itself() {
    let mut w = window();
    let (alpha, on_alpha, on_beta) = (w.path("home/alpha"), w.row_at("alpha"), w.row_at("beta"));
    let shown = |w: &Window| w.rt.drop_feedback().and_then(|f| f.resolved_operation(Mods::NONE));
    w.rt.drag_files_with(vec![alpha.clone()], Some(on_beta), Mods::NONE, BOTH);
    w.frame();
    assert_eq!(shown(&w), Some(DragOperation::Copy));
    w.rt.drag_files_to_with(Some(on_alpha), Mods::NONE, BOTH);
    w.frame();
    assert_eq!(shown(&w), None);
}

#[test]
fn whatever_the_source_offers_is_accepted_and_one_operation_preferred() {
    let mut w = window();
    let beta = w.row_at("beta");
    let copy = DragOperations::COPY;
    let cases = [
        (Mods::NONE, BOTH, DragOperation::Copy),
        (SHIFT, BOTH, DragOperation::Move),
        (CTRL, BOTH, DragOperation::Copy),
        (SHIFT, copy, DragOperation::Copy),
    ];
    for (mods, offered, preferred) in cases {
        w.rt.drag_files_with(vec![w.root.path().join("outside.txt")], Some(beta), mods, offered);
        w.frame();
        let feedback = w.rt.drop_feedback().unwrap();
        assert_eq!((feedback.operation(), feedback.accepted_operations()), (Some(preferred), offered));
        w.rt.drag_files_leave();
        w.settle();
    }
}

#[test]
fn keys_and_finished_tasks_leave_the_rows_under_a_drag() {
    let mut w = window();
    let (beta, outside) = (w.row_at("beta"), w.path("outside.txt"));
    let rows = w.names();
    w.rt.drag_files_with(vec![outside.clone()], Some(beta), Mods::NONE, BOTH);
    w.frame();
    fs::create_dir(w.path("home/aaa")).unwrap();
    let (home, aab) = (w.path("home"), w.path("aab"));
    fs::create_dir(&aab).unwrap();
    w.rt.update(|s, tx| s.start_transfer(TaskKind::Copy, vec![aab], &home, tx));
    w.until("the task ends", |w| w.rt.state.files.is_idle() && w.path("home/aab").exists());
    w.press(Key::Function(12), Mods::NONE);
    for _ in 0..60 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        w.frame();
    }
    assert_eq!((w.names(), highlighted(&w)), (rows.clone(), Some(w.path("home/beta"))));
    // It leaves right before it drops.
    w.rt.drag_files_leave();
    for _ in 0..5 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        w.frame();
    }
    assert_eq!(w.names(), rows);
    w.rt.drop_files_with(vec![outside], Some(beta), Mods::NONE, BOTH, None);
    w.settle();
    assert!(w.path("home/beta/outside.txt").exists());
    w.until("the new folders show", |w| w.names().contains(&"aaa".into()) && w.names().contains(&"aab".into()));
}

#[test]
fn folders_and_files_dropped_where_they_are() {
    let mut w = window();
    let (alpha, inside) = (w.path("home/alpha"), w.rect("inside-column").unwrap());
    let deep = (inside[0] + 40.0, inside[1] + 5.0);
    w.rt.drag_files_with(vec![alpha.clone()], Some(deep), Mods::NONE, BOTH);
    w.frame();
    w.rt.drop_files_with(vec![alpha], Some(deep), Mods::NONE, BOTH, None);
    w.settle();
    assert_eq!(w.rt.state.files.tasks.last().unwrap().progress().state, TaskState::Failed);
    assert_eq!(fs::read_dir(w.path("home/alpha/deep")).unwrap().count(), 0);
    let [x, y, width, height] = w.rect("current-column").unwrap();
    let file = [w.path("home/file1.txt")];
    drop_at(&mut w, &file, (x + width / 2.0, y + height - 10.0), SHIFT, BOTH);
    assert_eq!(w.names(), ["alpha", "beta", "file1.txt", "file2.txt"]);
}

#[test]
fn held_keys_stop_drags_only_in_the_middle_column() {
    let mut w = window();
    let (file, inside) = (w.row_at("file1.txt"), w.rect("inside-column").unwrap());
    for mods in [SHIFT, CTRL] {
        w.rt.physical_input(rune::PhysicalInput::Modifiers(mods));
        w.settle();
        assert!(pull(&mut w, file).is_none());
        w.rt.physical_input(rune::PhysicalInput::Modifiers(Mods::NONE));
        w.press(Key::Escape, Mods::NONE);
        w.keys("gg");
        w.rt.physical_input(rune::PhysicalInput::Modifiers(mods));
        w.settle();
        assert_eq!(dragged(&mut w, (inside[0] + 40.0, inside[1] + 5.0)), [w.path("home/alpha/deep")]);
    }
}

#[test]
fn odd_names_and_links() {
    use std::os::unix::ffi::OsStrExt;
    let mut w = window();
    let odd = w.path("home").join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt"));
    fs::write(&odd, "x").unwrap();
    std::os::unix::fs::symlink("beta", w.path("home/link")).unwrap();
    std::os::unix::fs::symlink("nowhere", w.path("home/lost")).unwrap();
    w.until("they show", |w| w.names().len() == 7);
    let row = w.rt.state.current.rows().position(|e| e.path == odd).unwrap();
    let [x, y, ..] = w.rect("current-column").unwrap();
    let height = w.rt.state.look.row_height();
    let (item, drag) = pull(&mut w, (x + 60.0, y + (row as f32 + 0.5) * height)).unwrap();
    assert!(item.data_for(PLAIN).unwrap().ends_with(b"/caf\xe9.txt"));
    assert!(item.data_for(GNOME_COPIED).unwrap().ends_with(b"/caf%E9.txt"));
    end(&mut w, drag);
    let outside = [w.path("outside.txt")];
    for (name, into) in [("link", "home/link"), ("lost", "home")] {
        let at = w.row_at(name);
        assert_eq!(drop_at(&mut w, &outside, at, Mods::NONE, BOTH).2, w.path(into), "{name}");
    }
    assert!(w.path("home/beta/outside.txt").exists());
}

#[test]
fn nothing_drops_behind_a_menu() {
    let mut w = window();
    let (file, beta) = (w.row_at("file1.txt"), w.row_at("beta"));
    w.right_click(file.0, file.1);
    w.rt.drag_files_with(vec![w.path("outside.txt")], Some(beta), Mods::NONE, BOTH);
    w.frame();
    assert_eq!(highlighted(&w), None);
    w.rt.drop_files_with(vec![w.path("outside.txt")], Some(beta), Mods::NONE, BOTH, None);
    w.settle();
    assert!(w.rt.state.files.tasks.is_empty());
}

#[test]
fn a_drag_ends_visual_mode_with_the_range_it_had() {
    let mut w = window();
    w.keys("vj");
    let range = w.rt.state.marks.paths();
    let at = w.row_at("file2.txt");
    let (_, drag) = pull(&mut w, at).unwrap();
    end(&mut w, drag);
    assert!(!w.rt.state.is_visual());
    assert_eq!((w.rt.state.marks.paths(), w.under_cursor()), (range, "file2.txt".into()));
}
