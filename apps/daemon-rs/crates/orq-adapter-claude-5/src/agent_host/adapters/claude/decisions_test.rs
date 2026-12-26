//! The card's reason and options beyond `lifecycle.test.ts`, and a suggestion this version does not know.
use super::*;
use rt::abort::AbortController;
use rt::json;
use serde_json::json;

fn callback_options(decision_reason: Option<&str>) -> CanUseToolOptions {
    CanUseToolOptions {
        signal: AbortController::new().signal(),
        suggestions: None,
        blocked_path: None,
        mcp_server: None,
        decision_reason: decision_reason.map(str::to_owned),
        title: None,
        display_name: None,
        description: None,
        default_to_no: None,
        suppress_always_allow_rule: None,
        tool_use_id: "toolu_1".into(),
        agent_id: None,
        request_id: "r-1".into(),
        matched_ask_rule: None,
    }
}

/// The reason reads as Node's `util.stripVTControlCharacters` (v24) leaves it, trimmed.
#[test]
fn a_reasons_terminal_escapes_are_stripped() {
    for (reason, shown) in [
        ("\u{1b}[31m red \u{1b}[0m", Some("red")),
        ("a\u{1b}]8;;http://x\u{7}link\u{1b}]8;;\u{7}b", Some("alinkb")),
        ("\u{1b}]0;t\u{1b}\\x", Some("x")),
        ("\u{9b}1;2mq", Some("q")),
        ("\u{1b}[38:5:12mk", Some("k")),
        ("\u{1b}]unterminated", Some("nterminated")),
        ("\u{1b}[12345mw", Some("mw")),
        ("\u{1b}[31mdetail\u{1b}[0m", None),
        ("\u{1b}[0m \u{feff}", None),
    ] {
        assert_eq!(claude_approval_presentation(" detail ", &callback_options(Some(reason))).reason.as_deref(), shown, "{reason:?}");
    }
    assert_eq!(claude_approval_presentation("detail", &callback_options(None)), ClaudeApprovalPresentation::default());
}

/// "Always allow this session" on a suggestion this version cannot read grants what the CLI suggested, never the whole tool instead.
#[test]
fn a_suggestion_with_odd_fields_is_echoed_not_widened() {
    let suggestions: Vec<PermissionUpdate> = json::from_value(json!([
        { "type": "addRules", "rules": [{ "toolName": "Bash", "ruleContent": "ls", "scope": "new" }], "behavior": null, "destination": 4 },
        { "type": "addGlobs", "globs": ["a"], "destination": "localSettings" },
    ]))
    .unwrap();
    let mut input = PermissionResultForDecisionInput::new(ApprovalDecision::AcceptForSession, "Bash", &Value::Null);
    input.suggestions = Some(&suggestions);
    assert_eq!(
        json::to_value(&permission_result_for_decision(input))["updatedPermissions"],
        json!([
            { "type": "addRules", "rules": [{ "toolName": "Bash", "ruleContent": "ls", "scope": "new" }], "behavior": null, "destination": "session" },
            { "type": "addGlobs", "globs": ["a"], "destination": "session" },
        ])
    );
}
