//! Port of packages/config/src/repo-identities.test.ts
use crate::config_pkg::{RepoIdentitiesFile, is_repo_icon_file_name, parse_repo_identities_config, repo_icon_file_of_entry, repo_icons_dir, repo_identities_path};
use rt::json::{self, Value};
use rt::re;
use serde_json::json;

fn with(mut value: Value, overrides: Value) -> Value {
    json::spread(value.as_object_mut().unwrap(), &overrides);
    value
}
fn without(mut value: Value, key: &str) -> Value {
    json::delete(value.as_object_mut().unwrap(), key);
    value
}
fn record(overrides: Value) -> Value {
    let record = json!({
        "repoKey": "github.com/acme/site",
        "label": "Acme site",
        "icon": { "kind": "emoji", "value": "🦷" },
        "updatedAt": "2026-10-18T10:00:00.000Z"
    });
    with(record, overrides)
}
fn image(overrides: Value) -> Value {
    let image = json!({
        "kind": "image",
        "file": "0b7c1e2a-55aa-4f00-9e51-0c1d2e3f4a5b.png",
        "contentType": "image/png",
        "version": "abc123"
    });
    with(image, overrides)
}
fn read(raw: Value) -> RepoIdentitiesFile {
    parse_repo_identities_config(&raw).unwrap()
}

/// the store and its icons live beside the other daemon-owned indexes
#[test]
fn the_store_and_its_icons_live_beside_the_other_indexes() {
    assert_eq!(repo_identities_path("/srv/orq"), "/srv/orq/daemon/repo-identities.json");
    assert_eq!(repo_icons_dir("/srv/orq"), "/srv/orq/daemon/repo-icons");
}

/// a well-formed store round-trips unchanged
#[test]
fn a_well_formed_store_round_trips() {
    let favicon = json!({ "file": "f00d.ico", "contentType": "image/x-icon", "source": { "kind": "favicon", "domain": "acme.com" } });
    let identities = json!([
        record(json!({})),
        without(record(json!({ "repoKey": "github.com/acme/api", "icon": image(json!({})) })), "label"),
        record(json!({ "repoKey": "bitbucket.org/acme/web", "icon": image(favicon) })),
        without(record(json!({ "repoKey": "gitlab.com/acme/docs" })), "icon")
    ]);
    let file = read(json!({ "version": 1, "identities": identities }));
    assert_eq!(json::to_value(&file.identities), identities);
    assert_eq!((file.version, file.rejected.len(), file.extra.len()), (1, 0, 0));
}

/// unknown fields survive, at every level
#[test]
fn unknown_fields_survive_at_every_level() {
    let source = json!({ "kind": "favicon", "domain": "acme.com", "fetchedAt": "x" });
    let entry = record(json!({ "pinnedColor": "teal", "icon": image(json!({ "dominant": "#fff", "source": source })) }));
    let parsed = read(json!({ "version": 1, "identities": [entry], "later": { "a": 1 } }));
    assert_eq!(json::to_value(&parsed.identities), json!([entry]));
    assert_eq!(Value::Object(parsed.extra), json!({ "later": { "a": 1 } }));
}

/// bad entries are set aside one by one, verbatim; the rest loads
#[test]
fn bad_entries_are_set_aside_verbatim() {
    let icon = |icon: Value| record(json!({ "icon": icon }));
    let bad = [
        record(json!({ "repoKey": "" })),
        record(json!({ "repoKey": 5 })),
        record(json!({ "updatedAt": "soon" })),
        record(json!({ "label": "" })),
        icon(json!({ "kind": "lucide", "name": "git-branch" })),
        icon(json!({ "kind": "emoji", "value": "" })),
        icon(image(json!({ "file": "../keys/id_ed25519" }))),
        icon(image(json!({ "file": "a/b.png" }))),
        icon(image(json!({ "file": "..png" }))),
        icon(image(json!({ "file": "Icon.PNG" }))),
        icon(image(json!({ "file": "abc.gif" }))),
        icon(image(json!({ "contentType": "text/html" }))),
        icon(image(json!({ "version": "" }))),
        icon(image(json!({ "source": { "kind": "url", "href": "https://x" } }))),
        json!(42),
        json!(null),
        json!("github.com/acme/site"),
    ];
    let keep = record(json!({ "repoKey": "github.com/acme/keep" }));
    let identities: Vec<Value> = [keep.clone()].into_iter().chain(bad.clone()).collect();
    let parsed = read(json!({ "version": 1, "identities": identities }));
    assert_eq!(json::to_value(&parsed.identities), json!([keep]));
    assert_eq!(parsed.rejected, bad);
}

/// a repeated repoKey: the first record is the identity, the later one is kept aside
#[test]
fn a_repeated_repo_key_keeps_the_first() {
    let first = record(json!({}));
    let second = record(json!({ "label": "Other" }));
    let parsed = read(json!({ "version": 1, "identities": [first, second] }));
    assert_eq!(json::to_value(&parsed.identities), json!([first]));
    assert_eq!(parsed.rejected, [second]);
}

/// a missing list or version reads as an empty version-1 store
#[test]
fn a_missing_list_or_version_reads_as_empty() {
    assert_eq!(read(json!({})), RepoIdentitiesFile { version: 1, ..Default::default() });
}

/// a broken outer shape throws, so the daemon moves the file aside
#[test]
fn a_broken_outer_shape_throws() {
    for raw in [json!(null), json!(42), json!("x"), json!([]), json!({ "version": 2, "identities": [] }), json!({ "version": 1, "identities": {} })] {
        let error = parse_repo_identities_config(&raw).unwrap_err();
        assert!(re!(r"repo identities file").test(error.message()), "{raw}: {}", error.message());
    }
}

/// icon file names are generated ids only
#[test]
fn icon_file_names_are_generated_ids_only() {
    for ok in ["abc.png", "0b7c1e2a-55aa.jpg", "x.webp", "y.svg", "z.ico"] {
        assert!(is_repo_icon_file_name(ok), "{ok}");
    }
    let long = "a".repeat(200) + ".png";
    for bad in ["", ".png", "..", "a.PNG", "a.jpeg", "a/b.png", "a\\b.png", "a.png.tmp", " a.png", "a..png", &long] {
        assert!(!is_repo_icon_file_name(bad), "{bad}");
    }
    // The TS test's `5`: what a raw entry may hold.
    assert_eq!(repo_icon_file_of_entry(&record(json!({ "icon": { "file": 5 } }))), None);
}

/// repoIconFileOfEntry reads a well-formed file name off any entry, rejected ones included
#[test]
fn repo_icon_file_of_entry_reads_any_entry() {
    assert_eq!(repo_icon_file_of_entry(&record(json!({ "icon": { "kind": "future", "file": "abc.png" } }))).as_deref(), Some("abc.png"));
    assert_eq!(repo_icon_file_of_entry(&record(json!({ "icon": { "kind": "image", "file": "../x.png" } }))), None);
    assert_eq!(repo_icon_file_of_entry(&record(json!({}))), None);
    assert_eq!(repo_icon_file_of_entry(&json!(null)), None);
    assert_eq!(repo_icon_file_of_entry(&json!("x")), None);
}
