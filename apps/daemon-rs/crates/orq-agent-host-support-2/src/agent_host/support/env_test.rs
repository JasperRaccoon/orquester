//! Port of apps/daemon/src/agent-host/support/env.test.ts
use super::*;
use rt::testing::temp_dir;
use serde_json::{Value, json};

const SESSION_PATH: &str = "/usr/local/bin:/usr/bin:/home/orq/.local/bin";
const TMP_DIR: &str = "/var/lib/orquester/tmp";
const HOME_DIR: &str = "/var/lib/orquester";

fn base(adapter: AgentAdapterId) -> BuildProviderEnvInput {
    BuildProviderEnvInput {
        adapter,
        session_path: SESSION_PATH.into(),
        tmp_dir: TMP_DIR.into(),
        home_dir: HOME_DIR.into(),
        account_home_dir: None,
        extra_env: IndexMap::new(),
        session_id: "sess-1".into(),
        launch_id: "launch-1".into(),
        node_preload_path: None,
    }
}

fn extra(entries: &[(&str, &str)]) -> IndexMap<String, Option<String>> {
    entries.iter().map(|(key, value)| ((*key).to_owned(), Some((*value).to_owned()))).collect()
}

fn with_extra(adapter: AgentAdapterId, entries: &[(&str, &str)]) -> Env {
    build_provider_env(BuildProviderEnvInput { extra_env: extra(entries), ..base(adapter) })
}

fn get<'e>(env: &'e Env, name: &str) -> Option<&'e str> {
    env.get(name).map(String::as_str)
}

/// the env is built from nothing — process.env is never spread
#[test]
fn the_env_is_built_from_nothing() {
    rt::env::set("ORQ_ENV_LEAK_CANARY", "leaked");
    let env = build_provider_env(base(AgentAdapterId::Codex));
    assert_eq!(get(&env, "ORQ_ENV_LEAK_CANARY"), None);
    assert_eq!(get(&env, "ORQUESTER_SESSION_ID"), Some("sess-1"));
    rt::env::delete("ORQ_ENV_LEAK_CANARY");
}

/// every adapter binds its account home through its own variable
#[test]
fn every_adapter_binds_its_account_home_through_its_own_variable() {
    let with_home = |adapter, home: &str| build_provider_env(BuildProviderEnvInput { account_home_dir: Some(home.into()), ..base(adapter) });
    for (adapter, variable) in [
        (AgentAdapterId::Claude, "CLAUDE_CONFIG_DIR"),
        (AgentAdapterId::Codex, "CODEX_HOME"),
        (AgentAdapterId::Opencode, "OPENCODE_DATA"),
        (AgentAdapterId::Grok, "GROK_HOME"),
    ] {
        let env = with_home(adapter, "/var/lib/orquester/daemon/agent-accounts/x/home");
        assert_eq!(get(&env, variable), Some("/var/lib/orquester/daemon/agent-accounts/x/home"));
    }
    // Claude binds CLAUDE_CONFIG_DIR and must NOT move HOME (§4.5).
    let claude = with_home(AgentAdapterId::Claude, "/accounts/claude/home");
    assert_eq!(get(&claude, "HOME"), Some(HOME_DIR));
    assert_eq!(get(&claude, "CLAUDE_CONFIG_DIR"), Some("/accounts/claude/home"));
}

/// ambient vendor credentials are stripped from extraEnv
#[test]
fn ambient_vendor_credentials_are_stripped() {
    let env = with_extra(AgentAdapterId::Grok, &[("XAI_API_KEY", "xai-secret"), ("GROK_OAUTH2_REFERRER", "https://x.ai")]);
    assert_eq!(get(&env, "XAI_API_KEY"), None);
    assert_eq!(get(&env, "GROK_OAUTH2_REFERRER"), Some("https://x.ai"));
    let claude = with_extra(
        AgentAdapterId::Claude,
        &[
            ("ANTHROPIC_BASE_URL", "http://127.0.0.1:9"),
            ("ANTHROPIC_AUTH_TOKEN", "retired-proxy-token"),
            ("ANTHROPIC_API_KEY", "someone-elses-key"),
        ],
    );
    assert_eq!(get(&claude, "ANTHROPIC_BASE_URL"), Some("http://127.0.0.1:9"));
    assert_eq!(get(&claude, "ANTHROPIC_AUTH_TOKEN"), None);
    assert_eq!(get(&claude, "ANTHROPIC_API_KEY"), None);
}

/// extraEnv can never move a child off the session PATH, TMPDIR or HOME
#[test]
fn extra_env_never_moves_path_tmpdir_or_home() {
    let entries = [("PATH", "/nope"), ("TMPDIR", "/tmp"), ("HOME", "/root"), ("OPENCODE_CONFIG_CONTENT", "{}")];
    let env = with_extra(AgentAdapterId::Opencode, &entries);
    assert_eq!(get(&env, "PATH"), Some(SESSION_PATH));
    assert_eq!(get(&env, "TMPDIR"), Some(TMP_DIR));
    assert_eq!(get(&env, "HOME"), Some(HOME_DIR));
    assert_eq!(get(&env, "OPENCODE_CONFIG_CONTENT"), Some("{}"));
}

/// the account binding wins over anything extraEnv sets
#[test]
fn the_account_binding_wins_over_extra_env() {
    let env = build_provider_env(BuildProviderEnvInput {
        account_home_dir: Some("/accounts/codex/home".into()),
        extra_env: extra(&[("CODEX_HOME", "/somewhere/else")]),
        ..base(AgentAdapterId::Codex)
    });
    assert_eq!(get(&env, "CODEX_HOME"), Some("/accounts/codex/home"));
}

