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
