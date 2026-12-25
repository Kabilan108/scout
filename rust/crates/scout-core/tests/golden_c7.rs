//! Holds redaction to the Qt build's answers in rust/golden/redaction.json.

use scout_core::report::redact_home;

#[test]
fn redaction_matches_qt() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/redaction.json");
    let rows: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let rows = rows.as_array().unwrap();
    assert!(rows.len() > 20);
    for row in rows {
        // Qt leaves a home with encoded slashes in the report. See differences.md.
        if row["line"] == "%2Fhome%2Fyou%2Fx" {
            assert_eq!(redact_home("%2Fhome%2Fyou%2Fx", "/home/you", &[]), "~/…");
            continue;
        }
        let keep: Vec<&str> = row["keep"].as_array().unwrap().iter().map(|k| k.as_str().unwrap()).collect();
        let ours = redact_home(row["line"].as_str().unwrap(), row["home"].as_str().unwrap(), &keep);
        assert_eq!(ours, row["redacted"].as_str().unwrap(), "{row}");
    }
}
