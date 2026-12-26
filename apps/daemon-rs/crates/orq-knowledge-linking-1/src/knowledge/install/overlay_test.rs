//! Port of apps/daemon/src/knowledge/install/overlay.test.ts
//!
//! The shipped myKG prompt overlay: package paths, the trailing headers myKG appends blocks after, and the all-or-nothing copy rules.
use super::*;
use crate::knowledge::install::pins::MYKG_LINE;
use crate::knowledge::install::testing::MYKG_0_4_PROMPT_FILES;
use rt::testing::temp_dir;

/// the 0.4 overlay replaces the domain-specific prompts, all of them files myKG 0.4 ships
#[rt::test]
async fn overlaid_files() {
    let files = overlay_files(MYKG_LINE, None).await.unwrap();
    assert_eq!(
        files,
        [
            "normalize/system.txt",
            "pass1/system.txt",
            "pass2/system.txt",
            "schema_merge/harmonize_system.txt",
            "schema_merge/merge_harmonize_system.txt",
            "schema_merge/merge_quality_system.txt",
            "schema_merge/quality_system.txt",
        ]
    );
    for file in &files {
        assert!(MYKG_0_4_PROMPT_FILES.contains(&file.as_str()), "{file}");
    }
    // feedback/user_template.txt is the one prompt myKG `.format()`s: never overlaid.
    assert!(!files.iter().any(|file| file.starts_with("feedback/")));
}

/// the overlay retains the headers myKG appends its input blocks after
#[rt::test]
async fn trailing_headers() {
    for (file, header) in [
        ("pass1/system.txt", "## SOURCE TEXT"),
        ("schema_merge/quality_system.txt", "## SCHEMA:"),
        ("schema_merge/merge_quality_system.txt", "## SCHEMA:"),
    ] {
        let text = fs::read_file_to_string(&path::join(&[&MYKG_PROMPTS_ROOT, MYKG_LINE, file])).await.unwrap();
        assert_eq!(str16::trim_end(&text).split('\n').next_back(), Some(header), "{file}");
    }
}

/// apply refuses a package without a target file and copies nothing; then copies every file
#[rt::test]
async fn apply_is_all_or_nothing() {
    let root = temp_dir("orq-kg-overlay-");
    let prompts = root.join("prompts");
    let files = overlay_files(MYKG_LINE, None).await.unwrap();
    for file in files.iter().filter(|name| *name != "pass2/system.txt") {
        root.write(&format!("prompts/{file}"), "UPSTREAM\n");
    }
    let refused = apply_overlay(MYKG_LINE, &prompts, None).await.unwrap_err();
    assert!(refused.message().contains("no prompts/pass2/system.txt"), "{refused}");
    let untouched = fs::read_file_to_string(&root.join("prompts/pass1/system.txt")).await.unwrap();
    assert_eq!(untouched, "UPSTREAM\n", "nothing was copied");
    assert!(!overlay_applied(MYKG_LINE, &prompts, None).await.unwrap());

    root.write("prompts/pass2/system.txt", "UPSTREAM\n");
    assert_eq!(apply_overlay(MYKG_LINE, &prompts, None).await.unwrap(), files);
    assert!(overlay_applied(MYKG_LINE, &prompts, None).await.unwrap());
    apply_overlay("9.9", &prompts, None).await.unwrap_err();
}

/// the digest covers paths and bytes
#[rt::test]
async fn digest_covers_paths_and_bytes() {
    let root = temp_dir("orq-kg-overlay-digest-");
    let digest = async || overlay_digest("1.0", Some(root.path())).await.unwrap();
    let file = root.write("1.0/a/x.txt", "one");
    let first = digest().await;
    assert!(rt::re!(r"^[0-9a-f]{64}$").test(&first));
    root.write("1.0/a/x.txt", "two");
    let second = digest().await;
    assert_ne!(second, first);
    fs::unlink(&file).await.unwrap();
    root.write("1.0/a/y.txt", "two");
    assert_ne!(digest().await, second);
}
