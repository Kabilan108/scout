//! Runs a list of file operations for `parity fileops`, which compares them with the Qt build.
//! `fileops OPERATIONS.json TRASH`; ../../../../tools/parity/README.md describes both ends.

use std::path::{Path, PathBuf};
use std::time::Duration;

use scout_core::fileops::{Job, Progress, Task, TaskState, rename_all};
use serde_json::{Value, json};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = std::env::args_os().skip(1);
    let (Some(list), Some(trash)) = (arguments.next(), arguments.next()) else {
        return Err("usage: fileops OPERATIONS.json TRASH".into());
    };
    let operations: Vec<Value> = serde_json::from_slice(&std::fs::read(list)?)?;
    for operation in &operations {
        println!("{}", run(operation, Path::new(&trash)).ok_or_else(|| format!("can't read {operation}"))?);
    }
    Ok(())
}

fn run(operation: &Value, trash: &Path) -> Option<Value> {
    let sources = || paths(&operation["sources"]);
    let into = || path(&operation["into"]);
    let job = match operation["op"].as_str()? {
        "copy" => Job::Copy { sources: sources()?, into: into()? },
        "move" => Job::Move { sources: sources()?, into: into()? },
        "link" => Job::Link { sources: sources()?, into: into()? },
        "trash" => Job::Trash { sources: sources()?, trash: trash.to_owned() },
        "delete" => Job::Delete { sources: sources()? },
        "restore" => Job::Restore { moves: pairs(&operation["moves"])? },
        "rename_all" => {
            let (moved, errors) = rename_all(&pairs(&operation["renames"])?);
            let state = if errors.is_empty() { TaskState::Done } else { TaskState::Failed };
            return Some(answer(&Progress { state, errors, moved, ..Progress::default() }));
        }
        _ => return None,
    };
    let task = Task::start(job, || {});
    let cancel_at = operation["cancel_at_bytes"].as_u64();
    loop {
        if let Some(progress) = task.wait(Duration::from_micros(200)) {
            return Some(answer(&progress));
        }
        if cancel_at.is_some_and(|bytes| task.progress().done_bytes >= bytes) {
            task.cancel();
        }
    }
}

fn answer(progress: &Progress) -> Value {
    let state = match progress.state {
        TaskState::Running => "running",
        TaskState::Done => "done",
        TaskState::Failed => "failed",
        TaskState::Cancelled => "cancelled",
    };
    let text = |path: &PathBuf| path.to_string_lossy().into_owned();
    let created: Vec<String> = progress.created.iter().map(text).collect();
    let moved: Vec<[String; 2]> = progress.moved.iter().map(|(from, to)| [text(from), text(to)]).collect();
    json!({"state": state, "errors": progress.errors, "created": created, "moved": moved})
}

fn path(value: &Value) -> Option<PathBuf> {
    value.as_str().map(PathBuf::from)
}

fn paths(value: &Value) -> Option<Vec<PathBuf>> {
    value.as_array()?.iter().map(path).collect()
}

fn pairs(value: &Value) -> Option<Vec<(PathBuf, PathBuf)>> {
    value.as_array()?.iter().map(|pair| Some((path(&pair[0])?, path(&pair[1])?))).collect()
}
