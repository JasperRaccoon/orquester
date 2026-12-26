//! What tool-approvals.test.ts (ported in orq-api-agent-chat-11, which has the crates it needs) leaves open: exact JSON and
//! texts, as the TS module gives them.
use super::*;
use rt::json::{from_value, stringify};
use serde_json::json;

/// a cut section's JSON is byte for byte TS's: `partial` last, a leading BOM lost, the flag before the text it takes room from
#[test]
fn a_cut_sections_json_is_what_ts_writes() {
    let sections: Vec<ApprovalPreviewSection> = from_value(json!([
        { "kind": "code", "title": "a.sh", "language": "bash", "text": format!("\u{feff}{}", "é\n".repeat(400)), "sha256": "ab" },
        { "kind": "warning", "level": "danger", "text": "w".repeat(200) },
        { "kind": "changes", "title": "c", "items": [{ "label": "x".repeat(900), "change": "added" }] },
    ]))
    .unwrap();
    let summary = summarize_approval_preview(&sections, Some(1_600));
    assert!(summary.full_preview);
    let expected = [
        format!(r#"{{"kind":"code","title":"a.sh","language":"bash","text":"{}é","sha256":"ab","partial":true}}"#, r"é\n".repeat(40)),
        format!(r#"{{"kind":"warning","level":"danger","text":"{}"}}"#, "w".repeat(200)),
        r#"{"kind":"warning","level":"danger","text":"This preview is longer than the card shows (1 section left out): open \"View all\" to read every part before approving."}"#.to_owned(),
    ];
    assert_eq!(stringify(&summary.sections), format!("[{}]", expected.join(",")));
}

/// a card's parts read one by one: an odd row, project or field is dropped alone, an unreadable section becomes a caution
#[test]
fn a_cards_odd_parts_are_dropped_one_by_one() {
    let card = parse_tool_approval_summary(&json!({
        "approvalId": "a", "threadId": "t", "tool": "x", "kind": "admin", "family": "secrets", "title": "T",
        "scope": { "label": "L", "projects": [{ "path": "/p", "workspace": "w", "gitAccountLabel": "g" }, { "path": 1 }] },
        "reason": " ",
        "sections": [
            { "kind": "file", "path": "p", "size": 3, "sha256": "f", "flag": "binary" },
            { "kind": "file", "path": "p", "size": -1, "sha256": "f" },
            { "kind": "fields", "title": "t", "rows": [{ "label": "l", "value": "v\r", "state": "odd" }, 3] },
            { "kind": "diff", "title": "d", "unifiedDiff": "+a", "partial": 1 },
        ],
        "secretFields": [{ "key": "", "label": "x" }, { "key": "k", "label": "l" }],
        "grantOptions": ["project", "chat", "project"],
        "rememberOption": { "label": "A", "hint": "h" },
        "requestedAt": "r", "expiresAt": "e", "extra": 1,
    }))
    .and_then(ParsedToolApprovalSummary::into_known)
    .unwrap();
    let expected = concat!(
        r#"{"approvalId":"a","threadId":"t","tool":"x","kind":"admin","family":"secrets","title":"T","#,
        r#""scope":{"label":"L","projects":[{"path":"/p","workspace":"w","gitAccountLabel":"g"}]},"#,
        r#""sections":[{"kind":"file","path":"p","size":3,"sha256":"f","flag":"binary"},"#,
        r#"{"kind":"warning","level":"caution","text":"Part of this preview could not be read; open the card on an updated client before approving."},"#,
        r#"{"kind":"fields","title":"t","rows":[{"label":"l","value":"v<U+000D>"}]},{"kind":"diff","title":"d","unifiedDiff":"+a"}],"#,
        r#""fullPreview":false,"secretFields":[{"key":"k","label":"l"}],"grantOptions":["project","chat"],"#,
        r#""rememberOption":{"label":"A","hint":"h"},"requestedAt":"r","expiresAt":"e"}"#,
    );
    assert_eq!(stringify(&card), expected);
}

/// the unsafe characters are the ones Node 24 (Unicode 17) matches, and a cut counts UTF-16 units but keeps an emoji whole
#[test]
fn the_unsafe_characters_are_nodes() {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for char in '\0'..=char::MAX {
        if unsafe_chars().test(char.encode_utf8(&mut [0; 4])) {
            match ranges.last_mut() {
                Some((_, last)) if *last + 1 == char as u32 => *last = char as u32,
                _ => ranges.push((char as u32, char as u32)),
            }
        }
    }
    let ranges: Vec<String> = ranges.into_iter().map(|(first, last)| if first == last { format!("{first:x}") } else { format!("{first:x}-{last:x}") }).collect();
    assert_eq!(
        ranges.join(" "),
        "0-1f 7f-9f ad 34f 600-605 61c 6dd 70f 890-891 8e2 115f-1160 180e 200b-200f 202a-202e 2060-2064 2066-206f 3164 feff ffa0 \
         fff9-fffb 110bd 110cd 13430-1343f 1bca0-1bca3 1d173-1d17a e0001 e0020-e007f"
    );
    assert_eq!(sanitize_approval_label("ab😀cd", Some(4)), "ab…");
    assert_eq!(sanitize_approval_label("ab😀cd", Some(5)), "ab😀…");
}

/// a refusal says what is wrong in TS's words, checked in TS's order
#[test]
fn a_refusal_says_what_is_wrong() {
    let option = ToolApprovalRememberOption { label: "l".into(), hint: "h".into() };
    let field = ToolApprovalSecretField { key: "k".into(), label: "K".into() };
    let card = ToolApprovalAnswerCard { grant_options: &[ToolApprovalGrantScope::Chat], secret_fields: &[field], remember_option: Some(&option) };
    for (body, message) in [
        (Value::Null, "The answer must be an object."),
        (json!({ "decision": 1, "a\u{202e}\nb": 1 }), "Unknown answer field \"a b\"."),
        (json!({ "remember": "yes" }), "decision must be \"approve\" or \"deny\"."),
        (json!({ "decision": "approve", "remember": null, "reason": 1 }), "remember must be true or false."),
        (json!({ "decision": "deny", "reason": null }), "reason must be a string."),
        (json!({ "decision": "deny", "grant": null }), "A grant can only come with an approval."),
        (json!({ "decision": "deny", "remember": true }), "Remembering can only come with an approval."),
        (json!({ "decision": "approve", "grant": null }), "That grant is not offered on this card."),
        (json!({ "decision": "approve", "grant": "chat", "remember": true }), "Approve with a grant or remember the approval, not both."),
        (json!({ "decision": "approve", "secrets": null }), "secrets must be an object."),
        (json!({ "decision": "approve", "secrets": { "k": "v", "x": "v" } }), "A secret was sent for a field this card does not ask for."),
        (json!({ "decision": "approve", "secrets": { "k": 1 } }), "Every secret field needs a value."),
        (json!({ "decision": "approve", "secrets": { "k": "😀".repeat(4_097) } }), "A secret value is longer than 8192 characters."),
        (json!({ "decision": "approve" }), "Every secret field needs a value."),
    ] {
        assert_eq!(validate_tool_approval_answer(&body, card), Err(message.to_owned()), "{body}");
    }
    let answer = json!({ "secrets": { "k": "😀".repeat(4_096) }, "reason": " ok ", "remember": true, "decision": "approve" });
    let written = json!({ "decision": "approve", "remember": true, "reason": "ok", "secrets": answer["secrets"] });
    assert_eq!(stringify(&validate_tool_approval_answer(&answer, card).unwrap()), stringify(&written));
}
