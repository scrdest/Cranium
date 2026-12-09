/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! Writes the JSON Schema for authored ActionSet content.
//! 
//! Run it with:
//! 
//! ```text
//! cargo run -p cranium-core --features schema --example actionset_schema
//! ```
//! 
//! The output is checked in, and `tests/schema.rs` fails when the file and the types disagree, so
//! the schema cannot drift away from what the loader actually accepts.

use std::path::Path;

fn main() {
    // Canonical output, so the bytes do not depend on which features this build happened to
    // enable. `cranium_core::schema` explains why that matters.
    let json = cranium_core::schema::actionset_schema_json();

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(cranium_core::schema::SCHEMA_PATH);
    let directory = path.parent().expect("the schema path has a parent");

    std::fs::create_dir_all(directory).expect("the schema directory should be creatable");
    std::fs::write(&path, json).expect("the schema should be writable");

    println!("wrote {}", path.display());
}
