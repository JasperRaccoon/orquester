//! Port of packages/api/src/agent-chat/tool-approvals.test.ts
//!
//! Orquester approval cards (unified MCP design 2026-10-15 §7): the answer validator, secret stripping, the text sanitiser,
//! summary sizing, the tolerant summary read and the row reference.
use indexmap::{IndexMap, IndexSet};
use orq_api_1::api_pkg::agent_chat::session_tools::session_tool_marked_data;
use orq_api_agent_chat_8::api_pkg::agent_chat::slim::slim_activity_payload;
use orq_api_agent_chat_10::api_pkg::agent_chat::tool_approvals::*;
use rt::json::{spread, stringify, to_value};
use rt::str16;
use serde_json::{Value, json};

fn secret_field() -> ToolApprovalSecretField {
    ToolApprovalSecretField { key: "env.API_KEY".into(), label: "API_KEY".into() }
}

fn check(body: Value) -> ToolApprovalAnswerCheck {
    let card = ToolApprovalAnswerCard { grant_options: &[ToolApprovalGrantScope::Chat], secret_fields: &[secret_field()], remember_option: None };
    validate_tool_approval_answer(&body, card)
}

fn approve() -> ToolApprovalAnswer {
    ToolApprovalAnswer::new(ToolApprovalDecision::Approve)
}

/// `{ ...base, ...extra }`
fn with(base: &Value, extra: Value) -> Value {
    let mut base = base.clone();
    spread(base.as_object_mut().unwrap(), &extra);
    base
}

/// the answer validator: approve with every secret, optionally a grant it offers
#[test]
fn approve_with_every_secret() {
    let secrets = |value: &str| Some(IndexMap::from([("env.API_KEY".to_owned(), value.to_owned())]));
    assert_eq!(
        check(json!({ "decision": "approve", "secrets": { "env.API_KEY": "s3cret" } })),
        Ok(ToolApprovalAnswer { secrets: secrets("s3cret"), ..approve() })
    );
    assert_eq!(
        check(json!({ "decision": "approve", "grant": "chat", "secrets": { "env.API_KEY": "v" } })),
        Ok(ToolApprovalAnswer { grant: Some(ToolApprovalGrantScope::Chat), secrets: secrets("v"), ..approve() })
    );
    assert_eq!(validate_tool_approval_answer(&json!({ "decision": "approve" }), ToolApprovalAnswerCard::default()), Ok(approve()));
}

/// the answer validator refuses what the card did not offer, and never quotes a value
#[test]
fn the_validator_refuses_what_was_not_offered() {
    let refusals = [
        Value::Null,
        json!([]),
        json!({ "decision": "maybe" }),
        json!({ "decision": "approve", "grant": "project", "secrets": { "env.API_KEY": "v" } }),
        json!({ "decision": "approve", "grant": "forever", "secrets": { "env.API_KEY": "v" } }),
        json!({ "decision": "approve" }),
        json!({ "decision": "approve", "secrets": { "env.API_KEY": "" } }),
        json!({ "decision": "approve", "secrets": { "env.API_KEY": "v", "env.OTHER": "leak-me" } }),
        json!({ "decision": "approve", "secrets": { "env.API_KEY": "x".repeat(8 * 1024 + 1) } }),
        json!({ "decision": "approve", "secrets": "nope" }),
        json!({ "decision": "deny", "grant": "chat" }),
        json!({ "decision": "deny", "reason": 5 }),
        json!({ "decision": "approve", "secrets": { "env.API_KEY": "v" }, "extra": true }),
    ];
    for body in refusals {
        let shown = str16::slice(&stringify(&body), 0, 80).into_owned();
        let message = check(body).expect_err(&shown);
        assert!(!message.contains("leak-me"), "{message}");
    }
}