/// undefined values are dropped, never stringified
#[test]
fn undefined_values_are_dropped() {
    let extra_env = IndexMap::from([("MAYBE".to_owned(), None), ("REAL".to_owned(), Some("1".to_owned()))]);
    let env = build_provider_env(BuildProviderEnvInput { extra_env, ..base(AgentAdapterId::Claude) });
    assert!(!env.contains_key("MAYBE"));
    assert_eq!(get(&env, "REAL"), Some("1"));
}

/// every adapter's launch carries its own launch marker, which no launcher env shadows
#[test]
fn every_launch_carries_its_own_marker() {
    for adapter in [AgentAdapterId::Claude, AgentAdapterId::Codex, AgentAdapterId::Opencode, AgentAdapterId::Grok] {
        let env = build_provider_env(BuildProviderEnvInput {
            launch_id: format!("launch-of-{adapter}"),
            extra_env: extra(&[("ORQUESTER_AGENT_LAUNCH", "a-launcher-env-value")]),
            ..base(adapter)
        });
        assert_eq!(get(&env, "ORQUESTER_AGENT_LAUNCH"), Some(format!("launch-of-{adapter}").as_str()));
    }
}

/// the plugins' preload is appended after a launcher NODE_OPTIONS, and absent without one
#[test]
fn the_preload_is_appended_after_a_launcher_node_options() {
    let preload = "/srv/orq/daemon/plugins/ts-rust/preload.cjs";
    let with_preload = |entries: &[(&str, &str)]| {
        let input = base(AgentAdapterId::Codex);
        build_provider_env(BuildProviderEnvInput { node_preload_path: Some(preload.into()), extra_env: extra(entries), ..input })
    };
    assert!(!build_provider_env(base(AgentAdapterId::Claude)).contains_key("NODE_OPTIONS"));
    let own = with_extra(AgentAdapterId::Claude, &[("NODE_OPTIONS", "--no-warnings")]);
    assert_eq!(get(&own, "NODE_OPTIONS"), Some("--no-warnings"));
    assert_eq!(get(&with_preload(&[]), "NODE_OPTIONS"), Some(format!("--require \"{preload}\"").as_str()));
    let both = with_preload(&[("NODE_OPTIONS", "--no-warnings")]);
    assert_eq!(get(&both, "NODE_OPTIONS"), Some(format!("--no-warnings --require \"{preload}\"").as_str()));
}

/// providerNodePreload: only an existing preload with tsc-rs turned on
#[test]
fn provider_node_preload_needs_the_file_and_the_plugin_on() {
    let dir = temp_dir("orq-provider-preload-");
    let appdir = dir.path();
    let preload = ts_rust_preload_path(appdir);
    let config = plugins_config_path(appdir);
    let write = |path: &str, text: &str| {
        fs::mkdir(&rt::path::dirname(path), rt::fs::MkdirOptions::RECURSIVE).unwrap();
        fs::write_file(path, text).unwrap();
    };
    let state = |record: Value| json!({ "version": 1, "plugins": { "ts-rust": record, "other": { "kept": true } } }).to_string();

    assert_eq!(provider_node_preload(appdir), None, "nothing on disk");
    write(&config, &state(json!({ "enabled": true })));
    assert_eq!(provider_node_preload(appdir), None, "enabled, but no preload file yet");

    write(&preload, "// preload\n");
    assert_eq!(provider_node_preload(appdir), Some(preload));

    for (text, why) in [
        (state(json!({})), "off"),
        (state(json!({ "enabled": false, "enabledWorkspaces": ["jaso"] })), "off, with an older build's per-workspace list"),
        (json!({ "version": 1, "plugins": {} }).to_string(), "no ts-rust record"),
        (state(json!({ "enabled": "yes" })), "a malformed record"),
        ("{ not json".to_owned(), "a corrupt file"),
    ] {
        write(&config, &text);
        assert_eq!(provider_node_preload(appdir), None, "{why}");
    }
    fs::rm(&config, rt::fs::RmOptions::default()).unwrap();
    assert_eq!(provider_node_preload(appdir), None, "no plugins.json");
}

/// a Claude child gets CLAUDE_CODE_ENABLE_TODO_TOOLS=1 unless the launcher env set it
#[test]
fn a_claude_child_gets_the_todo_tools_unless_the_launcher_env_set_them() {
    const NAME: &str = "CLAUDE_CODE_ENABLE_TODO_TOOLS";
    assert_eq!(get(&build_provider_env(base(AgentAdapterId::Claude)), NAME), Some("1"));
    assert_eq!(get(&with_extra(AgentAdapterId::Claude, &[(NAME, "0")]), NAME), Some("0"), "the user's value wins");
    for adapter in [AgentAdapterId::Codex, AgentAdapterId::Opencode, AgentAdapterId::Grok] {
        assert_eq!(get(&build_provider_env(base(adapter)), NAME), None, "{adapter}");
    }
}

/// Not in the TS suite: Antigravity's denylist ignores case, and no account home is bound for it.
#[test]
fn antigravity_drops_its_credentials_in_any_case_and_binds_no_home() {
    let env = build_provider_env(BuildProviderEnvInput {
        account_home_dir: Some("/accounts/agy/home".into()),
        extra_env: extra(&[("gemini_api_key", "secret"), ("GEMINI_HOME", "/elsewhere"), ("GEMINI_MODEL", "pro")]),
        ..base(AgentAdapterId::Antigravity)
    });
    assert_eq!(get(&env, "gemini_api_key"), None);
    assert_eq!(get(&env, "GEMINI_HOME"), None);
    assert_eq!(get(&env, "GEMINI_MODEL"), Some("pro"));
    // The other adapters' lists are matched as they are spelled.
    assert_eq!(get(&with_extra(AgentAdapterId::Grok, &[("xai_api_key", "kept")]), "xai_api_key"), Some("kept"));
}
