//! Every recorded and generated vector (tests/oracle) against the published package's answers.
mod common;
use common::check;

fn golden(name: &str) {
    check(&format!("{}/tests/golden/{name}.json", env!("CARGO_MANIFEST_DIR")));
}

#[test]
fn package_suite_parse() {
    golden("suite-parse");
}
#[test]
fn package_suite_stringify() {
    golden("suite-stringify");
}
#[test]
fn generated_parse() {
    golden("corpus-parse");
}
#[test]
fn generated_stringify() {
    golden("corpus-stringify");
}
#[test]
fn detected_formats() {
    golden("corpus-detect");
}
#[test]
fn package_suite_patch() {
    golden("suite-patch");
}
#[test]
fn package_suite_document() {
    golden("suite-document");
}
#[test]
fn generated_patch() {
    golden("corpus-patch");
}
#[test]
fn generated_document() {
    golden("corpus-document");
}
#[test]
fn package_fuzzers() {
    golden("fuzz-patch");
}
#[test]
fn daemon_edits() {
    golden("daemon-edits");
}
/// Any other vectors: `TOML_PATCH_VECTORS=<files, comma separated>` with what generate.mjs or record.mjs wrote for
/// more seeds.
#[test]
#[ignore = "needs TOML_PATCH_VECTORS"]
fn more_vectors() {
    let files = std::env::var("TOML_PATCH_VECTORS").unwrap();
    files.split(',').for_each(check);
}
