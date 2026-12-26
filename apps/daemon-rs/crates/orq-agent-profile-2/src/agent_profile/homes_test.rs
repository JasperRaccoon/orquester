//! Port of apps/daemon/src/agent-profile/homes.test.ts
use super::*;

const HOME: &str = "/home/daemon";

fn env(entries: &[(&str, &str)]) -> Env {
    entries.iter().map(|&(name, value)| (name.to_owned(), value.to_owned())).collect()
}

/// resolveAgentHomes: the CLIs' defaults under HOME when no variable is set
#[test]
fn defaults_under_home() {
    let expected = AgentHomes {
        home: HOME.into(),
        claude_dir: "/home/daemon/.claude".into(),
        claude_json: "/home/daemon/.claude.json".into(),
        codex_home: "/home/daemon/.codex".into(),
        grok_home: "/home/daemon/.grok".into(),
        opencode_dir: "/home/daemon/.config/opencode".into(),
        agents_skills_dir: "/home/daemon/.agents/skills".into(),
    };
    assert_eq!(resolve_agent_homes(&env(&[]), Some(HOME)), expected);
}

/// resolveAgentHomes: every override variable wins, and CLAUDE_CONFIG_DIR moves .claude.json with it
#[test]
fn every_override_wins() {
    let variables = env(&[
        ("CLAUDE_CONFIG_DIR", "/cfg/claude"),
        ("CODEX_HOME", "/cfg/codex"),
        ("GROK_HOME", "/cfg/grok"),
        ("OPENCODE_CONFIG_DIR", "/cfg/opencode"),
    ]);
    let homes = resolve_agent_homes(&variables, Some(HOME));
    assert_eq!(homes.claude_dir, "/cfg/claude");
    assert_eq!(homes.claude_json, "/cfg/claude/.claude.json");
    assert_eq!(homes.codex_home, "/cfg/codex");
    assert_eq!(homes.grok_home, "/cfg/grok");
    // OPENCODE_CONFIG_DIR is loaded IN ADDITION to the global dir, never instead of it.
    assert_eq!(homes.opencode_dir, "/home/daemon/.config/opencode");
    // ~/.agents/skills has no override: it is always under HOME.
    assert_eq!(homes.agents_skills_dir, "/home/daemon/.agents/skills");
}

/// resolveAgentHomes: an empty variable counts as unset, as in agent-hooks and agent-accounts
#[test]
fn an_empty_variable_counts_as_unset() {
    let names = ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "GROK_HOME", "OPENCODE_CONFIG_DIR", "XDG_CONFIG_HOME"];
    let homes = resolve_agent_homes(&env(&names.map(|name| (name, ""))), Some(HOME));
    assert_eq!(homes.claude_dir, "/home/daemon/.claude");
    assert_eq!(homes.claude_json, "/home/daemon/.claude.json");
    assert_eq!(homes.codex_home, "/home/daemon/.codex");
    assert_eq!(homes.grok_home, "/home/daemon/.grok");
    assert_eq!(homes.opencode_dir, "/home/daemon/.config/opencode");
}

/// resolveAgentHomes: OpenCode's global dir follows XDG_CONFIG_HOME, as OpenCode's own `Global.Path.config` does
#[test]
fn opencode_follows_xdg_config_home() {
    let xdg = ("XDG_CONFIG_HOME", "/xdg");
    assert_eq!(resolve_agent_homes(&env(&[xdg]), Some(HOME)).opencode_dir, "/xdg/opencode");
    let both = env(&[xdg, ("OPENCODE_CONFIG_DIR", "/extra/opencode")]);
    let displaced = "the additive OPENCODE_CONFIG_DIR never displaces it";
    assert_eq!(resolve_agent_homes(&both, Some(HOME)).opencode_dir, "/xdg/opencode", "{displaced}");
}
