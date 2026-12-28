//! Port of apps/daemon/src/agent-hooks.test.ts
use super::*;
use rt::console::silent;
use rt::fs::sync;
use rt::json::deep_equal;
use rt::process::{ExecFileOptions, exec_file};
use rt::testing::{TempDir, temp_dir};

const RECORD_ARGUMENTS: &str = "#!/bin/sh\nprintf \"%s\\n\" \"$@\"\n";

fn scratch() -> TempDir {
    temp_dir("orq-agent-hooks-")
}
/// Installs with a new `AgentHooks` (`<s>/d`, `<s>/h`): no in-flight state.
async fn install(s: &TempDir, entry: &str, env: &[(&str, &str)]) {
    hooks(s).ensure_for_entry(entry, &launch_env(env)).await;
}
fn hooks(s: &TempDir) -> Rc<AgentHooks> {
    AgentHooks::new(s.join("d"), s.join("h"), Some(silent()))
}
fn launch_env(env: &[(&str, &str)]) -> Env {
    env.iter().map(|(name, value)| ((*name).into(), (*value).into())).collect()
}
#[track_caller]
fn text(path: &str) -> String {
    sync::read_file_to_string(path).unwrap()
}
#[track_caller]
fn read_json(path: &str) -> Value {
    json::parse(&text(path)).unwrap()
}
#[track_caller]
fn mode(path: &str) -> i64 {
    sync::stat(path).unwrap().mode & 0o777
}
fn has_groups(document: &Value, event: &str) -> bool {
    json::truthy_opt(json::get(document, &["hooks", event]))
}
async fn sh(command: &str) -> String {
    exec_file("sh", &["-c", command], ExecFileOptions::default()).await.unwrap().stdout
}

/// claude install is awaited and creates 0600 settings + 0755 script
#[rt::test]
async fn claude_install_creates_settings_and_script() {
    let s = scratch();
    install(&s, "claude", &[]).await;

    assert_eq!(mode(&s.join("h/.claude/settings.json")), 0o600);
    assert_eq!(mode(&s.join("d/hooks/agent-hook.sh")), 0o755);

    let settings = read_json(&s.join("h/.claude/settings.json"));
    let command = json::get_str(&settings, &["hooks", "Stop", "0", "hooks", "0", "command"]).unwrap();
    s.write("d/hooks/agent-hook.sh", RECORD_ARGUMENTS);
    assert_eq!(sh(command).await, "claude\nStop\n");
}

