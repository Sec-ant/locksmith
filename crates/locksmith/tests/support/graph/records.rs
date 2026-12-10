//! Exact record oracles for generated locks. A missing empty table and an
//! explicit empty table are equivalent, but every retained record is compared.
use serde_json::{Map, Value};

fn table<'a>(doc: &'a Value, section: &str) -> Option<&'a Map<String, Value>> {
    doc.get(section)
        .map(|value| value.as_object().expect("graph record table"))
}

pub(super) fn assert_graph_records(actual: &Value, expected: &Value) {
    let empty = Map::new();
    for section in ["importers", "packages", "snapshots"] {
        assert_eq!(
            table(actual, section).unwrap_or(&empty),
            table(expected, section).unwrap_or(&empty),
            "{section}: complete graph records"
        );
    }
}
