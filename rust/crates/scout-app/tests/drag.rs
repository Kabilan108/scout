mod common;

use std::fs;
use std::path::PathBuf;

use common::{CTRL, SHIFT, Window, root};
use rune::{DragItem, DragOperation, DragOperations, DragOutcome, Mods};
use scout_app::drag::Transfer;
use scout_core::clipboard::{GNOME_COPIED, PLAIN, URI_LIST};
use scout_core::fileops::TaskKind;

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
    w.rt.drag_end_sink().borrow_mut().push((drag, DragOutcome::Cancelled));
    w.settle();
}

/// Drags the files somewhere and nowhere, and says what they were.
fn dragged(w: &mut Window, at: (f32, f32)) -> Vec<PathBuf> {
    let (item, drag) = pull(w, at).expect("a drag");
    end(w, drag);
    item.paths().to_vec()
}

fn drop_at(w: &mut Window, files: &[PathBuf], (x, y): (f32, f32), mods: Mods, offered: DragOperations) -> Option<Transfer> {
    w.rt.drag_files_with(files.to_vec(), Some((x - 5.0, y)), mods, offered);
    w.frame();
    w.rt.drag_files_to_with(Some((x, y)), mods, offered);
    w.frame();
    w.rt.drop_files_with(files.to_vec(), Some((x, y)), mods, offered, None);
    w.settle();
    w.rt.state.drag.transfers.pop()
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
    let (home, outside) = (w.path("home"), [w.path("outside.txt")]);
    let copy = |into: PathBuf| Some(Transfer { kind: TaskKind::Copy, sources: outside.to_vec(), into });
    let beta = w.row_at("beta");
    assert_eq!(drop_at(&mut w, &outside, beta, Mods::NONE, BOTH), copy(home.join("beta")));
    let file = w.row_at("file1.txt");
    assert_eq!(drop_at(&mut w, &outside, file, Mods::NONE, BOTH), copy(home.clone()), "a file's row is the folder");
    let bottom = |[x, y, w, h]: [f32; 4]| (x + w / 2.0, y + h - 10.0);
    let empty = bottom(w.rect("current-column").unwrap());
    assert_eq!(drop_at(&mut w, &outside, empty, Mods::NONE, BOTH), copy(home.clone()));
    let parent = bottom(w.rect("parent-column").unwrap());
    assert_eq!(drop_at(&mut w, &outside, parent, Mods::NONE, BOTH), copy(w.root.path().into()));
    let inside = w.rect("inside-column").unwrap();
    assert_eq!(drop_at(&mut w, &outside, bottom(inside), Mods::NONE, BOTH), copy(home.join("alpha")));
    let deep = (inside[0] + 40.0, inside[1] + 5.0);
    assert_eq!(drop_at(&mut w, &outside, deep, Mods::NONE, BOTH), copy(home.join("alpha/deep")));
    for (mods, kind) in [(SHIFT, TaskKind::Move), (CTRL, TaskKind::Copy), (Mods { shift: true, ..CTRL }, TaskKind::Link)] {
        assert_eq!(drop_at(&mut w, &outside, beta, mods, BOTH).unwrap().kind, kind);
    }
    let kept = drop_at(&mut w, &outside, beta, SHIFT, DragOperations::COPY).unwrap();
    assert_eq!(kept.kind, TaskKind::Copy, "the source keeps its files");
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
    assert_eq!(w.rt.state.drag.transfers, []);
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
    end(&mut w, drag);
    w.rt.drag_files_leave();
    w.frame();
    w.rt.drop_files_with(file.to_vec(), Some(beta), Mods::NONE, BOTH, None);
    w.settle();
    assert_eq!(w.rt.state.drag.transfers.pop().unwrap().kind, TaskKind::Move);
    let another = [w.path("home/file2.txt")];
    assert_eq!(drop_at(&mut w, &another, beta, Mods::NONE, BOTH).unwrap().kind, TaskKind::Copy, "not a row's drag");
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
