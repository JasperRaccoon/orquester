//! Port of apps/daemon/src/agent-timeout-env.test.ts
use orq_config_3::config_pkg::SubagentCacheTtl;
use orq_root_6::sessions::SessionExtraEnv;
use orq_root_7::daemon_index::{ClaudeLaunchOptions, build_agent_launch_env};
use rt::env::Env;

const FIVE_MINUTES: SubagentCacheTtl = SubagentCacheTtl::FiveMinutes;
const ONE_HOUR: SubagentCacheTtl = SubagentCacheTtl::OneHour;

const fn claude(timeout_minutes: i64, subagent_cache_ttl: SubagentCacheTtl) -> ClaudeLaunchOptions {
    ClaudeLaunchOptions { timeout_minutes, subagent_cache_ttl }
}
fn account_env<const N: usize>(vars: [(&str, &str); N]) -> SessionExtraEnv {
    SessionExtraEnv { env: vars.map(|(key, value)| (key.to_owned(), value.to_owned())).into_iter().collect::<Env>(), ..Default::default() }
}

/// a claude launch under a managed account carries the timeout env and keeps the account
#[test]
fn a_claude_launch_under_a_managed_account_carries_the_timeout_env_and_keeps_the_account() {
    let account = SessionExtraEnv {
        unset: vec!["ANTHROPIC_API_KEY".into()],
        account_id: Some("acct-1".into()),
        ..account_env([("CLAUDE_CONFIG_DIR", "/from-account"), ("API_TIMEOUT_MS", "1")])
    };
    let merged = build_agent_launch_env("claude", &claude(30, FIVE_MINUTES), Some(&account)).unwrap();
    assert_eq!(merged.env["API_TIMEOUT_MS"], "1800000");
    assert_eq!(merged.env["CLAUDE_STREAM_IDLE_TIMEOUT_MS"], "1800000");
    assert_eq!(merged.env["CLAUDE_BYTE_STREAM_IDLE_TIMEOUT_MS"], "1800000");
    assert_eq!(merged.env["CLAUDE_CONFIG_DIR"], "/from-account");
    assert_eq!(merged.account_id.as_deref(), Some("acct-1"));
    assert_eq!(merged.unset, ["ANTHROPIC_API_KEY"]);
}

/// plain claude (no managed account) still carries the timeout env
#[test]
fn plain_claude_still_carries_the_timeout_env() {
    let merged = build_agent_launch_env("claude", &claude(15, FIVE_MINUTES), None).unwrap();
    assert_eq!(merged.env["CLAUDE_BYTE_STREAM_IDLE_TIMEOUT_MS"], "900000");
}

/// a non-claude launcher composes to no timeout keys
#[test]
fn a_non_claude_launcher_composes_to_no_timeout_keys() {
    for id in ["codex", "grok", "claudex", "claudemix"] {
        let merged = build_agent_launch_env(id, &claude(30, ONE_HOUR), Some(&account_env([("CODEX_HOME", "/x")]))).unwrap();
        assert_eq!(merged.env.get("CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL"), None, "{id}");
        assert_eq!(merged.env.get("CLAUDE_BYTE_STREAM_IDLE_TIMEOUT_MS"), None, "{id}");
        assert_eq!(merged.env.get("CLAUDE_STREAM_IDLE_TIMEOUT_MS"), None, "{id}");
        assert_eq!(merged.env.get("API_TIMEOUT_MS"), None, "{id}");
        assert_eq!(merged.env["CODEX_HOME"], "/x", "{id}");
    }
}

/// a claude launch carries the subagent cache lifetime, over whatever the account env says
#[test]
fn a_claude_launch_carries_the_subagent_cache_lifetime_over_the_account_env() {
    const TTL: &str = "CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL";
    for (ttl, text) in [(ONE_HOUR, "1h"), (FIVE_MINUTES, "5m")] {
        let merged = build_agent_launch_env("claude", &claude(30, ttl), Some(&account_env([(TTL, "stale")])));
        assert_eq!(merged.unwrap().env[TTL], text);
    }
    assert_eq!(build_agent_launch_env("claude", &claude(30, ONE_HOUR), None).unwrap().env[TTL], "1h");
}
