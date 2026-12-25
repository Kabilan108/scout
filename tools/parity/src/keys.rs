//! `parity keys`: the same keys in both programs, and their state compared after each step.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::fixture::{self, Item, Random};
use crate::run::{self, Finished, Program, Report, Workspace};
use crate::{Options, Result, tree};

/// What a state has to contain, no more and no less. README.md says what each means.
const FIELDS: [&str; 22] = [
    "active_tab",
    "cursor",
    "failure",
    "first_row",
    "focus",
    "folder",
    "header",
    "launched",
    "marks",
    "message",
    "mode",
    "names",
    "picker",
    "preview",
    "prompt",
    "properties",
    "search",
    "status",
    "tabs",
    "text_size",
    "title",
    "undo_depth",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Script {
    /// The rows of the README's key table this covers.
    about: String,
    #[serde(default)]
    config: String,
    /// Added to the common tree.
    #[serde(default)]
    tree: Vec<Item>,
    /// Folder or file to open, below the home folder. Without it, scout restores its last session.
    open: Option<String>,
    steps: Vec<Step>,
    /// Steps may do nothing.
    #[serde(skip)]
    random: bool,
}

#[derive(Clone, Deserialize)]
#[serde(untagged)]
enum Step {
    Keys(String),
    Checked(Checked),
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checked {
    keys: Option<String>,
    editor: Option<Vec<String>>,
    /// Opens the right-click menu on the row under the cursor.
    #[serde(default)]
    menu: bool,
    /// Nothing in the state may change. Every other step must change something, or the script proves nothing.
    #[serde(default)]
    same: bool,
}

impl Step {
    fn is_same(&self) -> bool {
        matches!(self, Step::Checked(Checked { same: true, .. }))
    }
    /// As the program reads it.
    fn to_json(&self) -> Result<Value> {
        match self {
            Step::Keys(keys) | Step::Checked(Checked { keys: Some(keys), editor: None, menu: false, .. }) => {
                Ok(json!({ "keys": keys }))
            }
            Step::Checked(Checked { keys: None, editor: Some(lines), menu: false, .. }) => Ok(json!({ "editor": lines })),
            Step::Checked(Checked { keys: None, editor: None, menu: true, .. }) => Ok(json!({ "menu": true })),
            Step::Checked(_) => Err("a step has one of keys, editor and menu".into()),
        }
    }
    fn describe(&self) -> String {
        self.to_json().map_or_else(|e| e.to_string(), |step| step.to_string())
    }
}

pub fn compare(options: &Options, a: &OsString, b: &OsString, scripts: &[OsString], random: Option<(u64, u64)>) -> Result<bool> {
    let programs = [Program::parse(a)?, Program::parse(b)?];
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("keys");
    let common: Vec<Item> = serde_json::from_str(&fs::read_to_string(folder.join("tree.json"))?)?;
    let mut files: Vec<std::path::PathBuf> = scripts.iter().map(Into::into).collect();
    if files.is_empty() && random.is_none() {
        files = fs::read_dir(&folder)?.map(|e| e.map(|e| e.path())).collect::<std::io::Result<_>>()?;
        files.retain(|f| f.extension().is_some_and(|e| e == "json") && !f.ends_with("tree.json"));
        files.sort();
    }
    let mut inputs = Vec::new();
    for file in files {
        let text = fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let script: Script = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
        let name = file.file_stem().unwrap_or_default().to_string_lossy();
        inputs.push((format!("{name}: {}", script.about), script));
    }
    if let Some((seed, count)) = random {
        inputs.extend((seed..seed + count).map(|seed| (format!("random {seed}"), random_script(seed))));
    }
    run::all(&inputs, |script| check(options, &programs, &common, script))
}

fn check(options: &Options, programs: &[Program; 2], common: &[Item], script: &Script) -> Result<Report> {
    let mut workspace = Workspace::new()?;
    let mut runs = Vec::new();
    for (program, name) in programs.iter().zip(["a", "b"]) {
        workspace.prepare()?;
        let mut items: Vec<Item> = common.iter().chain(&script.tree).cloned().collect();
        // The state file holds absolute paths, and so does the first line of a script.
        let shell = run::shell()?.to_string_lossy().into_owned();
        let home = workspace.home().to_string_lossy().into_owned();
        for text in items.iter_mut().filter_map(|i| i.text.as_mut()) {
            *text = text.replace("@HOME@", &home).replace("@SH@", &shell);
        }
        fixture::build(&workspace.home(), &items)?;
        if !script.config.is_empty() {
            fs::write(workspace.home().join(".config/scout/scout.conf"), &script.config)?;
        }
        let steps = script.steps.iter().map(Step::to_json).collect::<Result<Vec<_>>>()?;
        let file = workspace.work().join("steps.json");
        fs::write(&file, serde_json::to_vec(&steps)?)?;
        let mut arguments = vec![file.into()];
        arguments.extend(script.open.as_ref().map(|open| workspace.home().join(open).into()));
        let finished = workspace.run(options, program, &arguments)?;
        let states = read_states(&finished, &workspace, script.steps.len()).map_err(|e| format!("program {name}: {e}"))?;
        workspace.set_aside(name)?;
        runs.push((states, finished.during));
    }
    let [(a, during_a), (b, during_b)] = runs.as_slice() else { return Err("two runs".into()) };

    let mut out = Vec::new();
    for (i, step) in script.steps.iter().enumerate() {
        // The first program is the reference, so it decides whether the script means anything.
        if !script.random && (a[i] == a[i + 1]) != step.is_same() {
            let what = if step.is_same() { "changed the state, though marked as doing nothing" } else { "did nothing" };
            return Err(format!("step {} {} {what} in program A", i + 1, step.describe()).into());
        }
    }
    let differing: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
    if let Some(&first) = differing.first() {
        let when = first
            .checked_sub(1)
            .map_or("at startup".to_owned(), |i| format!("after step {first} {}", script.steps[i].describe()));
        for (field, value) in &a[first] {
            if b[first][field] != *value {
                out.push(format!("{when}: {field}: {value} in A, {} in B", b[first][field]));
            }
        }
        if differing.len() > 1 {
            out.push(format!("and {} later steps differ", differing.len() - 1));
        }
    }
    let files = workspace.differences(("a", *during_a), ("b", *during_b), "home")?;
    out.extend(files.into_iter().map(|d| format!("files at the end: {d}")));
    if options.keep {
        workspace.keep();
    }
    let steps = std::iter::once("at startup".to_owned()).chain(script.steps.iter().map(Step::describe));
    let answers = steps.zip(a).map(|(step, state)| format!("{step}\n  {}", Value::from(state.clone())));
    let answers = if options.verbose { answers.collect() } else { Vec::new() };
    Ok(Report { answers, covered: format!("{} steps", script.steps.len()), differences: out })
}

fn read_states(finished: &Finished, workspace: &Workspace, steps: usize) -> Result<Vec<Map<String, Value>>> {
    let run = [finished.during.since, finished.during.until].map(|time| tree::stamp(time)[..16].to_owned());
    let temporary = format!("{}/", workspace.temporary().display());
    let mut states = Vec::new();
    for line in finished.output.lines() {
        let mut state: BTreeMap<String, Value> = serde_json::from_str(line).map_err(|e| format!("not a state: {line:?}: {e}"))?;
        if !state.keys().eq(FIELDS) {
            return Err(format!("a state has the fields {:?}, not {FIELDS:?}", state.keys().collect::<Vec<_>>()).into());
        }
        // Marks are a set.
        if let Some(Value::Array(marks)) = state.get_mut("marks") {
            marks.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        }
        states.push(state.into_iter().map(|(field, value)| (field, normal(value, &run, &temporary))).collect());
    }
    if states.len() != steps + 1 {
        return Err(format!("{} states for {steps} steps; one is due at startup and one after each step", states.len()).into());
    }
    Ok(states)
}

/// What somebody might press next. Nothing closes the window, since the keys after that would go nowhere, and nothing
/// goes into the trash's own folder, where the two programs number equal names differently.
fn random_script(seed: u64) -> Script {
    const MOVES: &[&str] = &[
        "j",
        "j",
        "k",
        "l",
        "h",
        "gg",
        "G",
        "3j",
        "2k",
        "<C-d>",
        "<C-u>",
        "<PageDown>",
        "H",
        "L",
        "gh",
        "gr",
        "10G",
        "<Down>",
        "<Up>",
    ];
    const MARKS: &[&str] = &["<Space>", "<Space>", "3<Space>", "*", "uv", "v", "V", "<C-a>", "<Esc>"];
    const FILES: &[&str] = &[
        "yy",
        "dd",
        "pp",
        "pp",
        "pl",
        "dD",
        "uu",
        "uu",
        "dXy",
        "dXn",
        "dX<Esc>",
        "rx<CR>",
        "r<End>2<CR>",
        "r<Esc>",
        "anew.txt<CR>",
        "asub/in.txt<CR>",
        "abox/<CR>",
        "a<Esc>",
        "cwtaken<CR>",
        "anotes.md<CR>",
        "<C-z>",
    ];
    const FIND: &[&str] = &[
        "/e<CR>",
        "/md<CR>",
        "/*.txt<CR>",
        "/zzz<CR>",
        "/a<Esc>",
        "n",
        "N",
        "?o<CR>",
        "ft<CR>",
        "f*.md<CR>",
        "fo<Esc>",
        "<Esc>",
        "<C-f>deep|<CR>",
        "<C-f>item<Esc>",
    ];
    const VIEW: &[&str] = &[
        "zh", "ss", "sn", "sm", "se", "sr", "zp", "<A-CR>", "J", "K", "w", "<Esc>", "<C-=>", "<C-0>", "<C-r>", "yp", "yn", "g",
        "z", "5",
    ];
    const TABS: &[&str] = &["gn", "gt", "gp", "2gt", "<Esc><Esc>gnq", "<Esc><Esc>gnquq", "<A-1>", "<A-2>"];
    const RUN: &[&str] = &[
        "<C-k><Down><Esc>",
        "<C-k>sort size<CR>",
        "<C-k>set hidden toggle<CR>",
        "<C-k>cd ~/many<CR>",
        "<C-k>cd ~/files<CR>",
        "<C-k>nonsense<CR>",
        "o<Esc>",
        "o<CR>",
        "T",
        "<C-k>rename z.txt<CR>",
        "<C-k>mkdir made<CR>",
    ];
    let mut random = Random(seed);
    let steps = (0..30).map(|_| {
        let group = match random.below(20) {
            0..=7 => MOVES,
            8..=9 => MARKS,
            10..=13 => FILES,
            14 => TABS,
            15..=16 => FIND,
            17..=18 => VIEW,
            _ => RUN,
        };
        // "|" waits: the Rust window keeps an early Enter until there are results, and Qt's drops it.
        random.pick(group).split('|').map(|keys| Step::Keys(keys.to_owned())).collect::<Vec<_>>()
    });
    let steps = steps.collect::<Vec<_>>().concat();
    let open = Some((*random.pick(&["files", "files", "files", "many", "files/alpha", "files/notes.md", "."])).to_owned());
    Script { about: String::new(), config: String::new(), tree: Vec::new(), open, steps, random: true }
}

/// Replaces what may differ between two correct runs: times during the run, and random temporary names.
fn normal(value: Value, run: &[String; 2], temporary: &str) -> Value {
    match value {
        Value::String(text) => Value::String(without_random_names(&without_times(&text, run), temporary)),
        Value::Array(items) => Value::Array(items.into_iter().map(|v| normal(v, run, temporary)).collect()),
        Value::Object(fields) => Value::Object(fields.into_iter().map(|(k, v)| (k, normal(v, run, temporary))).collect()),
        other => other,
    }
}

/// "2026-12-24 17:55" becomes "(now)" if it lies in the run, whose first and last minute have the same form.
fn without_times(text: &str, [since, until]: &[String; 2]) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let is_time = |t: &str| {
            t.bytes().zip(since.bytes()).all(|(c, like)| if like.is_ascii_digit() { c.is_ascii_digit() } else { c == like })
        };
        match rest.split_at_checked(since.len()) {
            Some((time, after)) if is_time(time) && (since.as_str()..=until.as_str()).contains(&time) => {
                out += "(now)";
                rest = after;
            }
            _ => {
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    out
}

/// The first name below the temporary folder is random: "/work/tmp/scout-rename-a1B2c3/names.txt".
fn without_random_names(text: &str, temporary: &str) -> String {
    let mut parts = text.split(temporary);
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let end = part.find(['/', '"', '\'', ' ']).unwrap_or(part.len());
        out += &format!("{temporary}*{}", &part[end..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_times_during_the_run_are_dropped() {
        let run = ["2026-12-24 17:55".to_owned(), "2026-12-24 17:57".to_owned()];
        assert_eq!(without_times("a · 2026-12-24 17:56 · é", &run), "a · (now) · é");
        assert_eq!(without_times("2026-12-24 17:55, 2026-12-24 17:57", &run), "(now), (now)");
        for other in ["2027-01-01 00:00", "2026-12-24 17:58", "2026-12-24 17:54", "2020-03-01 12:00 x"] {
            assert_eq!(without_times(other, &run), other);
        }
    }

    #[test]
    fn random_names_are_dropped() {
        assert_eq!(without_random_names("vi '/w/tmp/r-Ab1/names.txt' /w/tmp/x", "/w/tmp/"), "vi '/w/tmp/*/names.txt' /w/tmp/*");
        assert_eq!(without_random_names("plain", "/w/tmp/"), "plain");
    }
}
