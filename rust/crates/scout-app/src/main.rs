use std::path::PathBuf;

use scout_app::window::{Places, app};

fn main() {
    let start = std::env::args_os().nth(1).map_or_else(|| ".".into(), PathBuf::from);
    app(Places::of_user(), &start).args([]).run();
}
