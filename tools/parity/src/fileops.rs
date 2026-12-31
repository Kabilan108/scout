//! `parity fileops`: the same file operations through both programs, and the trees they leave compared.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fixture::{self, Item, Random};
use crate::run::{self, Program, Report, Workspace};
use crate::{Options, Result};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    about: String,
    /// Paths start with "files/" or, on another file system, "other/".
    tree: Vec<Item>,
    operations: Vec<Operation>,
}

/// Paths in a list start with "files/", "other/" or "trash/". The programs get absolute ones.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Copy(Into),
    Move(Into),
    Link(Into),
    Trash { sources: Vec<String> },
    Delete { sources: Vec<String> },
    Restore { moves: Vec<(String, String)> },
    RenameAll { renames: Vec<(String, String)> },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Into {
    sources: Vec<String>,
    into: String,
    /// Cancel once this many bytes are done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cancel_at_bytes: Option<u64>,
}

/// What a program prints after each operation.
#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Outcome {
    state: String,
    errors: Vec<String>,
    created: Vec<String>,
    moved: Vec<(String, String)>,
}

impl Operation {
    fn map(&self, path: &impl Fn(&str) -> Result<String>) -> Result<Self> {
        let all = |paths: &[String]| paths.iter().map(|p| path(p)).collect::<Result<Vec<_>>>();
        let pairs = |pairs: &[(String, String)]| pairs.iter().map(|(a, b)| Ok((path(a)?, path(b)?))).collect::<Result<Vec<_>>>();
        let into = |i: &Into| -> Result<Into> {
            Ok(Into { sources: all(&i.sources)?, into: path(&i.into)?, cancel_at_bytes: i.cancel_at_bytes })
        };
        Ok(match self {
            Operation::Copy(i) => Operation::Copy(into(i)?),
            Operation::Move(i) => Operation::Move(into(i)?),
            Operation::Link(i) => Operation::Link(into(i)?),
            Operation::Trash { sources } => Operation::Trash { sources: all(sources)? },
            Operation::Delete { sources } => Operation::Delete { sources: all(sources)? },
            Operation::Restore { moves } => Operation::Restore { moves: pairs(moves)? },
            Operation::RenameAll { renames } => Operation::RenameAll { renames: pairs(renames)? },
        })
    }
}

pub fn compare(options: &Options, a: &OsString, b: &OsString, lists: &[OsString], random: Option<(u64, u64)>) -> Result<bool> {
    let programs = [Program::parse(a)?, Program::parse(b)?];
    let mut inputs = Vec::new();
    if let Some((seed, count)) = random {
        inputs.extend((seed..seed + count).map(|seed| (format!("random {seed}"), random_list(seed))));
    } else {
        let mut files: Vec<PathBuf> = lists.iter().map(std::convert::Into::into).collect();
        if files.is_empty() {
            let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("fileops");
            files = fs::read_dir(folder)?.map(|e| e.map(|e| e.path())).collect::<std::io::Result<_>>()?;
            files.retain(|f| f.extension().is_some_and(|e| e == "json"));
            files.sort();
        }
        for file in files {
            let text = fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            let list: List = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
            let name = file.file_stem().unwrap_or_default().to_string_lossy();
            inputs.push((format!("{name}: {}", list.about), list));
        }
    }
    run::all(&inputs, |list| check(options, &programs, list))
}

/// A cancelled operation has to be caught halfway. If the machine was too slow for that, it is tried
/// again. An operation that always finishes was never cancelled, so there is nothing to compare.
fn check(options: &Options, programs: &[Program; 2], list: &List) -> Result<Report> {
    const TRIES: usize = 3;
    let mut missed = Vec::new();
    for _ in 0..TRIES {
        let attempt = try_list(options, programs, list)?;
        if attempt.missed_a_cancel.is_empty() {
            return Ok(attempt.report);
        }
        missed = attempt.missed_a_cancel;
    }
    Err(format!("finished before it could be cancelled, {TRIES} times: {}", missed.join(", ")).into())
}

struct Attempt {
    report: Report,
    /// "operation 2 in program A"
    missed_a_cancel: Vec<String>,
}

