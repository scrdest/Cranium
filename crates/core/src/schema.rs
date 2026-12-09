/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! The JSON Schema for authored ActionSet content.
//! 
//! The schema exists so an editor can validate a pack before the loader ever sees it, which means
//! it has to describe the *file format* rather than the Rust structs. That works because the
//! derives read the same `serde` attributes the loader does: fields appear under their authored
//! names (`context_fetcher`, `consideration`, `curve`), `version` is optional with a default of 1,
//! and `params` is an open map of small literals rather than a fixed set of keys.
//! 
//! One wrinkle is worth stating, because it is the reason this module exists rather than the
//! generator calling `schema_for!` directly. `schemars` builds its schema out of whichever map
//! implementation it was compiled with, and whether that map preserves insertion order depends on
//! a feature that *any* crate in the build can switch on. Feature unification then makes the same
//! types emit the same schema with different key ordering depending on what else was compiled - so
//! a checked-in file would change bytes for reasons that have nothing to do with content. Sorting
//! the keys here removes that variable, which is what makes the file worth checking in at all.

use alloc::string::String;
use alloc::vec::Vec;

/// The ActionSet JSON Schema, with every object's keys sorted.
/// 
/// Canonical on purpose: two builds that enable different features still produce identical bytes.
pub fn actionset_schema_json() -> String {
    let schema = schemars::schema_for!(crate::actionset::ActionSetRaw);

    let mut value = serde_json::to_value(&schema).expect("a schema should convert to a JSON value");

    sort_keys(&mut value);

    let mut json = serde_json::to_string_pretty(&value)
        .expect("a JSON value should serialize")
    ;

    json.push('\n');

    json
}

/// Sorts object keys in place, recursively.
/// 
/// Arrays keep their order: `required` and `anyOf` carry meaning in their sequence, and sorting
/// them would change what the schema says.
fn sort_keys(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            let mut entries: Vec<(String, serde_json::Value)> =
                map.clone().into_iter().collect()
            ;

            entries.sort_by(|left, right| left.0.cmp(&right.0));

            map.clear();

            for (key, mut entry) in entries {
                sort_keys(&mut entry);
                map.insert(key, entry);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items.iter_mut() {
                sort_keys(item);
            }
        }
        _ => {}
    }
}

/// The name the schema is checked in under, relative to the crate root.
pub const SCHEMA_PATH: &str = "schema/actionset.schema.json";
