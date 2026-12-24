//! Alone in its file, because it changes the current folder of the whole process.

use scout_core::state::StateFile;

#[test]
fn a_state_file_without_a_folder_is_in_the_current_one() {
    let root = tempfile::tempdir().unwrap();
    std::env::set_current_dir(root.path()).unwrap();
    let state = StateFile { path: "state.json".into() };
    state.set_font_size(Some(9.0)).unwrap();
    std::os::unix::fs::symlink("state.json", "link.json").unwrap();
    let link = StateFile { path: "link.json".into() };
    link.set_font_size(Some(8.0)).unwrap();
    assert_eq!(state.font_size(), Some(8.0));
    assert!(link.path.is_symlink());
}