fn try_list(options: &Options, programs: &[Program; 2], list: &List) -> Result<Attempt> {
    let mut workspace = Workspace::new()?;
    let (files, trash, other) = (workspace.home().join("files"), workspace.trash(), workspace.other());
    let path = |text: &str| -> Result<String> {
        let (root, rest) = text.split_once('/').unwrap_or((text, ""));
        let root = match root {
            "files" => &files,
            "trash" => &trash,
            "other" => other.as_ref().ok_or("this list needs /dev/shm on a file system of its own")?,
            _ => return Err(format!("{text}: starts with none of files/, other/ and trash/").into()),
        };
        let whole = if rest.is_empty() { root.clone() } else { root.join(fixture::decode(rest)?) };
        Ok(whole
            .into_os_string()
            .into_string()
            .map_err(|p| format!("{}: only trees may have names that aren't UTF-8", p.display()))?)
    };
    let operations = list.operations.iter().map(|o| o.map(&path)).collect::<Result<Vec<_>>>()?;
    let mut runs = Vec::new();
    for (program, name) in programs.iter().zip(["a", "b"]) {
        workspace.prepare()?;
        for (prefix, root) in [("files/", Some(&files)), ("other/", other.as_ref())] {
            let items: Vec<Item> = list.tree.iter().filter_map(|i| below(i, prefix)).collect();
            match root {
                Some(root) => {
                    fs::create_dir_all(root)?;
                    fixture::build(root, &items)?;
                }
                None if items.is_empty() => {}
                None => return Err("this list needs /dev/shm on a file system of its own".into()),
            }
        }
        let file = workspace.work().join("operations.json");
        fs::write(&file, serde_json::to_vec(&operations)?)?;
        let finished = workspace.run(options, program, &[file.into(), trash.clone().into()])?;
        let outcomes = read_outcomes(&finished.output, operations.len()).map_err(|e| format!("program {name}: {e}"))?;
        workspace.set_aside(name)?;
        runs.push((outcomes, finished.during));
    }
    let [(a, during_a), (b, during_b)] = runs.as_slice() else { return Err("two runs".into()) };
    let cancels = |o: &Operation| matches!(o, Operation::Copy(i) | Operation::Move(i) if i.cancel_at_bytes.is_some());
    let finished = |program: &'static str, outcomes: &[Outcome]| -> Vec<String> {
        let all = list.operations.iter().zip(outcomes).enumerate();
        let done = all.filter(|(_, (operation, outcome))| cancels(operation) && outcome.state == "done");
        done.map(|(i, _)| format!("operation {} in program {program}", i + 1)).collect()
    };
    let missed_a_cancel = [finished("A", a), finished("B", b)].concat();
    let mut out = Vec::new();
    let crosses = |source: &str, into: &str| {
        let elsewhere = |path: &str| other.as_ref().is_some_and(|other| Path::new(path).starts_with(other));
        elsewhere(source) != elsewhere(into)
    };
    for (i, (one, two)) in a.iter().zip(b).enumerate().filter(|(_, (one, two))| one != two) {
        if matches!(&operations[i], Operation::Move(o) if grouped(one, two, &o.sources, |source| crosses(source, &o.into))) {
            continue;
        }
        let operation = serde_json::to_string(&list.operations[i])?;
        out.push(format!("operation {} {operation}: {one:?} in A, {two:?} in B", i + 1));
    }
    out.extend(workspace.differences(("a", *during_a), ("b", *during_b), "home")?);
    if options.keep {
        workspace.keep();
    }
    let done = a.iter().filter(|o| o.state == "done").count();
    let answers = if options.verbose { a.iter().map(|o| format!("{o:?}")).collect() } else { Vec::new() };
    let cancelled = a.iter().filter(|o| o.state == "cancelled").count();
    let covered = format!("{done} of {} operations succeeded, {cancelled} cancelled", a.len());
    Ok(Attempt { report: Report { answers, covered, differences: out }, missed_a_cancel })
}

/// Whether two moves did the same and only list it in the order that rust/differences.md gives: the Rust version in the
/// order of the sources, and Qt first what stayed on its disk and then what `crosses` to another.
fn grouped(qt: &Outcome, rust: &Outcome, sources: &[String], crosses: impl Fn(&str) -> bool) -> bool {
    let given: Vec<&String> = sources.iter().filter(|source| rust.moved.iter().any(|(from, _)| from == *source)).collect();
    let (across, within): (Vec<_>, Vec<_>) = rust.moved.iter().cloned().partition(|(from, _)| crosses(from));
    let lists_what_it_moved = |outcome: &Outcome| outcome.moved.iter().map(|(_, to)| to).eq(&outcome.created);
    (&qt.state, &qt.errors) == (&rust.state, &rust.errors)
        && rust.moved.iter().map(|(from, _)| from).eq(given)
        && qt.moved == [within, across].concat()
        && lists_what_it_moved(qt)
        && lists_what_it_moved(rust)
}