/// a deny keeps a sanitised, capped reason and drops any secrets sent
#[test]
fn a_deny_keeps_a_sanitised_reason() {
    let answer = check(json!({
        "decision": "deny",
        "reason": format!("  not now\u{202e}\r\nplease {}", "x".repeat(600)),
        "secrets": { "env.API_KEY": "v" }
    }))
    .unwrap();
    assert_eq!(answer.decision, ToolApprovalDecision::Deny);
    assert_eq!(answer.secrets, None);
    let reason = answer.reason.unwrap();
    assert!(reason.starts_with("not now\nplease "));
    assert!(str16::len(&reason) <= 500);
    assert!(!reason.contains('\u{202e}'));
}

/// secret stripping removes `secrets` keys by shape and masks known values everywhere
#[test]
fn stripping_removes_and_masks() {
    let value = json!({
        "answer": { "decision": "approve", "secrets": { "k": "hunter2-value" } },
        "log": ["wrote hunter2-value to config", { "nested": stringify(&json!({ "env": "hunter2-value" })) }],
        "short": "ab"
    });
    assert_eq!(
        *strip_tool_approval_secrets(&value, &["hunter2-value", "ab"]),
        json!({
            "answer": { "decision": "approve" },
            "log": ["wrote [secret redacted] to config", { "nested": stringify(&json!({ "env": "[secret redacted]" })) }],
            "short": "ab"
        })
    );
    let clean = json!({ "a": 1, "b": ["x"] });
    assert_eq!(*strip_tool_approval_secrets(&clean, &["zzzz"]), clean);
}

/// labels are one line without bidi, control or zero-width characters
#[test]
fn labels_are_one_clean_line() {
    assert_eq!(sanitize_approval_label("Add\u{202e}skill\u{2066} `x`\n\tnow\u{200b}\u{7}", None), "Addskill `x` now");
    assert_eq!(sanitize_approval_label("a\u{2028}b", None), "a b");
    let long = sanitize_approval_label(&"😀".repeat(400), Some(10));
    assert!(str16::len(&long) <= 10);
    // Never half an emoji (a lone high surrogate reads as U+FFFD here).
    assert!(long.strip_suffix('…').unwrap().chars().all(|char| char == '😀'), "{long}");
}

/// prose keeps lines and tabs; code shows hidden characters as visible escapes
#[test]
fn prose_keeps_lines_and_code_shows_escapes() {
    assert_eq!(sanitize_approval_prose("a\r\nb\u{202e}\tc\0", None), "a\nb\tc");
    assert_eq!(escape_approval_code_text("rm -rf /\u{202e}#\r\nok\u{200b}"), "rm -rf /<U+202E>#\nok<U+200B>");
}

fn warning(level: ApprovalPreviewWarningLevel, text: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Warning { level, text: text.into() }
}

fn code(title: &str, text: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Code { title: title.into(), language: None, text: text.into(), partial: None, sha256: None }
}

fn executable(path: impl Into<String>, size: i64, sha256: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::File { path: path.into(), size, sha256: sha256.into(), flag: Some(ApprovalPreviewFileFlag::Executable) }
}

fn warning_text(section: Option<&ApprovalPreviewSection>) -> &str {
    match section {
        Some(ApprovalPreviewSection::Warning { text, .. }) => text,
        other => panic!("not a warning: {other:?}"),
    }
}

/// a summary carries the whole preview when it fits, and cuts long text — never a flag — when it does not
#[test]
fn a_summary_cuts_long_text_never_a_flag() {
    let small = vec![ApprovalPreviewSection::Text { title: None, text: "hi".into(), partial: None }];
    assert_eq!(summarize_approval_preview(&small, None), ApprovalPreviewSummary { sections: small.clone(), full_preview: false });

    let big = [
        warning(ApprovalPreviewWarningLevel::Danger, "Points at this daemon's /mcp"),
        code("SKILL.md", "é".repeat(200_000)),
        ApprovalPreviewSection::Diff { title: "CLAUDE.md".into(), unified_diff: "+".repeat(200_000), partial: None },
        executable("bin/tool", 10, "ab"),
    ];
    let summary = summarize_approval_preview(&big, None);
    assert!(summary.full_preview);
    let bytes = stringify(&summary.sections).len();
    assert!(bytes <= 64 * 1024, "{bytes}");
    assert_eq!(summary.sections[0], big[0]);
    assert_eq!(summary.sections[summary.sections.len() - 2], big[3]);
    assert!(warning_text(summary.sections.last()).contains("View all"));
    let cut = summary.sections.iter().find_map(|section| match section {
        ApprovalPreviewSection::Code { text, partial, .. } => Some((text, *partial)),
        _ => None,
    });
    let (text, partial) = cut.unwrap();
    assert!(partial == Some(true) && !text.is_empty());
    assert!(!text.contains('\u{fffd}'), "cut on a character boundary");
}

