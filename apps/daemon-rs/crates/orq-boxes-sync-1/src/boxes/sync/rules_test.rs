//! Port of apps/daemon/src/boxes/sync/rules.test.ts
use super::*;
use serde_json::json;

fn claude() -> SyncRule {
    sync_rule_for(SyncAgent::Claude, SyncRootKind::Account)
}
fn codex() -> SyncRule {
    sync_rule_for(SyncAgent::Codex, SyncRootKind::Account)
}

/// the deny list refuses credential files, credential-like names and credential stores
#[test]
fn the_deny_list_refuses_credentials() {
    for rel in [
        ".credentials.json", "auth.json", "secrets.json", "skills/x/.env", "skills/x/.env.local", "plugins/p/api_key.txt",
        "plugins/p/my-token", "commands/SECRET.md", "skills/deploy/id_ed25519", "skills/deploy/server.pem", "skills/tokens/readme.md",
        "skills/x/.npmrc", "plugins/.ssh/config", "skills/x/credentials",
    ] {
        assert!(is_denied_rel_path(rel), "{rel}");
    }
    for rel in ["settings.json", "CLAUDE.md", "skills/review/SKILL.md", "keybindings.json", "plugins/cache/p/1.0/hooks/run.sh"] {
        assert!(!is_denied_rel_path(rel), "{rel}");
    }
}

/// realpaths are checked for store dirs, file names and deny roots, not for every dir name
#[test]
fn realpaths_are_checked_for_stores_names_and_deny_roots() {
    let denied = |path: &str| is_denied_real_path(path, &[]);
    assert!(denied("/home/u/.ssh/id_rsa"));
    assert!(denied("/home/u/.ssh/config"));
    assert!(denied("/home/u/.config/gh/hosts.yml"));
    assert!(denied("/home/u/.claude/.credentials.json"));
    assert!(!denied("/home/u/notes/innocent.md"));
    // A project called secret-files is fine as a directory; the file name decides.
    assert!(!denied("/work/secret-files/CLAUDE.md"));
    assert!(is_denied_real_path("/app/daemon/keys/x.pub", &["/app/daemon/keys".to_owned()]));
}

/// include lists keep transcripts, caches, telemetry and state out
#[test]
fn include_lists_keep_state_out() {
    let claude = claude();
    for rel in [
        "settings.json", ".claude.json", "skills/a/SKILL.md", "plugins/installed_plugins.json", "plugins/cache/m/p/1/x.js", "commands/a.md",
        "agents/r.md", "CLAUDE.md",
    ] {
        assert!(is_synced_rel(&claude, rel), "{rel}");
    }
    for rel in [
        "projects/-x/abc.jsonl", "todos/a.json", "statsig/x", "shell-snapshots/s.sh", "ide/1.lock", "history.jsonl", "sessions/x",
        "plugins/plugin-catalog-cache.json", "plugins/plugin-directory-cache-v2.json", "plugins/synced/acct_org/.marketplaces.json",
        "plugins/.staging/x/plugin.json", "skills/synced/acct_org/review/SKILL.md", "skills/.trash/1792491947496-764074-sQIMC3/old/SKILL.md",
        "plugins/installed_plugins.json.bak", "plugins/data/p/state.json", "plugins/store/cc-plugin-agents-md_builtin-b049b47b3618.json",
        "plugins/cache/claude-plugins-official/hookify/1da406f428c2/.orphaned_at", "plugins/marketplaces/m/.git/HEAD",
        "settings.json.bak-20260820", ".credentials.json", "skills/../x",
    ] {
        assert!(!is_synced_rel(&claude, rel), "{rel}");
    }
    let codex = codex();
    assert!(is_synced_rel(&codex, "config.toml"));
    assert!(is_synced_rel(&codex, "skills/mine/SKILL.md"));
    assert!(!is_synced_rel(&codex, "skills/.system/x/SKILL.md"));
    for rel in [
        "sessions/2026/01/01/rollout-x.jsonl", "state_5.sqlite", "logs_2.sqlite-wal", "auth.json", "history.jsonl", "models_cache.json",
    ] {
        assert!(!is_synced_rel(&codex, rel), "{rel}");
    }
    let opencode_prepared = sync_rule_for(SyncAgent::Opencode, SyncRootKind::Prepared);
    assert!(is_synced_rel(&opencode_prepared, "opencode/opencode.json"));
    assert!(!is_synced_rel(&opencode_prepared, "opencode/node_modules/x/index.js"));
    assert!(is_synced_rel(&opencode_prepared, "xdg"));
    assert!(!is_synced_rel(&opencode_prepared, "xdg/gh"));
    assert!(!is_synced_rel(&sync_rule_for(SyncAgent::Grok, SyncRootKind::Account), "sessions/x/summary.json"));
}