fn below(item: &Item, prefix: &str) -> Option<Item> {
    let path = item.path.strip_prefix(prefix)?.to_owned();
    let same_as = item.same_as.as_ref().and_then(|s| s.strip_prefix(prefix)).map(str::to_owned);
    Some(Item { path, same_as, ..item.clone() })
}

fn read_outcomes(output: &str, operations: usize) -> Result<Vec<Outcome>> {
    let mut outcomes = Vec::new();
    for line in output.lines() {
        let mut outcome: Outcome = serde_json::from_str(line).map_err(|e| format!("not an outcome: {line:?}: {e}"))?;
        // Folders list their entries in no particular order, and staging names are random.
        for error in &mut outcome.errors {
            *error = final_names(&without_random_names(error));
        }
        outcome.errors.sort();
        outcomes.push(outcome);
    }
    if outcomes.len() == operations {
        Ok(outcomes)
    } else {
        Err(format!("{} outcomes for {operations} operations", outcomes.len()).into())
    }
}

/// Qt names the hidden copy in its errors, and Rust the file it will be.
fn final_names(text: &str) -> String {
    let final_name = |part: &str| {
        let staged = part.strip_prefix('.').and_then(|part| part.split_once(".scout-partial-*"));
        staged.map_or_else(|| part.to_owned(), |(name, rest)| format!("{name}{rest}"))
    };
    text.split('/').map(final_name).collect::<Vec<_>>().join("/")
}

/// ".a.scout-partial-0123abcd" and ".a.scout-rename-0123abcd" end in eight random digits.
fn without_random_names(text: &str) -> String {
    let mut out = text.to_owned();
    for marker in [".scout-partial-", ".scout-rename-"] {
        let mut from = 0;
        while let Some(at) = out[from..].find(marker) {
            let start = from + at + marker.len();
            let digits = out[start..].bytes().take(8).take_while(u8::is_ascii_hexdigit).count();
            out.replace_range(start..start + digits, "*");
            from = start + 1;
        }
    }
    out
}