fn summary() -> Value {
    json!({
        "approvalId": "ap-1",
        "threadId": "t-1",
        "tool": "edit_agent_profile",
        "kind": "admin",
        "family": "agent-profile",
        "title": "Claude wants to add the skill `release-notes` to Claude Code",
        "scope": { "label": "Global — every Claude Code chat" },
        "reason": "The user asked for it.",
        "sections": [
            { "kind": "code", "title": "SKILL.md", "language": "markdown", "text": "# Notes" },
            { "kind": "fields", "rows": [{ "label": "API_KEY", "value": "asked", "state": "asked" }] },
            { "kind": "changes", "title": "Items", "items": [{ "label": "release-notes", "change": "added" }] },
            { "kind": "warning", "level": "caution", "text": "Looks like a secret." }
        ],
        "fullPreview": false,
        "secretFields": [{ "key": "env.API_KEY", "label": "API_KEY" }],
        "grantOptions": [],
        "requestedAt": "2026-10-15T10:00:00.000Z",
        "expiresAt": "2026-10-15T10:30:00.000Z"
    })
}

/// a summary read from untrusted JSON round-trips, sanitised; unknown sections become a caution
#[test]
fn a_summary_round_trips_sanitised() {
    let read = parse_tool_approval_summary(&summary()).and_then(ParsedToolApprovalSummary::into_known);
    assert_eq!(stringify(&read), stringify(&summary()));
    let odd = parse_tool_approval_summary(&with(
        &summary(),
        json!({
            "title": "Ok\u{202e}evil",
            "grantOptions": ["chat", "forever", "chat"],
            "sections": [{ "kind": "hologram" }, { "kind": "code", "title": "x", "text": "a\u{202e}b" }]
        }),
    ))
    .unwrap();
    assert_eq!(odd.title, "Okevil");
    assert_eq!(odd.grant_options, [ToolApprovalGrantScope::Chat]);
    assert_eq!(odd.sections[0].kind(), ApprovalPreviewSectionKind::Warning);
    assert_eq!(odd.sections[1], code("x", "a<U+202E>b"));
    for bad in [
        Value::Null,
        with(&summary(), json!({ "scope": null })),
        with(&summary(), json!({ "sections": "x" })),
        with(&summary(), json!({ "approvalId": "" })),
    ] {
        assert_eq!(parse_tool_approval_summary(&bad), None);
    }
}

/// the row keeps its toolApproval reference through slimming, and a malformed one is none
#[test]
fn the_row_keeps_its_reference() {
    let reference =
        json!({ "approvalId": "ap-1", "kind": "admin", "family": "workflows", "title": "Run workflow Deploy", "outcome": "approved", "grantId": "g_1" });
    let text = stringify(&json!({ "ok": true, TOOL_APPROVAL_REFERENCE_KEY: reference, "out": "x".repeat(20_000) }));
    let data = json!({ "toolName": "mcp__orquester__run_workflow", "input": {}, "result": { "content": [{ "type": "text", "text": text }] } });
    let registered = IndexSet::from(["run_workflow".to_owned()]);
    let data = session_tool_marked_data(&data, &registered);
    let slim = slim_activity_payload(&json!({ "itemType": "mcp_tool_call", "status": "completed", "data": data })).into_owned();
    assert_eq!(to_value(&tool_approval_reference_of_activity_data(&slim["data"])), reference);
    let granted = json!({ "kind": "admin", "family": "desktops", "title": "Open", "outcome": "granted", "grantId": "g" });
    assert_eq!(to_value(&read_tool_approval_reference(&granted)), granted);
    let no_id = json!({ "kind": "admin", "family": "desktops", "title": "x", "outcome": "approved" });
    assert_eq!(read_tool_approval_reference(&no_id), None, "a card outcome needs its id");
    assert_eq!(read_tool_approval_reference(&with(&reference, json!({ "family": "root" }))), None);
    assert_eq!(read_tool_approval_reference(&with(&reference, json!({ "outcome": "maybe" }))), None);
}