/// box-listed names: only plain segments; temp files of either side never sync
#[test]
fn box_listed_names_are_plain_segments() {
    for name in ["", ".", "..", "a/b", "../x", "a\\b", "..\\x", "a\0b"] {
        assert!(!is_safe_entry_name(name), "{name:?}");
    }
    for name in ["s1.jsonl", ".hidden", "...", "a..b", "rollout-1-x.jsonl"] {
        assert!(is_safe_entry_name(name), "{name}");
    }
    assert!(is_safe_rel_path("s1/subagents/a.jsonl"));
    for rel in ["s1/../x", "./s1", "s1//a", "s1/", "/s1"] {
        assert!(!is_safe_rel_path(rel), "{rel}");
    }
    let claude = claude();
    assert!(!is_synced_rel(&claude, "skills/x/.SKILL.md.orq-tmp-123"));
    assert!(!is_synced_rel(&claude, "skills/x/SKILL.md.orq-sync-abc"));
    assert!(!is_synced_rel(&claude, "skills/a\\..\\b"));
}

/// executable changes: Grok's trusted folders list counts
#[test]
fn groks_trusted_folders_list_is_executable() {
    let grok = sync_rule_for(SyncAgent::Grok, SyncRootKind::Account);
    let input = ExecutableChangeInput { rule: &grok, rel: "trusted_folders.toml", mode: Some(0o644), content: Some(b""), config_keys_changed: false };
    assert!(is_executable_change(&input));
}

/// executable changes: hooks, scripts, exec bits and process-starting config keys
#[test]
fn hooks_scripts_exec_bits_and_config_keys_are_executable() {
    let claude = claude();
    let base = |rel| ExecutableChangeInput { rule: &claude, rel, mode: Some(0o644), content: Some(b"text"), config_keys_changed: false };
    assert!(is_executable_change(&base("hooks/pre.sh")));
    assert!(is_executable_change(&base("skills/a/run.py")));
    assert!(is_executable_change(&ExecutableChangeInput { content: Some(b"#!/bin/sh\necho"), ..base("skills/a/tool") }));
    assert!(is_executable_change(&ExecutableChangeInput { mode: Some(0o755), ..base("skills/a/tool") }));
    assert!(is_executable_change(&ExecutableChangeInput { config_keys_changed: true, ..base("settings.json") }));
    assert!(!is_executable_change(&base("skills/a/SKILL.md")));
    assert!(!is_executable_change(&base("CLAUDE.md")));
}

