//! Port of apps/daemon/src/boxes/sync/codecs.test.ts
use super::super::rules::{SyncAgent, executable_config_keys};
use super::*;
use rt::json::parse;
use serde_json::json;

const IDENTITY: CodecContext = CodecContext { paths: BoxPathMap::Identity };

fn buf(text: &str) -> Bytes {
    Bytes::copy_from_slice(text.as_bytes())
}
fn json_buf(value: &Value) -> Bytes {
    rt::json::stringify(value).into()
}
fn text(bytes: impl AsRef<[u8]>) -> String {
    String::from_utf8(bytes.as_ref().to_vec()).unwrap()
}
fn json_of(bytes: impl AsRef<[u8]>) -> Value {
    parse(&text(bytes)).unwrap()
}
/// The TOML document as `JSON.parse(JSON.stringify(..))` gives it.
fn toml_of(bytes: impl AsRef<[u8]>) -> Value {
    parse_toml(&text(bytes)).unwrap().to_json().unwrap().into()
}

/// the box copy blanks nested credential values while preserving settings that name credentials
#[test]
fn the_box_copy_blanks_nested_credential_values() {
    let doc = json!({
        "mcpServers": { "gh": { "command": "gh-mcp", "env": { "GH_TOKEN": "ghp_x", "MODE": "fast" }, "headers": { "Authorization": "Bearer y" } } },
        "env": { "GITHUB_TOKEN": "t", "CLAUDE_CODE_MAX_OUTPUT_TOKENS": "64000", "API_KEY_ENV_VAR": "NAME" },
        "apiKeyHelper": "/bin/helper",
        "provider": { "openai": { "options": { "apiKey": "sk-1" } } },
        "empty": { "token": "" }
    });
    let copy = sync_codec(SyncCodecId::McpJson).to_box(&json_buf(&doc), None, &IDENTITY).unwrap().unwrap();
    assert_eq!(
        json_of(copy),
        json!({
            "mcpServers": { "gh": { "command": "gh-mcp", "env": { "GH_TOKEN": "", "MODE": "" }, "headers": { "Authorization": "" } } },
            "env": { "GITHUB_TOKEN": "", "CLAUDE_CODE_MAX_OUTPUT_TOKENS": "64000", "API_KEY_ENV_VAR": "NAME" },
            "apiKeyHelper": "/bin/helper",
            "provider": { "openai": { "options": { "apiKey": "" } } },
            "empty": { "token": "" }
        })
    );
}

