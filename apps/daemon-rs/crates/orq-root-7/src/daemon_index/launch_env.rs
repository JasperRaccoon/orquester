//! The launch env of one agent: the managed account's, plus the Claude harness options. A chat thread and a terminal launch get exactly
//! the same one.
use orq_config_3::config_pkg::SubagentCacheTtl;
use orq_root_6::sessions::SessionExtraEnv;

/// The Claude harness options of a launch ([`build_agent_launch_env`]'s `claude`).
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeLaunchOptions {
    pub timeout_minutes: i64,
    pub subagent_cache_ttl: SubagentCacheTtl,
}

/// Add the Claude harness options while preserving the managed account and credential removals.
pub fn build_agent_launch_env(entry_id: &str, claude: &ClaudeLaunchOptions, account_env: Option<&SessionExtraEnv>) -> Option<SessionExtraEnv> {
    let is_claude = entry_id == "claude";
    if account_env.is_none() && !is_claude {
        return None;
    }
    let mut merged = account_env.cloned().unwrap_or_default();
    if is_claude {
        let ms = (claude.timeout_minutes * 60_000).to_string();
        for key in ["API_TIMEOUT_MS", "CLAUDE_STREAM_IDLE_TIMEOUT_MS", "CLAUDE_BYTE_STREAM_IDLE_TIMEOUT_MS"] {
            merged.env.insert(key.to_owned(), ms.clone());
        }
        // Takes precedence over `subagentPromptCacheTtl` in Claude's own settings.
        merged.env.insert("CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL".to_owned(), claude.subagent_cache_ttl.to_string());
    }
    Some(merged)
}