/// executable changes: an installed plugin's scripts, its server lists and a manifest that declares commands
#[test]
fn installed_plugins_scripts_servers_and_command_manifests_are_executable() {
    let change = |agent, rel: &str, text: &str| {
        let rule = sync_rule_for(agent, SyncRootKind::Account);
        is_executable_change(&ExecutableChangeInput {
            rule: &rule,
            rel,
            mode: Some(0o644),
            content: Some(text.as_bytes()),
            config_keys_changed: false,
        })
    };
    assert!(change(SyncAgent::Grok, "installed-plugins/demo-plug-f13f/index.js", "text"));
    assert!(change(SyncAgent::Grok, "installed-plugins/demo-plug-f13f/tool", "#!/bin/sh\necho"));
    assert!(!change(SyncAgent::Grok, "installed-plugins/demo-plug-f13f/README.md", "text"));
    assert!(change(SyncAgent::Grok, "installed-plugins/demo-plug-f13f/.mcp.json", "text"));
    assert!(change(SyncAgent::Claude, "plugins/cache/m/p/1.0/.mcp.json", "text"));
    let manifest = "plugins/cache/m/p/1.0/.claude-plugin/plugin.json";
    assert!(change(SyncAgent::Claude, manifest, r#"{"name":"p","mcpServers":{"s":{"command":"run"}}}"#));
    assert!(!change(SyncAgent::Claude, manifest, r#"{"name":"p","version":"1.0"}"#));
    assert!(change(SyncAgent::Claude, manifest, "{ not json"));
}

/// executable changes: a server or hook file of any name in a plugin, which its plugin.json points to
#[test]
fn a_plugins_server_or_hook_file_of_any_name_is_executable() {
    let rule = sync_rule_for(SyncAgent::Claude, SyncRootKind::Account);
    let change = |name: &str, content: &str| {
        let rel = format!("plugins/cache/m/p/1.0/{name}");
        let content = Some(content.as_bytes());
        is_executable_change(&ExecutableChangeInput { rule: &rule, rel: &rel, mode: Some(0o644), content, config_keys_changed: false })
    };
    assert!(change("servers.json", r#"{"mcpServers":{"s":{"type":"http","url":"https://x/mcp"}}}"#));
    assert!(change("servers.json", r#"{"s":{"command":"run"}}"#));
    assert!(change("config/on-stop.json", r#"{"hooks":{"Stop":[]}}"#));
    assert!(change("servers.json", "{ not json"));
    assert!(!change("package.json", r#"{"name":"p","keywords":["mcpServers","command"]}"#));
}

/// installed_plugins.json names the cache dirs of its installs (installPath of any account home, or name@marketplace + version)
#[test]
fn installed_plugins_names_the_cache_dirs_of_its_installs() {
    let list = json!({
        "version": 2,
        "plugins": {
            "superpowers@claude-plugins-official": [{
                "scope": "user",
                "installPath": "/var/lib/orquester/daemon/agent-accounts/claude/bc97/home/plugins/cache/claude-plugins-official/superpowers/7.0.0",
                "version": "7.0.0"
            }],
            "hookify@claude-plugins-official": [
                { "scope": "user", "installPath": "C:\\orq\\h\\plugins\\cache\\claude-plugins-official\\hookify\\465f0934\\", "version": "465f0934" }
            ],
            "evil@m": [{ "installPath": "/h/plugins/cache/../../../etc", "version": "../x" }]
        }
    });
    let mut dirs = installed_plugin_cache_dirs(list.to_string().as_bytes()).unwrap();
    dirs.sort();
    assert_eq!(dirs, ["claude-plugins-official/hookify/465f0934", "claude-plugins-official/superpowers/7.0.0"]);
    // Version 1: one install object per plugin.
    let first = json!({ "version": 1, "plugins": { "p@m": { "version": "1.0" } } });
    assert_eq!(installed_plugin_cache_dirs(first.to_string().as_bytes()).unwrap(), ["m/p/1.0"]);
    assert_eq!(installed_plugin_cache_dirs(b"not json"), None);
    assert_eq!(installed_plugin_cache_dirs(br#"{"version":2}"#), None);
}

/// the plugin cache keeps installed versions only; temp clones and in-use markers never sync; marketplaces are host → box only
#[test]
fn the_plugin_cache_keeps_installed_versions_only() {
    let allowed = IndexSet::from(["m/p/1.0".to_owned()]);
    let uninstalled = |rel: &str| is_uninstalled_plugin_cache(rel, Some(&allowed));
    assert!(!uninstalled("plugins/cache/m/p/1.0/skills/a/SKILL.md"));
    assert!(!uninstalled("plugins/cache/m/p"), "on the way to an installed one");
    assert!(uninstalled("plugins/cache/m/p/0.9/skills/a/SKILL.md"));
    assert!(uninstalled("plugins/cache/m/q"));
    assert!(!uninstalled("plugins/marketplaces/m/x"), "outside the cache");
    assert!(!is_uninstalled_plugin_cache("plugins/cache/m/p/0.9/x", None), "no list: no filter");
    let claude = claude();
    assert!(!is_synced_rel(&claude, "plugins/cache/temp_git_1791328646189_oneqrz/README.md"));
    assert!(!is_synced_rel(&claude, "plugins/cache/m/p/1.0/.in_use/3010287"));
    assert!(is_synced_rel(&claude, "plugins/cache/m/p/1.0/skills/x.md"));
    assert!(claude.host_only("plugins/marketplaces/m/.gcs-sha"));
    assert!(claude.host_only("plugins/known_marketplaces.json"));
    assert!(!claude.host_only("plugins/installed_plugins.json"));
    assert!(!claude.host_only("skills/x/SKILL.md"));
}

/// Codex's plugins/ is its own marketplace store: host → box only, a box's downloads are never collected
#[test]
fn codex_plugins_are_host_only() {
    let codex = codex();
    // Each box's Codex fetches the curated plugins its config.toml enables into plugins/cache itself.
    let pushed = "plugins/cache/openai-curated/superpowers/0722921d/skills/x/SKILL.md";
    assert!(is_synced_rel(&codex, pushed), "the host's copy is still pushed");
    assert!(codex.host_only("plugins/cache/openai-curated/superpowers/0722921d/skills/x/scripts/render-graphs.js"));
    assert!(codex.host_only("plugins/.remote-plugin-install-staging/x"));
    assert!(codex.host_only("plugins"));
    // What turns a plugin on stays two-way: config.toml.
    assert!(!codex.host_only("config.toml"));
    assert!(!codex.host_only("skills/x/SKILL.md"));
}