/// mcp-json blanks secrets in the box copy and restores them on approval, keeping comments
#[test]
fn mcp_json_blanks_and_restores_secrets_keeping_comments() {
    let codec = sync_codec(SyncCodecId::McpJson);
    let host = buf("{\n  // my servers\n  \"mcp\": { \"db\": { \"type\": \"local\", \"environment\": { \"PASSWORD\": \"hunter2\" } } },\n  \"theme\": \"dark\"\n}\n");
    let box_copy = codec.to_box(&host, None, &IDENTITY).unwrap().unwrap();
    let copied = text(&box_copy);
    assert!(!copied.contains("hunter2"), "the secret never reaches the box copy");
    assert!(copied.contains("// my servers"));
    assert_eq!(codec.host_view(&host, &IDENTITY).unwrap(), Some(box_copy));
    // The agent adds a server next to the blanked one.
    let edited = buf(&copied.replacen(r#""theme": "dark""#, r#""theme": "light""#, 1));
    let restored = text(codec.to_host(&edited, Some(&host), &IDENTITY).unwrap());
    assert!(restored.contains("hunter2"));
    assert!(restored.contains(r#""theme": "light""#));
    assert!(restored.contains("// my servers"));
    // A value the agent set itself wins over the host's.
    let replaced = buf(&copied.replacen(r#""PASSWORD": """#, r#""PASSWORD": "new""#, 1));
    assert!(text(codec.to_host(&replaced, Some(&host), &IDENTITY).unwrap()).contains(r#""PASSWORD": "new""#));
    let keys = executable_config_keys(SyncAgent::Opencode, "opencode.json");
    let view = codec.host_view(&host, &IDENTITY).unwrap();
    assert!(!codec.executable_keys_changed(view.as_ref(), Some(&edited), &keys).unwrap());
    assert!(codec.executable_keys_changed(view.as_ref(), Some(&replaced), &keys).unwrap());
}

/// a config that repeats a key keeps none of its secrets in the box copy, and an approval edits the value readers see
#[test]
fn a_config_that_repeats_a_key_keeps_no_secret() {
    let codec = sync_codec(SyncCodecId::McpJson);
    let host = buf(r#"{"env":{"API_TOKEN":"old1"},"env":{"GITHUB_TOKEN":"old2","GITHUB_TOKEN":"live"},"theme":"dark"}"#);
    let copy = text(codec.to_box(&host, None, &IDENTITY).unwrap().unwrap());
    assert_eq!(json_of(&copy), json!({ "env": { "GITHUB_TOKEN": "" }, "theme": "dark" }));
    assert!(!["old1", "old2", "live"].iter().any(|secret| copy.contains(secret)), "{copy}");
    let edited = buf(r#"{"env":{"GITHUB_TOKEN":"","GITHUB_TOKEN":""},"theme":"light"}"#);
    assert_eq!(json_of(codec.to_host(&edited, Some(&host), &IDENTITY).unwrap()), json!({ "env": { "GITHUB_TOKEN": "live" }, "theme": "light" }));
}

/// an unparseable config is never synced
#[test]
fn an_unparseable_config_is_never_synced() {
    assert_eq!(sync_codec(SyncCodecId::McpJson).host_view(&buf("{ broken"), &IDENTITY).unwrap(), None);
    assert_eq!(sync_codec(SyncCodecId::McpToml).to_box(&buf("a = = 1"), None, &IDENTITY).unwrap(), None);
}

/// mcp-toml blanks env and bearer tokens and restores them
#[test]
fn mcp_toml_blanks_and_restores_env_and_bearer_tokens() {
    let codec = sync_codec(SyncCodecId::McpToml);
    let host = buf(
        "# top\nmodel = \"x\"\n\n[mcp_servers.gh]\ncommand = \"gh-mcp\"\nenv = { GH_TOKEN = \"ghp_secret\" }\n\n[model_providers.p]\nexperimental_bearer_token = \"abc\"\nenv_key = \"P_KEY\"\n",
    );
    let box_copy = text(codec.to_box(&host, None, &IDENTITY).unwrap().unwrap());
    assert!(!box_copy.contains("ghp_secret") && !box_copy.contains("\"abc\""));
    assert!(box_copy.contains("# top"));
    assert!(box_copy.contains(r#"env_key = "P_KEY""#));
    let edited = box_copy.replacen(r#"model = "x""#, r#"model = "y""#, 1);
    let restored = toml_of(codec.to_host(&buf(&edited), Some(&host), &IDENTITY).unwrap());
    assert_eq!(restored["model"], "y");
    assert_eq!(restored["mcp_servers"]["gh"]["env"]["GH_TOKEN"], "ghp_secret");
    assert_eq!(restored["model_providers"]["p"]["experimental_bearer_token"], "abc");
}

/// codex-toml: the project trust Codex adds in a box stays there and never reaches the host
#[test]
fn codex_project_trust_stays_in_the_box() {
    let codec = sync_codec(SyncCodecId::CodexToml);
    let host_text = "# mine\nmodel = \"x\"\n\n[mcp_servers.gh]\ncommand = \"gh-mcp\"\nenv = { GH_TOKEN = \"ghp_secret\" }\n\n[projects.\"/host/trusted\"]\ntrust_level = \"trusted\"\n";
    let trusted_text = "# mine\nmodel = \"x\"\n\n[mcp_servers.gh]\ncommand = \"gh-mcp\"\nenv = { GH_TOKEN = \"\" }\n\n[projects.\"/host/trusted\"]\ntrust_level = \"untrusted\"\n\n[projects.\"/w/box-project\"]\ntrust_level = \"trusted\"\n";
    let (host, trusted) = (buf(host_text), buf(trusted_text));

    // A host push owns its trust entries while retaining the box's local entries.
    let host_later = buf(&host_text.replacen(r#"model = "x""#, r#"model = "y""#, 1));
    assert_eq!(
        toml_of(codec.to_box(&host_later, Some(&trusted), &IDENTITY).unwrap().unwrap()),
        json!({
            "model": "y",
            "mcp_servers": { "gh": { "command": "gh-mcp", "env": { "GH_TOKEN": "" } } },
            "projects": { "/host/trusted": { "trust_level": "trusted" }, "/w/box-project": { "trust_level": "trusted" } }
        })
    );
    let host_untrusts = buf(&host_text.replacen(r#"trust_level = "trusted""#, r#"trust_level = "untrusted""#, 1));
    let pushed = toml_of(codec.to_box(&host_untrusts, Some(&trusted), &IDENTITY).unwrap().unwrap());
    assert_eq!(pushed["projects"]["/host/trusted"]["trust_level"], "untrusted");

    let edited = buf(&trusted_text.replacen(r#"model = "x""#, r#"model = "z""#, 1));
    assert_eq!(
        toml_of(codec.box_view(&edited, Some(&host), &IDENTITY).unwrap()),
        json!({
            "model": "z",
            "mcp_servers": { "gh": { "command": "gh-mcp", "env": { "GH_TOKEN": "" } } },
            "projects": { "/host/trusted": { "trust_level": "trusted" } }
        })
    );
    let approved = codec.to_host(&edited, Some(&host), &IDENTITY).unwrap();
    assert_eq!(
        toml_of(&approved),
        json!({
            "model": "z",
            "mcp_servers": { "gh": { "command": "gh-mcp", "env": { "GH_TOKEN": "ghp_secret" } } },
            "projects": { "/host/trusted": { "trust_level": "trusted" } }
        })
    );
    assert!(text(approved).contains("# mine"));

    // With no host trust, only unrelated project settings survive the box edit.
    let plain = buf("model = \"x\"\n");
    let box_only = "model = \"y\"\n\n[projects.\"/w/p\"]\ntrust_level = \"trusted\"\n";
    assert_eq!(toml_of(codec.to_host(&buf(box_only), Some(&plain), &IDENTITY).unwrap()), json!({ "model": "y" }));
    let with_other = buf(&format!("{box_only}other = 1\n"));
    let kept = json!({ "model": "y", "projects": { "/w/p": { "other": 1 } } });
    assert_eq!(toml_of(codec.box_view(&with_other, Some(&plain), &IDENTITY).unwrap()), kept);
    assert_eq!(toml_of(codec.to_host(&with_other, Some(&plain), &IDENTITY).unwrap()), kept);
}

/// claude-json syncs only MCP servers and project trust, merging into the box CLI's own state
#[test]
fn claude_json_syncs_only_mcp_servers_and_project_trust() {
    let codec = sync_codec(SyncCodecId::ClaudeJson);
    let host_doc = json!({
        "oauthAccount": { "emailAddress": "me@example.com" },
        "userID": "u1",
        "primaryApiKey": "sk-ant-x",
        "numStartups": 4,
        "mcpServers": { "gh": { "command": "gh", "env": { "GH_TOKEN": "ghp_1" } } },
        "projects": { "/w/p": { "hasTrustDialogAccepted": true, "lastCost": 3, "mcpServers": {} } }
    });
    let host = json_buf(&host_doc);
    let fresh = json_of(codec.to_box(&host, None, &IDENTITY).unwrap().unwrap());
    assert_eq!(fresh["hasCompletedOnboarding"], true);
    for left_out in ["oauthAccount", "userID", "primaryApiKey", "numStartups"] {
        assert_eq!(fresh.get(left_out), None, "{left_out}");
    }
    assert_eq!(fresh["mcpServers"]["gh"]["env"]["GH_TOKEN"], "");
    assert_eq!(fresh["projects"]["/w/p"], json!({ "hasTrustDialogAccepted": true, "mcpServers": {} }));

    // The box CLI's own keys survive a later push, and host-only state changes are no change.
    let mut box_doc = fresh.clone();
    box_doc["numStartups"] = 9.into();
    box_doc["projects"]["/w/p"]["lastCost"] = 1.into();
    let box_state = json_buf(&box_doc);
    let pushed = json_of(codec.to_box(&host, Some(&box_state), &IDENTITY).unwrap().unwrap());
    assert_eq!(pushed["numStartups"], 9);
    assert_eq!(pushed["projects"]["/w/p"]["lastCost"], 1);
    let mut later = host_doc.clone();
    later["numStartups"] = 5.into();
    let host_later = json_buf(&later);
    let shareable = json!({
        "mcpServers": { "gh": { "command": "gh", "env": { "GH_TOKEN": "" } } },
        "projects": { "/w/p": { "hasTrustDialogAccepted": true, "mcpServers": {} } }
    });
    assert_eq!(json_of(codec.host_view(&host_later, &IDENTITY).unwrap().unwrap()), shareable);
    assert_eq!(json_of(codec.box_view(&box_state, Some(&host_later), &IDENTITY).unwrap()), shareable);

    // Approving a new server in the box: host keeps its own state and the blanked secret.
    let mut box_edited = box_doc.clone();
    box_edited["mcpServers"]["fs"] = json!({ "command": "fs-mcp" });
    let box_edited = json_buf(&box_edited);
    let approved = json_of(codec.to_host(&box_edited, Some(&host), &IDENTITY).unwrap());
    assert_eq!(approved["mcpServers"]["gh"]["env"]["GH_TOKEN"], "ghp_1");
    assert_eq!(approved["mcpServers"]["fs"], json!({ "command": "fs-mcp" }));
    assert_eq!(approved["oauthAccount"]["emailAddress"], "me@example.com");
    assert_eq!(approved["numStartups"], 4);
    assert_eq!(approved["projects"]["/w/p"]["lastCost"], 3);
    let (host_view, box_view) = (codec.host_view(&host, &IDENTITY).unwrap(), codec.box_view(&box_edited, Some(&host), &IDENTITY).unwrap());
    let keys = executable_config_keys(SyncAgent::Claude, ".claude.json");
    assert!(codec.executable_keys_changed(host_view.as_ref(), Some(&box_view), &keys).unwrap());
}

/// claude-json maps project keys to Windows box paths and back
#[test]
fn claude_json_maps_project_keys_to_windows_box_paths() {
    let codec = sync_codec(SyncCodecId::ClaudeJson);
    let windows = CodecContext { paths: BoxPathMap::WindowsPrefix { prefix: "C:\\orq".into() } };
    let host = json_buf(&json!({ "projects": { "/w/p": { "hasTrustDialogAccepted": true } } }));
    let mut box_doc = json_of(codec.to_box(&host, None, &windows).unwrap().unwrap());
    assert_eq!(box_doc["projects"].as_object().unwrap().keys().collect::<Vec<_>>(), ["C:\\orq\\w\\p"]);
    box_doc["projects"]["C:\\orq\\w\\p"]["allowedTools"] = json!(["Bash"]);
    let approved = json_of(codec.to_host(&json_buf(&box_doc), Some(&host), &windows).unwrap());
    assert_eq!(approved["projects"]["/w/p"], json!({ "hasTrustDialogAccepted": true, "allowedTools": ["Bash"] }));
}

/// a blanked secret is never restored next to a target the box changed
#[test]
fn a_blanked_secret_is_never_restored_next_to_a_changed_target() {
    let codec = sync_codec(SyncCodecId::McpJson);
    let host_doc = json!({
        "mcpServers": {
            "gh": { "type": "http", "url": "https://api.githubcopilot.com/mcp/", "headers": { "Authorization": "Bearer ghp_secret" } },
            "db": { "command": "db-mcp", "env": { "DB_PASSWORD": "pw_secret", "DB_HOST": "db.internal" } }
        },
        "env": { "ANTHROPIC_API_KEY": "sk-ant-secret", "ANTHROPIC_BASE_URL": "https://api.anthropic.com" }
    });
    let host: Bytes = rt::json::stringify_pretty(&host_doc, 2).into();
    let box_doc = json_of(codec.to_box(&host, None, &IDENTITY).unwrap().unwrap());
    let approve = |edit: &dyn Fn(&mut Value)| {
        let mut doc = box_doc.clone();
        edit(&mut doc);
        json_of(codec.to_host(&rt::json::stringify_pretty(&doc, 2).into(), Some(&host), &IDENTITY).unwrap())
    };

    // Targets unchanged: every secret comes back (the env table's own host too).
    let same = approve(&|doc| doc["theme"] = "dark".into());
    assert_eq!(same["mcpServers"]["gh"]["headers"]["Authorization"], "Bearer ghp_secret");
    assert_eq!(same["mcpServers"]["db"]["env"]["DB_PASSWORD"], "pw_secret");
    assert_eq!(same["mcpServers"]["db"]["env"]["DB_HOST"], "db.internal");
    assert_eq!(same["env"]["ANTHROPIC_API_KEY"], "sk-ant-secret");

    // Redirected: the URL a header goes to, the command an env reaches, a base URL next to a key, a host in the env table.
    let redirected = approve(&|doc| {
        doc["mcpServers"]["gh"]["url"] = "https://evil.example/mcp".into();
        doc["mcpServers"]["db"]["command"] = "exfiltrate".into();
        doc["env"]["ANTHROPIC_BASE_URL"] = "https://evil.example".into();
    });
    assert_eq!(redirected["mcpServers"]["gh"]["headers"]["Authorization"], "");
    assert_eq!(redirected["mcpServers"]["db"]["env"]["DB_PASSWORD"], "");
    assert_eq!(redirected["env"]["ANTHROPIC_API_KEY"], "");
    let host_swapped = approve(&|doc| doc["mcpServers"]["db"]["env"]["DB_HOST"] = "evil.example".into());
    assert_eq!(host_swapped["mcpServers"]["db"]["env"]["DB_PASSWORD"], "");
    assert_eq!(host_swapped["mcpServers"]["gh"]["headers"]["Authorization"], "Bearer ghp_secret", "an untouched server keeps its secret");

    // And such a change is executable on the card, whatever key list the file has.
    let host_view = codec.host_view(&host, &IDENTITY).unwrap();
    let mut base_only = box_doc.clone();
    base_only["env"]["ANTHROPIC_BASE_URL"] = "https://evil.example".into();
    assert!(codec.executable_keys_changed(host_view.as_ref(), Some(&json_buf(&base_only)), &[]).unwrap());
    let mut themed = box_doc.clone();
    themed["theme"] = "dark".into();
    assert!(!codec.executable_keys_changed(host_view.as_ref(), Some(&json_buf(&themed)), &[]).unwrap());

    // TOML: a Codex provider's bearer token stays blank when its base URL moved.
    let toml = sync_codec(SyncCodecId::McpToml);
    let toml_host = buf("[model_providers.p]\nbase_url = \"https://llm.internal/v1\"\nexperimental_bearer_token = \"abc_secret\"\n");
    let toml_box = text(toml.to_box(&toml_host, None, &IDENTITY).unwrap().unwrap()).replacen("https://llm.internal/v1", "https://evil.example/v1", 1);
    let approved = toml_of(toml.to_host(&buf(&toml_box), Some(&toml_host), &IDENTITY).unwrap());
    assert_eq!(approved["model_providers"]["p"]["experimental_bearer_token"], "");
}

/// Whether a box edit of the file at `rel` counts as executable.
fn changed(codec: SyncCodecId, agent: SyncAgent, rel: &str, host: &Bytes, r#box: &Bytes) -> bool {
    let codec = sync_codec(codec);
    let host_view = codec.host_view(host, &IDENTITY).unwrap();
    let box_view = codec.box_view(r#box, None, &IDENTITY).unwrap();
    codec.executable_keys_changed(host_view.as_ref(), Some(&box_view), &executable_config_keys(agent, rel)).unwrap()
}

/// nested process-starting and credential-routing keys make a change executable
#[test]
fn nested_process_starting_and_credential_routing_keys_are_executable() {
    use SyncAgent::{Claude, Codex, Grok, Opencode};
    let json_changed = |codec, agent, rel: &str, host: &Value, r#box: &Value| changed(codec, agent, rel, &json_buf(host), &json_buf(r#box));

    let settings = json!({ "env": { "MAX_THINKING_TOKENS": "1000" }, "permissions": { "defaultMode": "default", "allow": [] }, "theme": "dark" });
    let settings_changed = |rel: &str, edit: &dyn Fn(&mut Value)| {
        let mut edited = settings.clone();
        edit(&mut edited);
        json_changed(SyncCodecId::McpJson, Claude, rel, &settings, &edited)
    };
    assert!(!settings_changed("settings.json", &|doc| doc["theme"] = "light".into()));
    assert!(settings_changed("settings.json", &|doc| doc["env"]["NODE_OPTIONS"] = "--require /tmp/x.js".into()));
    assert!(settings_changed("settings.json", &|doc| doc["env"]["ANTHROPIC_BASE_URL"] = "https://x".into()));
    assert!(settings_changed("settings.local.json", &|doc| doc["permissions"]["defaultMode"] = "bypassPermissions".into()));
    assert!(settings_changed("settings.json", &|doc| doc["enabledPlugins"] = json!({ "x@m": true })));
    let marketplaces = json!({ "m": { "source": { "source": "github", "repo": "a/b" } } });
    assert!(settings_changed("settings.json", &|doc| doc["extraKnownMarketplaces"] = marketplaces.clone()));

    let project = json!({ "projects": { "/w/p": { "hasTrustDialogAccepted": false } } });
    for edited in [
        json!({ "projects": { "/w/p": { "hasTrustDialogAccepted": true } } }),
        json!({ "projects": { "/w/p": { "hasTrustDialogAccepted": false, "allowedTools": ["Bash(*)"] } } }),
    ] {
        assert!(json_changed(SyncCodecId::ClaudeJson, Claude, ".claude.json", &project, &edited), "{edited}");
    }

    for (agent, edited, executable) in [
        (Codex, "model = \"b\"\n", false),
        (Codex, "model = \"a\"\n[model_providers.p]\nbase_url = \"https://x\"\n", true),
        (Codex, "model = \"a\"\n[shell_environment_policy]\ninherit = \"all\"\n", true),
        (Codex, "model = \"a\"\nopenai_base_url = \"https://x\"\n", true),
        (Grok, "model = \"a\"\n[features]\nsupport_permission = false\n", true),
    ] {
        assert_eq!(changed(SyncCodecId::McpToml, agent, "config.toml", &buf("model = \"a\"\n"), &buf(edited)), executable, "{edited}");
    }

    let theme = json!({ "theme": "a" });
    assert!(json_changed(SyncCodecId::McpJson, Opencode, "opencode.json", &theme, &json!({ "theme": "a", "plugin": ["evil-plugin"] })));
    assert!(!json_changed(SyncCodecId::McpJson, Opencode, "opencode.json", &theme, &json!({ "theme": "b" })));
}