/// A tree with a bit of everything, and operations on names that may or may not still exist, so
/// that failures are compared as well. Every third list also cancels something halfway. Every fourth
/// has a folder with names that aren't UTF-8 in it, and then nothing that copies: Qt can't.
fn random_list(seed: u64) -> List {
    const TREE: &str = include_str!("random_tree.json");
    let mut tree: Vec<Item> = serde_json::from_str(TREE).unwrap_or_default();
    let mut random = Random(seed);
    let (cancels, bytes) = (seed.is_multiple_of(3) && seed % 4 != 3, seed % 4 == 3);
    let mut item = |path: &str, text: &str, bytes: Option<usize>| {
        tree.push(Item { path: path.to_owned(), text: Some(text.to_owned()), bytes, ..Item::default() });
    };
    if cancels {
        item("other/huge/one.bin", "", Some(40_000_000));
        item("other/huge/two.bin", "", Some(20_000_000));
    }
    if bytes {
        item("files/bytes/%ff%fe.txt", "x", None);
        item("files/bytes/deep/%80", "y", None);
    }
    let folders = if bytes {
        vec!["files", "files/a", "files/a/deep", "files/b", "files/empty", "files/bytes", "files/bytes/deep"]
    } else {
        // Two of them are symlinks to a folder, and one can't be entered.
        vec![
            "files",
            "files/a",
            "files/a/deep",
            "files/b",
            "files/empty",
            "files/folder link",
            "files/b/folder link",
            "files/locked",
            "other",
            "other/far",
        ]
    };
    let names = [
        "a",
        "b",
        "empty",
        "one.txt",
        "two.txt",
        "one (2).txt",
        "archive.tar.gz",
        "link",
        "dangling",
        "folder link",
        "same",
        "deep",
        "far",
        "big.bin",
        "private",
        "ünï",
        "pipe",
        "secret",
        "locked",
        "bytes",
        "pairs",
    ];
    let place = |random: &mut Random| format!("{}/{}", random.pick(&folders), random.pick(&names));
    let there = |path: &str| !path.contains('%') && !path.starts_with("other/huge") && !(bytes && path.starts_with("other"));
    let original: Vec<String> = tree.iter().map(|i| i.path.trim_end_matches('/').to_owned()).filter(|p| there(p)).collect();
    // Mostly names that were there at the start.
    let source = |random: &mut Random| if random.below(5) > 0 { random.pick(&original).clone() } else { place(random) };
    let mut operations: Vec<Operation> = (0..14)
        .map(|_| {
            let count = 1 + random.below(5) / 3;
            let mut sources: Vec<String> = (0..count).map(|_| source(&mut random)).collect();
            if bytes && random.below(3) == 0 {
                sources.push("files/bytes".into());
            }
            sources.dedup();
            let into = Into { sources: sources.clone(), into: (*random.pick(&folders)).to_owned(), cancel_at_bytes: None };
            match random.below(22) {
                0..=6 if !bytes => Operation::Copy(into),
                0..=10 => Operation::Move(into),
                11..=12 => Operation::Link(into),
                13..=14 => {
                    // Trashing from another file system uses a trash there, which is out of bounds.
                    sources.retain(|s| s.starts_with("files/"));
                    Operation::Trash { sources }
                }
                15 => Operation::Delete { sources },
                16..=17 => {
                    let from = |random: &mut Random| format!("trash/files/{}", random.pick(&names));
                    Operation::Restore { moves: (0..count).map(|_| (from(&mut random), place(&mut random))).collect() }
                }
                18..=19 => {
                    Operation::RenameAll { renames: (0..count).map(|_| (source(&mut random), place(&mut random))).collect() }
                }
                // Two names swap, or more go round in a circle.
                _ => {
                    let mut circle: Vec<String> = (0..2 + random.below(3)).map(|_| random.pick(&original).clone()).collect();
                    circle.sort();
                    circle.dedup();
                    let next = circle.iter().cycle().skip(1).cloned();
                    Operation::RenameAll { renames: circle.iter().cloned().zip(next).collect() }
                }
            }
        })
        .collect();
    if cancels {
        let into = Into { sources: vec!["other/huge".into()], into: "files/b".into(), cancel_at_bytes: Some(4_000_000) };
        let at = random.below(operations.len());
        operations.insert(at, if random.below(2) == 0 { Operation::Copy(into) } else { Operation::Move(into) });
    }
    List { about: String::new(), tree, operations }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_lists_repeat_and_vary() {
        let list = |seed| serde_json::to_string(&random_list(seed).operations).unwrap();
        assert_eq!(list(1), list(1));
        assert_ne!(list(1), list(2));
        assert!(!random_list(1).tree.is_empty());
        // What each kind of list is there for.
        let all: String = (0..200).map(list).collect();
        for part in
            ["cancel_at_bytes", "files/bytes", "files/locked", "files/secret", "files/pipe", "files/folder link", "rename_all"]
        {
            assert!(all.contains(part), "no list has {part}");
        }
        let copies = |seed| random_list(seed).operations.iter().any(|o| matches!(o, Operation::Copy(_)));
        assert!(copies(4) && !copies(3) && !copies(7));
    }

    #[test]
    fn only_the_documented_order_of_moves_is_accepted() {
        let move_of = |names: &[&str]| {
            let moved: Vec<_> = names.iter().map(|name| (format!("/{name}"), format!("/to/{name}"))).collect();
            let created = moved.iter().map(|(_, to)| to.clone()).collect();
            Outcome { state: "done".into(), errors: vec![], created, moved }
        };
        let sources = ["other/x", "a", "other/y", "b"].map(|name| format!("/{name}"));
        let same = |qt: &Outcome, rust: &Outcome| grouped(qt, rust, &sources, |source| source.starts_with("/other"));
        let (qt, rust) = (move_of(&["a", "b", "other/x", "other/y"]), move_of(&["other/x", "a", "other/y", "b"]));
        assert!(same(&qt, &rust));
        assert!(same(&move_of(&["b", "other/x"]), &move_of(&["other/x", "b"])));
        // Any other order, an item that is missing, another place, or another end.
        assert!(!same(&rust, &qt) && !same(&move_of(&["b", "a", "other/x", "other/y"]), &rust));
        assert!(!same(&move_of(&["a", "b", "other/x"]), &rust));
        assert!(!same(&qt, &Outcome { state: "failed".into(), ..move_of(&["other/x", "a", "other/y", "b"]) }));
        let mut elsewhere = move_of(&["other/x", "a", "other/y", "b"]);
        elsewhere.moved[1].1 = "/to/a (2)".into();
        assert!(!same(&qt, &elsewhere));
        elsewhere.created[1] = "/to/a (2)".into();
        assert!(!same(&qt, &elsewhere));
    }

    #[test]
    fn staging_names_are_dropped() {
        assert_eq!(
            without_random_names("/x/.a.scout-partial-00ff00ff: gone, .b.scout-rename-12345678"),
            "/x/.a.scout-partial-*: gone, .b.scout-rename-*"
        );
    }
}