/// a row reference carries the grant's scope and the user's deny reason, read tolerantly
#[test]
fn a_reference_carries_scope_and_reason() {
    let granted = json!({ "kind": "admin", "family": "desktops", "title": "Open", "outcome": "granted", "grantId": "g", "grantScope": "chat" });
    let scope = |value: &Value| read_tool_approval_reference(value).and_then(|reference| reference.grant_scope);
    assert_eq!(scope(&granted), Some(ToolApprovalGrantScope::Chat));
    assert!(read_tool_approval_reference(&with(&granted, json!({ "grantScope": "galaxy" }))).is_some());
    assert_eq!(scope(&with(&granted, json!({ "grantScope": "galaxy" }))), None, "an unknown scope is dropped on its own");
    let mut ungranted = granted;
    rt::json::delete(ungranted.as_object_mut().unwrap(), "grantId");
    assert_eq!(scope(&ungranted), None, "a scope needs its grant");
    let denied = json!({ "approvalId": "ap-2", "kind": "admin", "family": "workflows", "title": "Delete", "outcome": "denied" });
    let reason = |extra: Value| read_tool_approval_reference(&with(&denied, extra)).unwrap().reason;
    assert_eq!(reason(json!({ "reason": "  not\u{202e} today\n" })).as_deref(), Some("not today"));
    assert_eq!(reason(json!({ "reason": "x".repeat(900) })).map(|reason| str16::len(&reason)), Some(500));
    assert_eq!(reason(json!({ "reason": "\u{200b}" })), None, "nothing readable is no reason");
    assert_eq!(reason(json!({ "outcome": "approved", "reason": "why" })), None, "only a denial has a reason");
}

// --- Fix round 1 ---

