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
/// Any other vectors: `TOML_PATCH_VECTORS=<files, comma separated>` with what generate.mjs or record.mjs wrote for
/// more seeds.
#[test]
#[ignore]
fn more_vectors() {
    let files = std::env::var("TOML_PATCH_VECTORS").unwrap();
    files.split(',').for_each(check);
}
