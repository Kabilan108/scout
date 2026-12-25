//! parity: runs two builds of scout on the same input and reports where they differ.
//! See README.md for the formats a build has to speak.

mod confine;
mod fileops;
mod fixture;
mod keys;
mod names;
mod run;
mod tree;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const USAGE: &str = "usage:
  parity treecmp [--since-a SECONDS --since-b SECONDS] A B
  parity keys [OPTIONS] PROGRAM_A PROGRAM_B [SCRIPT.json...]
  parity fileops [OPTIONS] PROGRAM_A PROGRAM_B [LIST.json...]
  parity keys|fileops [OPTIONS] --random SEED COUNT PROGRAM_A PROGRAM_B
  parity confine [--write FOLDER]... [--exec FILE]... [--exec-below FOLDER]... [--absent PATH]... -- PROGRAM [ARGUMENTS...]
options:
  --allow-exec FILE   a file the programs may execute besides themselves, repeatable
  --keep              keep the folders both runs worked in
  --plain             random lists without bulk renames and restores, whose failures end differently on purpose
  --verbose           print what program A answered, even where nothing differs
A PROGRAM may carry arguments: \"path/to/scout --key-script\". Exits with 0 if nothing differs, 1 if
something does, 2 if the comparison could not be made.";

/// Every option takes the number of values given with it.
pub struct Options {
    pub allow_exec: Vec<PathBuf>,
    pub keep: bool,
    pub verbose: bool,
    random: Option<(u64, u64)>,
    /// Random lists leave out what the two programs do differently on purpose, or it would hide the rest.
    pub plain: bool,
    since: (Option<i64>, Option<i64>),
    rest: Vec<OsString>,
}

fn parse(arguments: impl Iterator<Item = OsString>) -> Result<Options> {
    let mut options = Options {
        allow_exec: Vec::new(),
        keep: false,
        verbose: false,
        random: None,
        plain: false,
        since: (None, None),
        rest: Vec::new(),
    };
    let mut arguments = arguments;
    while let Some(argument) = arguments.next() {
        let mut value = || arguments.next().ok_or_else(|| format!("{} needs a value", argument.display()));
        let number =
            |v: OsString| v.to_str().and_then(|v| v.parse::<i64>().ok()).ok_or(format!("{} is not a number", v.display()));
        match argument.to_str() {
            Some("--allow-exec") => options.allow_exec.push(value()?.into()),
            Some("--keep") => options.keep = true,
            Some("--verbose") => options.verbose = true,
            Some("--plain") => options.plain = true,
            Some("--random") => {
                let (seed, count) = (number(value()?)?, number(value()?)?);
                options.random = Some((seed.unsigned_abs(), count.unsigned_abs()));
            }
            Some("--since-a") => options.since.0 = Some(number(value()?)?),
            Some("--since-b") => options.since.1 = Some(number(value()?)?),
            Some(unknown) if unknown.starts_with("--") => return Err(format!("unknown option {unknown}\n{USAGE}").into()),
            _ => options.rest.push(argument),
        }
    }
    Ok(options)
}

fn run_command() -> Result<bool> {
    let mut arguments = std::env::args_os().skip(1);
    let command = arguments.next().ok_or(USAGE)?;
    if command == "confine" {
        return Err(confine::run(arguments.collect()));
    }
    let options = parse(arguments)?;
    match (command.to_str(), options.rest.as_slice()) {
        (Some("treecmp"), [a, b]) => {
            let read = |path: &OsString, since: Option<i64>| -> Result<tree::Side> {
                let until = i128::try_from(std::time::UNIX_EPOCH.elapsed()?.as_nanos())?;
                let during = since.map(|s| tree::Span { since: i128::from(s) * 1_000_000_000, until });
                Ok(tree::Side { tree: tree::Tree::read(path.as_ref())?, during })
            };
            let differences = tree::compare(&read(a, options.since.0)?, &read(b, options.since.1)?);
            for difference in &differences {
                println!("{difference}");
            }
            if differences.is_empty() {
                println!("no differences");
            }
            Ok(differences.is_empty())
        }
        (Some("keys"), [a, b, scripts @ ..]) => keys::compare(&options, a, b, scripts, options.random),
        (Some("fileops"), [a, b, lists @ ..]) => fileops::compare(&options, a, b, lists, options.random),
        _ => Err(USAGE.into()),
    }
}

fn main() -> ExitCode {
    match run_command() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("parity: {e}");
            ExitCode::from(2)
        }
    }
}