/// every format character is unsafe: tag characters, interlinear annotations, the grapheme joiner, fillers
#[test]
fn every_format_character_is_unsafe() {
    let hidden = "a\u{e0041}\u{e007f}b\u{fff9}c\u{fffb}d\u{34f}e\u{2061}f\u{206a}g\u{3164}h";
    assert_eq!(sanitize_approval_label(hidden, None), "abcdefgh");
    assert_eq!(sanitize_approval_prose(&format!("x\u{2028}y{hidden}"), None), "x\nyabcdefgh");
    assert_eq!(escape_approval_code_text("run\u{e0041}"), "run<U+E0041>");
    // TS also shows a lone surrogate as `<U+D800>`: a Rust string cannot hold one (JSON's `"\ud800"` reads as U+FFFD, which is
    // visible already).
    assert_eq!(rt::json::parse(r#""\ud800x""#).unwrap(), json!("\u{fffd}x"));
    assert_eq!(escape_approval_code_text("\u{fffd}x"), "\u{fffd}x");
}

/// stripping touches only answers and approval contexts — a secret NAMES list in a result stays
#[test]
fn stripping_leaves_a_names_list() {
    let result = json!({ "secrets": ["DEPLOY_KEY", "API_TOKEN"], "workflow": { "secrets": { "DEPLOY_KEY": "set" } } });
    assert_eq!(*strip_tool_approval_secrets(&result, &[]), result);
    let context = json!({ "outcome": "approved", "approvalId": "ap-1", "secrets": { "k": "v" }, "pins": { "a": "1" } });
    assert_eq!(*strip_tool_approval_secrets(&context, &[]), json!({ "outcome": "approved", "approvalId": "ap-1", "pins": { "a": "1" } }));
}

/// an unknown kind or family is a generic card with a caution and no grant options — never dropped
#[test]
fn an_unknown_kind_is_a_generic_card() {
    let parsed =
        parse_tool_approval_summary(&with(&summary(), json!({ "kind": "quorum", "family": "teleport", "grantOptions": ["chat"] }))).unwrap();
    assert_eq!(parsed.kind, None);
    assert_eq!(parsed.family, None);
    assert!(parsed.grant_options.is_empty());
    assert_eq!(parsed.sections[0].kind(), ApprovalPreviewSectionKind::Warning);
    assert_eq!(parsed.sections.len(), summary()["sections"].as_array().unwrap().len() + 1);
}

/// a summary never exceeds its cap, even when the flags alone do
#[test]
fn a_summary_never_exceeds_its_cap() {
    let mut flags: Vec<ApprovalPreviewSection> =
        (0..40).map(|i| warning(ApprovalPreviewWarningLevel::Danger, format!("{i}:{}", "w".repeat(4_000)))).collect();
    flags.extend((0..2_000).map(|i| executable(format!("bin/{i}/{}", "p".repeat(60)), i, "f".repeat(64))));
    flags.push(code("x", "c".repeat(10_000)));
    for max in [64 * 1024, 4_096] {
        let summary = summarize_approval_preview(&flags, Some(max));
        let bytes = stringify(&summary.sections).len();
        assert!(bytes <= max, "{max}: {bytes}");
        assert!(summary.full_preview);
        let last = warning_text(summary.sections.last());
        assert!(last.contains("View all") && last.contains("left out"), "{last}");
        assert_eq!(summary.sections[0].kind(), ApprovalPreviewSectionKind::Warning, "flags first in budget");
    }
}

/// remember: accepted only on a card that offers it, with an approval and without a grant
#[test]
fn remember_only_where_it_is_offered() {
    let option = ToolApprovalRememberOption { label: "Always allow".into(), hint: "Kept in the Secrets panel.".into() };
    let remembering =
        ToolApprovalAnswerCard { grant_options: &[ToolApprovalGrantScope::Chat], secret_fields: &[], remember_option: Some(&option) };
    let plain = ToolApprovalAnswerCard::default();
    assert_eq!(
        validate_tool_approval_answer(&json!({ "decision": "approve", "remember": true }), remembering),
        Ok(ToolApprovalAnswer { remember: true, ..approve() })
    );
    assert_eq!(validate_tool_approval_answer(&json!({ "decision": "approve", "remember": false }), remembering), Ok(approve()));
    for (body, offered) in [
        (json!({ "decision": "approve", "remember": true }), plain),
        (json!({ "decision": "approve", "remember": true, "grant": "chat" }), remembering),
        (json!({ "decision": "deny", "remember": true }), remembering),
        (json!({ "decision": "approve", "remember": "yes" }), remembering),
    ] {
        assert!(validate_tool_approval_answer(&body, offered).is_err(), "{body}");
    }
}

/// a summary keeps a well-formed remember option and drops it on a card this build cannot read
#[test]
fn a_summary_keeps_its_remember_option() {
    let base = json!({
        "approvalId": "a-1",
        "threadId": "t-1",
        "tool": "run_with_secrets",
        "kind": "admin",
        "family": "secrets",
        "title": "Run a command with secrets",
        "scope": { "label": "Project" },
        "sections": [],
        "secretFields": [],
        "grantOptions": [],
        "requestedAt": "2026-12-19T10:00:00.000Z",
        "expiresAt": "2026-12-19T10:30:00.000Z"
    });
    let option = json!({ "label": "Always allow", "hint": "Adds the command to the secret's allowed commands." });
    let read = |extra: Value| parse_tool_approval_summary(&with(&base, extra)).unwrap().remember_option;
    assert_eq!(to_value(&read(json!({ "rememberOption": option }))), option);
    assert_eq!(read(json!({ "family": "from-the-future", "rememberOption": option })), None);
    assert_eq!(read(json!({ "rememberOption": { "label": "", "hint": "x" } })), None);
}
