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
