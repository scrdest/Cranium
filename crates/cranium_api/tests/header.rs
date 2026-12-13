/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/

//! The checked-in C header has to describe the FFI surface that actually exists.
//! 
//! This is the regenerate-and-diff job for [`exports/cranium.h`], the same shape as the ActionSet
//! schema check: it fails when the exports and the header disagree, so a new entry point cannot be
//! added without the header noticing.
//! 
//! Run with `CRANIUM_UPDATE_HEADER=1` to write the file instead of comparing. The header is an
//! artefact of the source rather than a source file, so regeneration is the only correct edit.

use std::path::{Path, PathBuf};

use cbindgen::Config;

/// Where the header lives, relative to this crate.
const HEADER_PATH: &str = "../../exports/cranium.h";

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn header_path() -> PathBuf {
    crate_dir().join(HEADER_PATH)
}

fn generate() -> String {
    let config = Config::from_root_or_default(crate_dir());

    let bindings = cbindgen::Builder::new()
        .with_crate(crate_dir())
        .with_config(config)
        .generate()
        .expect("cbindgen should parse the crate");

    let mut buffer = Vec::new();

    bindings.write(&mut buffer);

    String::from_utf8(buffer).expect("cbindgen emits UTF-8")
}

/// Normalised, so a checkout that stores the file with other line endings still compares equal:
/// the comparison is about content rather than endings.
fn normalise(text: &str) -> String {
    text.replace("\r\n", "\n")
}

#[test]
fn the_checked_in_header_matches_the_ffi_surface() {
    let generated = normalise(&generate());
    let path = header_path();

    if std::env::var("CRANIUM_UPDATE_HEADER").is_ok() {
        // cbindgen's `line_endings` setting does not reach the output through the in-memory writer -
        // it emits LF regardless - so the repository's endings are applied here. The comparison below
        // normalises, so a file committed with either ending still passes.
        std::fs::write(&path, generated.replace('\n', "\r\n"))
            .unwrap_or_else(|error| panic!("cannot write {}: {error}", path.display()));
        return;
    }

    let checked_in = normalise(
        &std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display())),
    );

    assert_eq!(
        checked_in.trim_end(),
        generated.trim_end(),
        "the header is stale: run CRANIUM_UPDATE_HEADER=1 cargo test -p cranium-api --test header",
    );
}

/// Named in the failure message above, so it has to be the path the generator actually writes.
#[test]
fn the_header_path_points_at_an_existing_directory() {
    let path = header_path();

    assert!(
        Path::new(path.parent().expect("the header path has a parent"))
            .is_dir(),
        "{} is not a directory",
        path.display()
    );
}
