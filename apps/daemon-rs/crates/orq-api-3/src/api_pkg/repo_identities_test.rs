//! Port of packages/api/src/repo-identities.test.ts (`NOT_PORTED.md`: the check without `Intl.Segmenter`)
use super::*;

const FAMILY: &str = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
const COUPLE: &str = "\u{1F469}\u{200D}\u{2764}\u{FE0F}\u{200D}\u{1F468}";
const ENGLAND: &str = "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}";
const FLAG: &str = "\u{1F1F5}\u{1F1E6}";
const KEYCAP: &str = "\u{31}\u{FE0F}\u{20E3}";

const CASES: &[(&str, bool)] = &[
    ("🦝", true),
    (FAMILY, true),
    (COUPLE, true),
    (ENGLAND, true),
    (FLAG, true),
    (KEYCAP, true),
    ("👍🏽", true),
    ("", false),
    ("a", false),
    ("a🦝", false),
    ("🦝\u{20}", false),
    ("🦝\u{0}", false),
];

/// isSingleEmoji: accepts exactly one emoji grapheme
#[test]
fn accepts_exactly_one_emoji_grapheme() {
    for (value, expected) in CASES {
        assert_eq!(is_single_emoji(value), *expected, "{value:?}");
    }
    assert!(!is_single_emoji("🦝🦝"));
}

/// isSingleEmoji: the refusals of "falls back to a conservative check instead of throwing", which the segmenter gives too
#[test]
fn refuses_whitespace_and_runs_of_emoji() {
    assert!(!is_single_emoji("🦝\u{2003}"), "no whitespace of any kind");
    assert!(!is_single_emoji(&"🦝".repeat(11)), "too many code points (and bytes)");
    assert!(!is_single_emoji(&"©".repeat(11)), "too many code points within the byte cap");
}

/// Not in the TS suite: every refusal of a repo key and a label, in TS's order; limits count UTF-16 units.
#[test]
fn repo_keys_and_labels_are_refused_for_the_reason_ts_gives() {
    const SHAPE: &str = "The repo key must look like host/owner/repo.";
    const PATH: &str = "The repo key may not be a path.";
    const SPACE: &str = "The repo key may not contain whitespace or control characters.";
    for (key, problem) in [
        ("", Some("The repo key is empty.")),
        (&"é".repeat(513), Some("The repo key is too long.")),
        ("github.com/a b/c", Some(SPACE)),
        ("github.com/a\u{a0}/c", Some(SPACE)),
        ("github.com/É/b", Some("The repo key must be lowercase.")),
        ("c:/a/b", Some(PATH)),
        ("/a/b/c", Some(PATH)),
        ("a\\b/c/d", Some(PATH)),
        ("a/b", Some(SHAPE)),
        ("a/../b", Some(SHAPE)),
        ("a/b/c/", Some(SHAPE)),
        ("é/ß/ı", None),
    ] {
        assert_eq!(repo_key_problem(key).as_deref(), problem, "{key}");
    }
    assert_eq!(normalize_repo_label(Some(" \u{feff} ")), None);
    assert_eq!(normalize_repo_label(Some(" a ")).as_deref(), Some("a"));
    assert_eq!(repo_label_problem(&"🦝".repeat(40)), None);
    assert_eq!(repo_label_problem(&"🦝".repeat(41)).as_deref(), Some("A label is at most 80 characters."));
    assert_eq!(repo_label_problem("a\u{7f}").as_deref(), Some("A label may not contain control characters."));
}

/// Not in the TS suite: the wire form of an identity with a fetched icon, and of a deleted one.
#[test]
fn an_identity_serialises_as_ts_writes_it() {
    let source = Some(RepoFaviconSource { domain: "a.dev".into() });
    let icon = Some(RepoIcon::Image { content_type: RepoIconStoredType::Ico, version: "v".into(), source });
    let identity = RepoIdentity { repo_key: "h/o/r".into(), label: None, icon, updated_at: "t".into() };
    let changed = RepoIdentityChangedPayload::Changed { identity };
    let text = rt::json::stringify(&changed);
    assert_eq!(
        text,
        r#"{"identity":{"repoKey":"h/o/r","icon":{"kind":"image","contentType":"image/x-icon","version":"v","source":{"kind":"favicon","domain":"a.dev"}},"updatedAt":"t"}}"#
    );
    assert_eq!(serde_json::from_str::<RepoIdentityChangedPayload>(&text).unwrap(), changed);
    let deleted = RepoIdentityChangedPayload::Deleted { repo_key: "h/o/r".into(), deleted: true };
    assert_eq!(rt::json::stringify(&deleted), r#"{"repoKey":"h/o/r","deleted":true}"#);
}
