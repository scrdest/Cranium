/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! The checked-in schema has to describe what the loader actually accepts.
//! 
//! This is the regenerate-and-diff job, runnable as a test: it fails when the types and the file
//! disagree, so a field cannot be added without the schema noticing.

#![cfg(feature = "schema")]

use std::path::Path;

use cranium_core::schema::{actionset_schema_json, SCHEMA_PATH};

fn checked_in() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(SCHEMA_PATH);

    // Normalised, so a checkout that stores the file with CRLF still compares equal: the
    // generator writes LF, and the comparison is about content rather than line endings.
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
        .replace("\r\n", "\n")
}

#[test]
fn the_checked_in_schema_matches_the_types() {
    assert_eq!(
        checked_in().trim_end(),
        actionset_schema_json().trim_end(),
        "the schema is stale: run cargo run -p cranium-core --features schema --example actionset_schema",
    );
}

#[test]
fn the_schema_speaks_the_authored_field_names() {
    let schema = actionset_schema_json();

    // The wire names come from the serde attributes, so a schema that showed the Rust names would
    // be describing a file format nobody can write.
    assert!(schema.contains("\"context_fetcher\""));
    assert!(!schema.contains("context_fetcher_name"));
    assert!(schema.contains("\"consideration\""));
    assert!(schema.contains("\"curve\""));
}

#[test]
fn parameters_are_described_as_a_free_form_map() {
    let schema = actionset_schema_json();

    // Parameters are authored per pack, so the schema says "an object of small literals" rather
    // than pretending to know which keys a Consideration reads.
    assert!(schema.contains("additionalProperties"));
}

#[test]
fn the_schema_is_canonical() {
    // Deterministic bytes: the same types always produce the same text.
    assert_eq!(actionset_schema_json(), actionset_schema_json());

    // Keys are sorted at every level, which is what keeps the checked-in file stable under
    // feature unification - another crate in the build can turn on `preserve_order` in schemars,
    // and without sorting the same types would emit the same schema in a different order.
    let value: serde_json::Value =
        serde_json::from_str(&actionset_schema_json()).expect("the schema should be valid JSON")
    ;

    let properties = value["properties"]
        .as_object()
        .expect("the root should describe its properties")
    ;

    let keys: Vec<&str> = properties.keys().map(|key| key.as_str()).collect();
    let mut sorted = keys.clone();
    sorted.sort();

    assert_eq!(keys, sorted, "the root properties should be sorted");
}
