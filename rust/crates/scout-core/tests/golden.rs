//! Holds scout-core to the Qt build's answers in rust/golden. Each owner adds tests in golden_<topic>.rs.

use scout_core::commands::COMMANDS;
use serde_json::Value;

fn golden(topic: &str) -> Value {
    let path = format!("{}/../../golden/{topic}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn the_command_table_matches_qt() {
    let theirs = golden("commands");
    let ours: Vec<Value> = COMMANDS
        .iter()
        .map(|c| serde_json::json!({"name": c.name, "description": c.description, "usage": c.usage, "requires_args": c.requires_args}))
        .collect();
    assert_eq!(theirs, Value::Array(ours));
}

#[test]
fn file_types_match_qt() {
    let data = std::env::var_os("SCOUT_MIME_DIR").expect("SCOUT_MIME_DIR names shared-mime-info's share folder");
    let db = scout_core::mime::MimeDatabase::load(&[data.into()]);
    let mut wrong = Vec::new();
    for row in golden("mime").as_array().unwrap() {
        let name = row["name"].as_str().unwrap();
        let ours = db.for_path(std::path::Path::new("/nonexistent").join(name).as_path());
        let mut parents = db.ancestors(&ours.name);
        let mut theirs: Vec<String> = row["parents"].as_array().unwrap().iter().map(|p| p.as_str().unwrap().into()).collect();
        parents.sort();
        theirs.sort();
        if ours.name != row["mime"] || ours.comment != row["comment"] || parents != theirs {
            wrong.push(format!("{name}: {ours:?} {parents:?}, Qt {row}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn urls_and_sizes_match_qt() {
    use scout_core::{clipboard, entry};
    for row in golden("clipboard").as_array().unwrap() {
        let paths = row["paths"].as_array().unwrap();
        let urls: Vec<String> = paths.iter().map(|p| clipboard::file_url(std::path::Path::new(p.as_str().unwrap()))).collect();
        assert_eq!(row["formats"]["text/uri-list"].as_str().unwrap().split_terminator("\r\n").collect::<Vec<_>>(), urls);
        for (url, path) in urls.iter().zip(paths) {
            assert_eq!(clipboard::path_from_url(url).unwrap().to_str(), path.as_str());
        }
    }
    for row in golden("naming")["sizes"].as_array().unwrap() {
        assert_eq!(entry::human_size(row[0].as_f64().unwrap() as u64), row[1].as_str().unwrap());
    }
}
