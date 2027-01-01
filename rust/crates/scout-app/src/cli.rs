//! The command line. Qt source: main.cpp and startup.cpp.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use scout_core::diagnostics::{self, Mode, summary};
use scout_core::{config, launcher, logging, report};

use crate::files::wait_for_tasks;
use crate::look::follow_desktop;
use crate::service;
use crate::window::{Places, app, default_keymap};

const USAGE: &str = "\
Usage: scout [options] path
A keyboard-first, ranger-style file manager.

Options:
  -h, --help      Displays help on commandline options.
  -v, --version   Displays version information.
  --no-config     Ignore ~/.config/scout/scout.conf.
  --service       Run the D-Bus service: org.freedesktop.FileManager1 and the
                  file chooser portal.
  --check-config  Check the config (or the file given as the path) without
                  opening a window; exits with 1 if it has errors.
  --report        Print a debug report to paste into a bug report, without
                  opening a window.
  --diagnostics[=DAYS]
                  Sum up what `set diagnostics true` recorded in the last
                  7 days, or up to 14.

Arguments:
  path            Folder to open, or a file to reveal.
";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Window { path: Option<PathBuf>, config: bool },
    Service,
    CheckConfig(Option<PathBuf>),
    Report,
    Diagnostics { days: i64 },
    Help,
    Version,
}

/// The arguments after the program's name.
pub fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let (mut service, mut check, mut report, mut help, mut version) = (false, false, false, false, false);
    let mut config = true;
    let mut diagnostics = None;
    let mut path = None;
    let mut only_paths = false;
    for argument in arguments {
        let option = argument.to_str().filter(|a| !only_paths && a.len() > 1 && a.starts_with('-'));
        match option {
            Some("--") => only_paths = true,
            Some("--service") => service = true,
            Some("--check-config") => check = true,
            Some("--report") => report = true,
            Some("--diagnostics") => diagnostics = Some(summary::DAYS),
            Some(option) if option.starts_with("--diagnostics=") => {
                let days = option["--diagnostics=".len()..].parse().ok().filter(|days| (1..=summary::MOST_DAYS).contains(days));
                diagnostics = Some(days.ok_or_else(|| format!("--diagnostics takes 1 to {} days.", summary::MOST_DAYS))?);
            }
            Some("--no-config") => config = false,
            Some("-h" | "--help" | "--help-all") => help = true,
            Some("-v" | "--version") => version = true,
            Some(other) => return Err(format!("Unknown option '{}'.", other.trim_start_matches('-'))),
            None => {
                path.get_or_insert_with(|| PathBuf::from(argument));
            }
        }
    }
    Ok(match () {
        () if version => Command::Version,
        () if help => Command::Help,
        () if report => Command::Report,
        () if let Some(days) = diagnostics => Command::Diagnostics { days },
        () if check => Command::CheckConfig(path),
        () if service => Command::Service,
        () => Command::Window { path, config },
    })
}

/// Runs scout and returns its exit status.
pub fn main(arguments: Vec<OsString>) -> u8 {
    let prepared = launcher::prepare_process();
    raise_file_limit();
    let command = match parse(arguments.iter().cloned()) {
        Ok(command) => command,
        Err(problem) => {
            eprintln!("scout: {problem}");
            return 1;
        }
    };
    match command {
        Command::Diagnostics { days } => {
            let (folder, home) = (diagnostics::default_folder(), Places::of_user().home);
            let shown = folder.strip_prefix(&home).map_or_else(|_| folder.clone(), |below| Path::new("~").join(below));
            print!("{}", diagnostics::report(&folder, &shown.display().to_string(), days));
        }
        Command::Help => print!("{USAGE}"),
        Command::Version => println!("scout {}", logging::version()),
        Command::CheckConfig(path) => return check_config(path.as_deref()),
        Command::Report => print!("{}", debug_report(&platform())),
        Command::Service | Command::Window { .. } => {
            start_log(&command, &arguments);
            if let Err(e) = prepared {
                logging::warning(&format!("can't prepare for starting programs: {}", scout_core::os_message(&e)));
            }
            let status = match command {
                Command::Window { path, config } => window(path, config),
                _ => service(),
            };
            logging::log_exit(status.into());
            return status;
        }
    }
    0
}

