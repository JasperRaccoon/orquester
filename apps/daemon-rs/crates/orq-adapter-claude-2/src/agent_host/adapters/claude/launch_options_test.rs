//! The edges `launch.test.ts` (ported in `orq-adapter-claude-5`) leaves out; the answers are the TS module's.
use super::*;
use claude_sdk::{PermissionResult, can_use_tool};

fn input() -> BuildClaudeQueryOptionsInput {
    let asks = can_use_tool(|_, _, _| async { Ok(Some(PermissionResult::allow(json!({})))) });
    BuildClaudeQueryOptionsInput::new("/w", "/c", Env::from([("A".to_owned(), "1".to_owned())]), RuntimeMode::Auto, vec![], "/at", asks)
}

/// Claude Code's own reading of `auto:N`, integer forms included.
#[test]
fn turns_an_auto_tool_search_on_as_the_cli_reads_it() {
    for value in ["auto", "auto:", "auto:x", "auto:1e1", "auto:1e-1", "auto: 5 ", "auto:1,00", "auto:50%", "auto:.5e1"] {
        assert_eq!(claude_tool_search_override(Some(value)), Some("true"), "{value}");
    }
    for value in ["auto:0", "auto:100", "auto:-4", "auto:1e2", "auto:0x10", "auto:1_000", "auto:0.9", "AUTO", "true", ""] {
        assert_eq!(claude_tool_search_override(Some(value)), None, "{value}");
    }
    assert_eq!(claude_tool_search_override(None), None);
}

/// Odd carried settings survive as TS leaves them, and every key is where a JS object has it: integer-like names first.
#[test]
fn a_profiles_files_keep_the_order_of_a_js_object() {
    let doc = |value: Value| value.as_object().unwrap().clone();
    let launch = ClaudeProfileLaunch {
        carried_settings: doc(json!({
            "env": "odd",
            "deniedMcpServers": "odd",
            "modelSettings": { "m": { "keep": 1, "autoCompactWindow": 1 }, "n": 3, "z": { "a": 1 } },
            "hooks": { "x": 1 },
            "z": 1,
        })),
        disabled_plugin_ids: ["b@m", "10", "2"].map(str::to_owned).to_vec(),
        mcp_servers: IndexMap::from([("b".to_owned(), doc(json!({ "command": "b" }))), ("7".to_owned(), doc(json!({ "command": "7" })))]),
        ..Default::default()
    };
    let files = ClaudeProfileLaunchFiles { dir: "/d".into(), settings: "/d/s".into(), mcp_config: "/d/m".into() };
    let built = build_claude_query_options(BuildClaudeQueryOptionsInput {
        auto_compact_limits: Some(IndexMap::from([("m".to_owned(), 5), ("n".to_owned(), 6)])),
        tool_search_setting: Some("auto".into()),
        profile: Some(ClaudeQueryProfile { launch, files }),
        ..input()
    });
    let written = built.profile_files.unwrap();
    assert_eq!(
        json::stringify(&written.settings),
        concat!(
            r#"{"env":{"ENABLE_TOOL_SEARCH":"true"},"deniedMcpServers":"odd","#,
            r#""modelSettings":{"m":{"keep":1,"autoCompactWindow":5},"n":{"autoCompactWindow":6},"z":{"a":1}},"hooks":{},"z":1,"#,
            r#""showThinkingSummaries":true,"enabledPlugins":{"2":false,"10":false,"b@m":false},"autoMemoryEnabled":false,"#,
            r#""syncClaudeAiSkills":false,"syncClaudeAiPlugins":false,"disableClaudeAiConnectors":true}"#
        )
    );
    assert_eq!(
        written.mcp_config.map(|config| json::stringify(&config)).as_deref(),
        Some(r#"{"mcpServers":{"7":{"command":"7"},"b":{"command":"b"}}}"#)
    );
    // Only the paths reach the options.
    assert_eq!(built.options.settings, Some(json!("/d/s")));
    let extra = built.options.extra_args.unwrap();
    assert_eq!(json::stringify(&extra), r#"{"thinking-display":"summarized","mcp-config":"/d/m"}"#);
}

/// The model's slug goes trimmed, and one that is blank is not sent.
#[test]
fn sends_a_trimmed_model_and_no_blank_one() {
    let model = |slug: &str| {
        let model_selection = json::from_value(json!({ "instanceId": "i", "model": slug })).unwrap();
        let built = build_claude_query_options(BuildClaudeQueryOptionsInput { model_selection: Some(model_selection), ..input() });
        (built.options.model, built.model)
    };
    assert_eq!(model(" opus "), (Some("opus".into()), Some("opus".into())));
    assert_eq!(model("  "), (None, Some(String::new())));
}