/// claude install preserves an existing file's 0600 mode and its content
#[rt::test]
async fn claude_install_preserves_mode_and_content() {
    let s = scratch();
    let settings_path = s.write("h/.claude/settings.json", r#"{"model":"opus"}"#);
    sync::chmod(&settings_path, 0o600).unwrap();

    install(&s, "claude", &[]).await;

    assert_eq!(mode(&settings_path), 0o600);
    let settings = read_json(&settings_path);
    assert_eq!(settings["model"], "opus");
    assert!(has_groups(&settings, "Stop"));
}

/// claude install writes THROUGH a symlinked settings.json (dotfiles setup)
#[rt::test]
async fn claude_install_writes_through_a_symlink() {
    let s = scratch();
    let real = s.write("dotfiles/settings.json", r#"{"model":"opus"}"#);
    sync::chmod(&real, 0o600).unwrap();
    sync::mkdir(&s.join("h/.claude"), MkdirOptions::RECURSIVE).unwrap();
    let link = s.join("h/.claude/settings.json");
    sync::symlink(&real, &link).unwrap();

    install(&s, "claude", &[]).await;

    assert!(sync::lstat(&link).unwrap().is_symbolic_link(), "the symlink survives");
    let target = read_json(&real);
    assert_eq!(target["model"], "opus");
    assert!(has_groups(&target, "Stop"), "the dotfiles target received the hooks");
}

/// unrecognized config shapes abort byte-identical (claude string hooks, non-array event, codex array hooks)
#[rt::test]
async fn unrecognized_config_shapes_abort_byte_identical() {
    let s = scratch();
    let cases = [
        ("h1", ".claude/settings.json", r#"{"hooks":"managed-elsewhere"}"#, "claude"),
        ("h2", ".claude/settings.json", r#"{"hooks":{"Stop":{"not":"an array"}}}"#, "claude"),
        ("h3", ".codex/hooks.json", r#"{"hooks":[]}"#, "codex"),
    ];
    for (home, file, content, entry) in cases {
        let path = s.write(&format!("{home}/{file}"), content);
        AgentHooks::new(s.join(&format!("d-{home}")), s.join(home), Some(silent())).ensure_for_entry(entry, &Env::new()).await;
        assert_eq!(text(&path), content, "{file} ({home}) untouched");
    }
}

/// codex install preserves metadata, appends after user groups, and writes 0600 trust blocks
#[rt::test]
async fn codex_install_preserves_metadata_and_appends() {
    let s = scratch();
    let hooks_json = s.write("h/.codex/hooks.json", r#"{"description":"my hooks","hooks":{"Stop":[{"hooks":[{"type":"command","command":"/usr/bin/mine"}]}]}}"#);

    install(&s, "codex", &[]).await;

    let doc = read_json(&hooks_json);
    assert_eq!(doc["description"], "my hooks");
    assert!(json::stringify(&doc["hooks"]["Stop"][0]).contains("/usr/bin/mine"), "user group keeps index 0");
    assert!(json::stringify(&doc["hooks"]["Stop"][1]).contains("agent-hook.sh"), "managed group appended");

    let toml = text(&s.join("h/.codex/config.toml"));
    assert!(toml.contains("[hooks.state.\""));
    assert!(toml.contains("sha256:"));
    assert_eq!(mode(&s.join("h/.codex/config.toml")), 0o600);
}

/// codex trust block is keyed to the managed group's actual index when it is not last
#[rt::test]
async fn codex_trust_block_is_keyed_to_the_actual_index() {
    let s = scratch();
    // The managed group sits BEFORE a user group and already matches what the installer would write, so the unchanged branch
    // preserves this order.
    let managed = json!({ "hooks": [{ "type": "command", "command": format!("'{}' codex Stop", s.join("d/hooks/agent-hook.sh")), "timeout": 10 }] });
    let user = json!({ "hooks": [{ "type": "command", "command": "/usr/bin/mine" }] });
    let hooks_json = s.write("h/.codex/hooks.json", json::stringify(&json!({ "hooks": { "Stop": [managed, user] } })));

    install(&s, "codex", &[]).await;

    let doc = read_json(&hooks_json);
    assert!(json::stringify(&doc["hooks"]["Stop"][0]).contains("agent-hook.sh"), "managed group stays at index 0");

    let toml = text(&s.join("h/.codex/config.toml"));
    assert!(toml.contains(&format!("[hooks.state.\"{hooks_json}:stop:0:0\"]")), "trust block keyed to the managed group's actual index (0), not length-1");
    assert!(!toml.contains(&format!("[hooks.state.\"{hooks_json}:stop:1:0\"]")), "trust block is NOT keyed to the user group's index (1)");
}

/// codex install refuses a multiline-string config.toml BEFORE touching hooks.json
#[rt::test]
async fn codex_install_refuses_a_multiline_string_config_toml() {
    let s = scratch();
    let multiline = "title = \"\"\"\n[hooks.state.\"fake\"]\n\"\"\"\n";
    let config = s.write("h/.codex/config.toml", multiline);

    install(&s, "codex", &[]).await;

    assert_eq!(text(&config), multiline, "config.toml untouched");
    assert!(sync::stat(&s.join("h/.codex/hooks.json")).is_err(), "hooks.json was never created");
}

/// installs are idempotent: a second run is byte-identical (claude + codex)
#[rt::test]
async fn installs_are_idempotent() {
    let s = scratch();
    let first = hooks(&s);
    first.ensure_for_entry("claude", &Env::new()).await;
    first.ensure_for_entry("codex", &Env::new()).await;
    let settings1 = text(&s.join("h/.claude/settings.json"));
    let toml1 = text(&s.join("h/.codex/config.toml"));

    // Fresh instance: no in-flight/latch state, exercises the reinstall path.
    let second = hooks(&s);
    second.ensure_for_entry("claude", &Env::new()).await;
    second.ensure_for_entry("codex", &Env::new()).await;

    assert_eq!(text(&s.join("h/.claude/settings.json")), settings1);
    assert_eq!(text(&s.join("h/.codex/config.toml")), toml1);
}

/// grok install writes a solely-owned orquester.json with grok-labelled notifier hooks
#[rt::test]
async fn grok_install_writes_a_solely_owned_file() {
    let s = scratch();
    install(&s, "grok", &[]).await;

    let doc = read_json(&s.join("h/.grok/hooks/orquester.json"));
    let events = json::get_object(&doc, &["hooks"]).unwrap();
    let mut names = json::keys(events);
    sort::sort(&mut names);
    assert_eq!(names, ["Notification", "PermissionDenied", "PreToolUse", "Stop", "UserPromptSubmit"]);
    s.write("d/hooks/agent-hook.sh", RECORD_ARGUMENTS);
    for (event, groups) in events {
        assert_eq!(groups.as_array().unwrap().len(), 1, "{event} has exactly the managed group");
        let handler = &groups[0]["hooks"][0];
        assert_eq!(handler["type"], "command");
        assert_eq!(sh(handler["command"].as_str().unwrap()).await, format!("grok\n{event}\n"));
    }
    // Grok can read ~/.claude/settings.json; we must never rely on it.
    assert!(sync::stat(&s.join("h/.claude/settings.json")).is_err(), "no claude settings written");
}

/// grok install honors GROK_HOME and is idempotent
#[rt::test]
async fn grok_install_honors_grok_home() {
    let s = scratch();
    let grok_home = s.join("acc/.grok");
    let hook_path = s.join("acc/.grok/hooks/orquester.json");
    install(&s, "grok", &[("GROK_HOME", &grok_home)]).await;
    let first = text(&hook_path);

    install(&s, "grok", &[("GROK_HOME", &grok_home)]).await;

    assert_eq!(text(&hook_path), first);
    assert!(sync::stat(&s.join("h/.grok")).is_err(), "default home untouched");
}

/// grok install overwrites an edited orquester.json (solely owned)
#[rt::test]
async fn grok_install_overwrites_an_edited_file() {
    let s = scratch();
    let hook_path = s.write("h/.grok/hooks/orquester.json", r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"/usr/bin/stale"}]}]}}"#);

    install(&s, "grok", &[]).await;

    let doc = read_json(&hook_path);
    assert!(!json::stringify(&doc).contains("/usr/bin/stale"), "stale content replaced wholesale");
    assert!(json::stringify(&doc["hooks"]["Stop"]).contains("agent-hook.sh"));
}

/// per-account env overrides route installs to the account config home
#[rt::test]
async fn per_account_env_overrides_route_installs() {
    let s = scratch();
    let hooks = hooks(&s);
    hooks.ensure_for_entry("claude", &launch_env(&[("CLAUDE_CONFIG_DIR", &s.join("acc/.claude"))])).await;
    hooks.ensure_for_entry("codex", &launch_env(&[("CODEX_HOME", &s.join("acc/.codex"))])).await;

    assert!(has_groups(&read_json(&s.join("acc/.claude/settings.json")), "Stop"));
    assert!(text(&s.join("acc/.codex/config.toml")).contains(&s.join("acc/.codex/hooks.json")), "trust key uses the account path");
    assert!(sync::stat(&s.join("h/.claude/settings.json")).is_err(), "default home untouched");
}

/// opencode installs its plugin into the GLOBAL config dir: OPENCODE_CONFIG_DIR is additive, XDG_CONFIG_HOME moves it
#[rt::test]
async fn opencode_installs_into_the_global_config_dir() {
    let s = scratch();
    let hooks = hooks(&s);
    let plugin = |config_dir: &str| s.join(&format!("{config_dir}/plugin/orquester-status.js"));
    let (extra, xdg) = (s.join("extra"), s.join("xdg"));

    hooks.ensure_for_entry("opencode", &Env::new()).await;
    let global_source = text(&plugin("h/.config/opencode"));
    assert!(!global_source.is_empty(), "no override: ~/.config/opencode, as before");

    // OpenCode loads OPENCODE_CONFIG_DIR on top of the global dir and loads each dir's plugins, so a copy there would run the
    // plugin twice.
    hooks.ensure_for_entry("opencode", &launch_env(&[("OPENCODE_CONFIG_DIR", &extra)])).await;
    assert!(sync::stat(&plugin("extra")).is_err(), "nothing lands in the additive dir");
    assert_eq!(text(&plugin("h/.config/opencode")), global_source);

    hooks.ensure_for_entry("opencode", &launch_env(&[("XDG_CONFIG_HOME", &xdg), ("OPENCODE_CONFIG_DIR", &extra)])).await;
    assert_eq!(text(&plugin("xdg/opencode")), global_source);
    assert!(sync::stat(&plugin("extra")).is_err());
}

/// codex trust hash covers the event, the handler and the matcher, which a stop event drops
///
/// Codex silently drops a hook whose recorded hash differs from its own.
#[test]
fn codex_trust_hash_covers_the_event_the_handler_and_the_matcher() {
    let cases = [
        ("stop", "'/a b' codex Stop", None, "c3cdd4d0829db46f714bad19c4f8317c4db2acf6409f1eae28325862d9bcc8b2"),
        ("stop", "c", Some("*"), "47cbc81c0d5a0bacdb88beea9795f099a57773094ba310378cae9e26631c9400"),
        ("pre_tool_use", "'/x/agent-hook.sh' codex PreToolUse", Some("*"), "b9ceed5619db151defc36eabdffcc88e2f82321e26c1c793dc0e45e7dcba0d3d"),
    ];
    for (label, command, matcher, hash) in cases {
        assert_eq!(codex_trust_hash(label, command, matcher), format!("sha256:{hash}"));
    }
}

/// Not in TS: a user's `enabled = false` survives a hash change, the separator lines stay, and the key is escaped.
#[test]
fn codex_trust_upsert_keeps_the_rest() {
    let toml = "a = 1\n\n[hooks.state.\"k\\\"\"]\nenabled = false\ntrusted_hash = \"old\"\n\n[next]\n";
    let updated = upsert_codex_trust_block(toml, "k\"", "new");
    assert_eq!(updated, toml.replace("old", "new"));
    assert_eq!(upsert_codex_trust_block("a = 1", "k", "h"), "a = 1\n\n[hooks.state.\"k\"]\nenabled = true\ntrusted_hash = \"h\"\n");
}

/// Not in TS: the document `AgentHooks` installs is the one a prepared profile home gets.
#[rt::test]
async fn prepared_grok_hooks_are_the_installed_ones() {
    let s = scratch();
    install(&s, "grok", &[]).await;
    let prepared = prepare_grok_managed_hooks(&s.join("d")).await.unwrap();
    assert!(deep_equal(&json::parse(&prepared).unwrap(), &read_json(&s.join("h/.grok/hooks/orquester.json"))));
    assert_eq!(prepared, text(&s.join("h/.grok/hooks/orquester.json")));
}

/// Not in TS: launches of the same target share one install, a failed one is logged and not fatal, and the next launch retries.
#[rt::test]
async fn concurrent_launches_share_one_install() {
    #[derive(Default)]
    struct Lines(RefCell<Vec<String>>);
    impl Logger for Lines {
        fn error(&self, line: &str) {
            self.0.borrow_mut().push(line.to_owned());
        }
    }
    let s = scratch();
    let settings_path = s.write("h/.claude/settings.json", "{bad");
    let lines = Rc::new(Lines::default());
    let hooks = AgentHooks::new(s.join("d"), s.join("h"), Some(lines.clone()));

    let launches = [hooks.ensure_for_entry("claude", &Env::new()), hooks.ensure_for_entry("claude", &Env::new())];
    for launch in launches {
        launch.await;
    }

    assert_eq!(text(&settings_path), "{bad");
    assert_eq!(lines.0.borrow().len(), 1);
    let expected = format!("agent-hooks: install failed for claude ({}) SyntaxError: Expected property name or '}}' in JSON at position 1", s.join("h/.claude"));
    assert!(lines.0.borrow()[0].starts_with(&expected), "{}", lines.0.borrow()[0]);

    s.write("h/.claude/settings.json", "{}");
    hooks.ensure_for_entry("claude", &Env::new()).await;
    assert!(has_groups(&read_json(&settings_path), "Stop"));
}