fn window(path: Option<PathBuf>, config: bool) -> u8 {
    let mut places = Places::of_user();
    if !config {
        places.config = None;
    }
    crate::diagnostics::begin(&places, Mode::Window);
    // Rune ends the process with the last window, so nothing after `try_run` would run.
    rune::fast_exit(|| logging::log_exit(0));
    let app = crate::diagnostics::watch(app(places, path.as_deref()));
    // Scout draws everything itself and asks for light or dark below; the rest would only keep the portal busy.
    rune::leave_preferences_to_app();
    let _colors = follow_desktop(app.handle());
    let ended = app.args([]).try_run();
    wait_for_tasks();
    match ended {
        Ok(()) => 0,
        Err(e) => {
            logging::error(&format!("the window failed: {e}"));
            1
        }
    }
}

fn service() -> u8 {
    let places = Places::of_user();
    crate::diagnostics::begin(&places, Mode::Service);
    service::run(places)
}

fn start_log(command: &Command, arguments: &[OsString]) {
    if let Err(e) = logging::open(&logging::default_path(), logging::MAX_BYTES) {
        eprintln!("scout: can't write the log: {}", scout_core::os_message(&e));
    }
    logging::install_crash_handler();
    let mode = if *command == Command::Service { "service" } else { "window" };
    let given: Vec<_> = arguments.iter().map(|a| a.to_string_lossy()).collect();
    logging::info(&format!(
        "scout {} starting: mode {mode}, platform {}, args [{}]",
        logging::version(),
        platform(),
        given.join(", ")
    ));
}

/// What a window would use.
fn platform() -> String {
    let set = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    match () {
        () if set("WAYLAND_DISPLAY") => "wayland".into(),
        () if set("DISPLAY") => "x11".into(),
        () => "none".into(),
    }
}

fn check_config(path: Option<&Path>) -> u8 {
    let default = config::default_path();
    let places = Places::of_user();
    let (text, status) =
        config::check(path.unwrap_or(&default), path.is_some(), &default_keymap(&places.downloads), &places.home);
    print!("{text}");
    status
}

pub fn debug_report(platform: &str) -> String {
    let places = Places::of_user();
    let keys = default_keymap(&places.downloads);
    report::build(&report::Environment::current(platform), |text| config::analyze(text, &keys, &places.home))
}

/// Deleting deep trees holds a descriptor per level. Programs scout starts get the old limit back.
fn raise_file_limit() {
    const WANTED: u64 = 16384;
    let now = getrlimit(Resource::Nofile);
    if now.current.is_some_and(|current| current < WANTED) {
        let current = Some(now.maximum.map_or(WANTED, |most| most.min(WANTED)));
        // The old limit does for all but the deepest trees.
        let _ = setrlimit(Resource::Nofile, Rlimit { current, maximum: now.maximum });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(arguments: &[&str]) -> Result<Command, String> {
        parse(arguments.iter().map(OsString::from))
    }

    #[test]
    fn options_and_paths() {
        let window = |path: Option<&str>, config| Ok(Command::Window { path: path.map(PathBuf::from), config });
        assert_eq!(parsed(&[]), window(None, true));
        assert_eq!(parsed(&["~/a", "ignored"]), window(Some("~/a"), true));
        assert_eq!(parsed(&["--no-config", "a"]), window(Some("a"), false));
        assert_eq!(parsed(&["--", "--report"]), window(Some("--report"), true));
        assert_eq!(parsed(&["-"]), window(Some("-"), true));
        assert_eq!(parsed(&["--check-config"]), Ok(Command::CheckConfig(None)));
        assert_eq!(parsed(&["--check-config", "x.conf"]), Ok(Command::CheckConfig(Some("x.conf".into()))));
        assert_eq!(parsed(&["--service"]), Ok(Command::Service));
        assert_eq!(parsed(&["-v"]), Ok(Command::Version));
        assert_eq!(parsed(&["--diagnostics"]), Ok(Command::Diagnostics { days: 7 }));
        assert_eq!(parsed(&["--diagnostics=14"]), Ok(Command::Diagnostics { days: 14 }));
        for days in ["0", "15", "-1", "x", ""] {
            assert_eq!(parsed(&[&format!("--diagnostics={days}")]), Err("--diagnostics takes 1 to 14 days.".into()));
        }
        assert_eq!(parsed(&["--nope"]), Err("Unknown option 'nope'.".into()));
    }
}
