use std::path::PathBuf;

use scout_app::window::{Places, app};

fn main() {
    let start = std::env::args_os().nth(1).map(PathBuf::from);
    app(Places::of_user(), start.as_deref()).args([]).run();
}
