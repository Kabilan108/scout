//! Names, matching, fuzzy scores and skipped folders against the Qt build's answers. Owner: C2.

use std::ffi::OsStr;
use std::path::Path;

use scout_core::entry::{FileEntry, permission_string};
use scout_core::finder::skips;
use scout_core::fuzzy::fuzzy_match;
use scout_core::listing::{SortKey, ViewOptions, natural_compare, sort_entries};
use scout_core::matcher::NameMatcher;
use serde_json::Value;

fn golden(topic: &str) -> Value {
    let path = format!("{}/../../golden/{topic}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn rows(value: &Value) -> &[Value] {
    let rows = value.as_array().unwrap();
    assert!(!rows.is_empty());
    rows
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

#[test]
fn names_compare_as_in_qt() {
    for row in rows(&golden("naming")["compare"]) {
        let ours = natural_compare(OsStr::new(text(&row[0])), OsStr::new(text(&row[1])));
        assert_eq!(ours, row[2].as_i64().unwrap().cmp(&0), "{row}");
    }
}

#[test]
fn listings_sort_as_in_qt() {
    let naming = golden("naming");
    let entries: Vec<FileEntry> = rows(&naming["entries"])
        .iter()
        .map(|e| FileEntry {
            name: text(&e["name"]).into(),
            is_dir: e["dir"].as_bool().unwrap(),
            size: e["size"].as_u64().unwrap(),
            mtime: e["mtime"].as_i64().unwrap(),
            ..Default::default()
        })
        .collect();
    for row in rows(&naming["sorted"]) {
        let keys = [SortKey::Name, SortKey::Size, SortKey::Modified, SortKey::Extension];
        let options = ViewOptions {
            sort: keys[usize::try_from(row["key"].as_u64().unwrap()).unwrap()],
            reverse: row["reverse"].as_bool().unwrap(),
            dirs_first: row["dirs_first"].as_bool().unwrap(),
            show_hidden: false,
        };
        let mut sorted = entries.clone();
        sort_entries(&mut sorted, options);
        let ours: Vec<&str> = sorted.iter().map(|e| e.name.to_str().unwrap()).collect();
        assert_eq!(ours, rows(&row["names"]).iter().map(text).collect::<Vec<_>>(), "{options:?}");
    }
}

#[test]
fn permissions_read_as_in_qt() {
    for row in rows(&golden("naming")["permissions"]) {
        assert_eq!(permission_string(u32::try_from(row[0].as_u64().unwrap()).unwrap()), text(&row[1]));
    }
}

#[test]
fn patterns_match_as_in_qt() {
    for row in rows(&golden("matching")) {
        let (matcher, name) = (NameMatcher::new(text(&row["pattern"])), text(&row["name"]));
        assert_eq!(matcher.is_glob(), row["glob"], "{row}");
        let units = |part: &str| part.encode_utf16().count();
        let ours = matcher.find(name).map_or((0, 0), |at| (units(&name[..at.start]), units(&name[at])));
        assert_eq!(serde_json::json!([ours.0, ours.1]), serde_json::json!([row["start"], row["length"]]), "{row}");
    }
}

#[test]
fn fuzzy_scores_match_qt() {
    for row in rows(&golden("fuzzy")) {
        let path = text(&row["path"]);
        let Some(ours) = fuzzy_match(text(&row["query"]), path) else {
            assert!(row["score"].is_null(), "{row}");
            continue;
        };
        assert_eq!(row["score"], ours.score, "{row}");
        assert!(ours.positions.is_sorted_by(|a, b| a < b), "{row}");
        assert!(ours.positions.last().is_none_or(|last| *last < path.chars().count()), "{row}");
        let mut unit = 0;
        let mut units = Vec::new();
        for (index, c) in path.chars().enumerate() {
            if ours.positions.contains(&index) {
                units.extend(unit..unit + c.len_utf16());
            }
            unit += c.len_utf16();
        }
        assert_eq!(row["positions"], serde_json::json!(units), "{row}");
    }
}

#[test]
fn the_same_folders_are_skipped_as_in_qt() {
    for row in rows(&golden("skipped_folders")) {
        assert_eq!(skips(Path::new(text(&row[0]))), row[1].as_bool().unwrap(), "{row}");
    }
}
