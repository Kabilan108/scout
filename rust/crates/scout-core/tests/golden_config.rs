//! Config, keys and actions against the Qt build's answers in rust/golden.

use std::collections::BTreeSet;
use std::path::Path;

use scout_core::keymap::{self, KeyMap, KeyResult};
use scout_core::theme::{self, Palette};
use scout_core::{actions, commands, config};
use serde_json::{Value, json};

const HOME: &str = "/home/you";

fn golden(topic: &str) -> Value {
    let path = format!("{}/../../golden/{topic}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn rows(topic: &str) -> Vec<Value> {
    let Value::Array(rows) = golden(topic) else { panic!("{topic} is not a list") };
    assert!(!rows.is_empty());
    rows
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().unwrap().iter().map(|s| text(s).to_owned()).collect()
}

fn defaults() -> KeyMap {
    let mut keys = KeyMap::default();
    for (sequence, command, description) in commands::default_bindings(Path::new("/home/you/Downloads")) {
        keys.bind(&sequence, &command, &description, false);
    }
    keys
}

#[test]
fn default_bindings_match_qt() {
    let keys = defaults();
    let ours = keys.bindings().map(
        |b| json!({"keys": b.keys, "command": b.command, "description": b.description, "display": keymap::display(&b.keys)}),
    );
    assert_eq!(ours.collect::<Vec<_>>(), rows("bindings"));
}

#[test]
fn shortest_keys_match_qt() {
    let keys = defaults();
    for row in rows("shortest_keys") {
        assert_eq!(keys.keys_for(text(&row[0])), text(&row[1]), "{row}");
    }
}

#[test]
fn splitting_and_quoting_match_qt() {
    for row in rows("split") {
        assert_eq!(commands::split(text(&row["line"])), strings(&row["words"]), "{row}");
        assert_eq!(commands::quote(text(&row["line"])), text(&row["quoted"]), "{row}");
    }
}

#[test]
fn key_sequences_match_qt() {
    for row in rows("key_sequences") {
        let tokens = keymap::parse_sequence(text(&row["sequence"]));
        let valid: Vec<bool> = tokens.iter().map(|t| keymap::is_valid_token(t)).collect();
        assert_eq!(
            json!([tokens, valid, keymap::display(&tokens)]),
            json!([row["tokens"], row["valid"], row["display"]]),
            "{row}"
        );
    }
}

#[test]
fn key_feeds_match_qt() {
    let plain = defaults();
    let mut overlapping = plain.clone();
    overlapping.bind("g", "top", "Overlap", true);
    overlapping.bind("yyy", "cut", "Longer", true);
    for row in rows("key_feeds") {
        let mut map = if row["overlap"] == true { overlapping.clone() } else { plain.clone() };
        for step in row["steps"].as_array().unwrap() {
            let (kind, command, count, keys) = match map.feed(text(&step["token"])) {
                KeyResult::None => ("none", String::new(), None, vec![]),
                KeyResult::Pending => ("pending", String::new(), None, vec![]),
                KeyResult::Command { command, count, keys } => ("command", command, count, keys),
            };
            // While keys are pending, the count is part of `display`.
            let count = if kind == "pending" { step["count"].clone() } else { json!(count.unwrap_or(0)) };
            let mut next = Vec::new();
            if !map.pending_keys().is_empty() {
                next.extend(map.continuations().iter().map(|c| json!({"key": c.key, "label": c.label, "prefix": c.is_prefix})));
            }
            let ours = json!({
                "token": step["token"], "kind": kind, "command": command, "count": count, "keys": keys,
                "pending": map.is_pending(), "ambiguous": map.has_ambiguous_exact(), "display": map.pending_display(),
                "continuations": next,
            });
            assert_eq!(&ours, step);
        }
        let (command, count) = match map.flush() {
            KeyResult::Command { command, count, .. } => (command, count.unwrap_or(0)),
            _ => (String::new(), 0),
        };
        assert_eq!(json!([command, count]), json!([row["flush"], row["flush_count"]]), "{row}");
        assert!(!map.is_pending());
    }
}

#[test]
fn options_match_qt() {
    for row in rows("options") {
        let (name, value) = (text(&row["name"]), text(&row["value"]));
        let problem = config::check_option(name, value).unwrap_or_default();
        // The one option the Qt build doesn't have.
        assert_eq!(problem.replace(", editor, diagnostics", ", editor"), text(&row["problem"]), "{row}");
        assert_eq!(config::parse_option(name, value).err().unwrap_or_default(), problem, "{row}");
    }
}

#[test]
fn configs_match_qt() {
    for row in rows("configs") {
        let report = config::analyze(text(&row["text"]), &defaults(), Path::new(HOME));
        let lines: Vec<Value> = report.lines.iter().map(|l| json!({"number": l.number, "text": l.text, "run": l.run})).collect();
        let printed = report.format(Path::new("/home/you/.config/scout/scout.conf"));
        let ours = json!({
            "text": row["text"], "lines": lines, "errors": report.errors, "notes": report.notes, "report": printed,
        });
        assert_eq!(ours, row);
    }
}

#[test]
fn action_lines_match_qt() {
    for row in rows("actions") {
        let (a, problem) = actions::parse(&commands::split(text(&row["line"])), Path::new(HOME));
        let command: Vec<_> = a.command.iter().map(|word| word.to_str().unwrap()).collect();
        let ours = json!({
            "line": row["line"], "problem": problem.unwrap_or_default(), "name": a.name, "label": a.label,
            "icon": a.icon.unwrap_or_default(), "files_only": a.files_only, "confirm": a.confirm,
            "copy_output": a.copy_output, "command": command,
        });
        assert_eq!(ours, row);
    }
}

#[test]
fn menu_lines_match_qt() {
    let names = BTreeSet::from(["share".to_owned()]);
    for row in rows("menus") {
        let problem = actions::check_menu(&strings(&row["items"]), &names).unwrap_or_default();
        assert_eq!(problem, text(&row["problem"]), "{row}");
    }
}

fn check_palette(ours: &Palette, theirs: &Value) {
    let colors = json!({
        "base": ours.base.to_string(), "mantle": ours.mantle.to_string(), "crust": ours.crust.to_string(),
        "surface": ours.surface.to_string(), "overlay": ours.overlay.to_string(), "text": ours.text.to_string(),
        "subtext": ours.subtext.to_string(), "muted": ours.muted.to_string(), "accent": ours.accent.to_string(),
        "red": ours.red.to_string(), "green": ours.green.to_string(), "yellow": ours.yellow.to_string(),
        "orange": ours.orange.to_string(), "magenta": ours.magenta.to_string(), "cyan": ours.cyan.to_string(),
    });
    assert_eq!(colors, theirs["colors"], "{}", ours.name);
    let rest = json!([
        ours.name,
        ours.dark,
        ours.search_tint(ours.base).to_string(),
        ours.badge_tint(ours.base, ours.accent).to_string()
    ]);
    assert_eq!(rest, json!([theirs["name"], theirs["dark"], theirs["search_tint"], theirs["badge_tint"]]));
    let roles = theirs["roles"].as_array().unwrap();
    assert_eq!(ours.text_roles().len(), roles.len());
    for (role, row) in ours.text_roles().iter().zip(roles) {
        assert_eq!(json!([role.name, role.fg.to_string(), role.bg.to_string()]), json!([row["name"], row["fg"], row["bg"]]));
        let ratio = theme::contrast(role.fg, role.bg);
        assert!((ratio - row["contrast"].as_f64().unwrap()).abs() < 1e-6, "{}: {ratio}, Qt {row}", ours.name);
    }
}

#[test]
fn palettes_match_qt() {
    let all = golden("palettes");
    check_palette(&Palette::mocha(), &all["mocha"]);
    check_palette(&Palette::latte(), &all["latte"]);
    for row in all["base16"].as_array().unwrap() {
        check_palette(&Palette::from_base16(&row["scheme"].to_string(), "Test").unwrap(), &row["palette"]);
    }
}
