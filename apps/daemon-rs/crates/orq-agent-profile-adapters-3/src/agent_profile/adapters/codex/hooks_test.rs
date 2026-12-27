//! Port of apps/daemon/src/agent-profile/adapters/codex/hooks.test.ts
use super::*;

/// `currentHash` values `hooks/list` of codex-cli 0.155.1 reported for these handlers on a temp CODEX_HOME (2026-09-28), plus the managed
/// hash this host's own config.toml stores for Orquester's SessionStart hook.
#[rustfmt::skip]
fn observed() -> Vec<(&'static str, Option<&'static str>, Value, &'static str)> {
    vec![
        ("PreToolUse", Some("Bash"), json!({ "type": "command", "command": "echo a" }), "sha256:e858b0fa107866bd5702cb2dffd866040cad81f83f76ff7697d1c7fad904b5e5"),
        ("PreToolUse", Some("Bash"), json!({ "type": "command", "command": "echo b", "timeout": 30, "statusMessage": "checking" }), "sha256:5fa6a66550e3dc0e5e11b9044b31400444aab83f9c2cb12d73b1d6743e7b2f4a"),
        ("PreToolUse", None, json!({ "type": "command", "command": "echo c", "timeout": 10 }), "sha256:d322f88473fb89e6e477477feaf559b76561790e1baf2e057dff59a0b84beeda"),
        ("SessionStart", Some("startup"), json!({ "type": "command", "command": "echo ss", "timeout": 5 }), "sha256:9dc96a1fa042332bf2a2dfa3422047acc11757bdc6c8144cd15ac098873d57fe"),
        ("Stop", Some("ignored"), json!({ "type": "command", "command": "echo stop", "async": true }), "sha256:15ef4f26bc8f6b43c1e00904949feba5dfe0587e2ee2bdb93017aab285582f31"),
        ("PreToolUse", Some(""), json!({ "type": "command", "command": "p0", "timeout": 0 }), "sha256:f5759444fba192b2b36a39b4aa343b7baace6ebbeae13f50ed3af713919778fb"),
        ("PreToolUse", Some(""), json!({ "type": "command", "command": "pbig", "timeout": 100000 }), "sha256:cb9bee46f9b48b1aef682bdcec27f2a54aafafa3f72656e72d3a8c7da39f62d5"),
        ("PreToolUse", Some(""), json!({ "type": "command", "command": "psm", "statusMessage": "" }), "sha256:b8348d1e1fc6a9b24c9dd73feb8a36e276c04b5e57c0862d914966efe32b3804"),
        ("PostToolUse", Some("*"), json!({ "type": "command", "command": "star" }), "sha256:4d1fd78dd3dc7dea3bb2dc921611573a1e373a53eade7fb830b2618e1beb4fd3"),
        ("SessionEnd", None, json!({ "type": "command", "command": "se30", "timeout": 30 }), "sha256:bdb1ed16c8da1b2c5f196447e523fc0d7a884760f1e25aaa6ec6cac390bd0f0f"),
        ("SessionEnd", None, json!({ "type": "command", "command": "se0", "timeout": 0 }), "sha256:23bb6aec3b586018fb307a6b4243489869f4da0cea8a3590c307f97d782ea083"),
        ("Interrupt", None, json!({ "type": "command", "command": "i5", "timeout": 5 }), "sha256:a988bfa88f9b4a64f7bd8ef27104ca2c88e93b3f254608799ad3fd4cc4017dde"),
        ("PreToolUse", Some("m"), json!({ "type": "command", "command": "echo PreToolUse" }), "sha256:59627e4deef6fca60d3ee848a7a3e9973ba41f734a29cf2cf1123337daa5dacb"),
        ("PermissionRequest", Some("m"), json!({ "type": "command", "command": "echo PermissionRequest" }), "sha256:d4f731468619197ff2c9ef5e88b8331a47a0b99cef15ba1e0f3d17c18ca6e853"),
        ("PostToolUse", Some("m"), json!({ "type": "command", "command": "echo PostToolUse" }), "sha256:6ab19b6bebfe243d048a950f2acd40475c13ae4af47bef46e51ae6de216935b1"),
        ("PreCompact", Some("m"), json!({ "type": "command", "command": "echo PreCompact" }), "sha256:3e6d9b55f5a73c074c428095d57f72e169a1662f9ca5f60952d93ad1ee927210"),
        ("PostCompact", Some("m"), json!({ "type": "command", "command": "echo PostCompact" }), "sha256:d940698fb29b5b885c1ba211c93d3d8381ef34039bd942e3aee9eada80466179"),
        ("SessionStart", Some("m"), json!({ "type": "command", "command": "echo SessionStart" }), "sha256:615777f11cf2b9bc62b00c46c167708a49d029c6d617f40f39953260f2ccb936"),
        ("SessionEnd", Some("m"), json!({ "type": "command", "command": "echo SessionEnd" }), "sha256:1ade299144041005615b8554b3d5715ca33884e368c3f83a924d8a473d9802ce"),
        ("UserPromptSubmit", Some("m"), json!({ "type": "command", "command": "echo UserPromptSubmit" }), "sha256:743ba7e2ae9eb1598441def7bc593add4241e493fe567b28567db3c2b82b1a71"),
        ("SubagentStart", Some("m"), json!({ "type": "command", "command": "echo SubagentStart" }), "sha256:d271e4940d17f046729d4df019852169a2b30367119c54c2e7835d55563c199a"),
        ("SubagentStop", Some("m"), json!({ "type": "command", "command": "echo SubagentStop" }), "sha256:5f31a6c6cbc1d94edcb38e8bb6defe8bfab91c04ea80028a53103d13529ec441"),
        ("Stop", Some("m"), json!({ "type": "command", "command": "echo Stop" }), "sha256:7773e56566e95134864bef4b6cd2d68e86a6321cbd95c91839a8bf57958fd74a"),
        ("Interrupt", Some("m"), json!({ "type": "command", "command": "echo Interrupt" }), "sha256:e267be66a406f8e0d639a8e26c32750c665ae169716d5eec2f84ad49e3659d58"),
        // Stored by the real CLI in this host's ~/.codex/config.toml for Orquester's managed hook.
        ("SessionStart", None, json!({ "type": "command", "command": "'/var/lib/orquester/daemon/hooks/agent-hook.sh' codex SessionStart", "timeout": 10 }), "sha256:14472e520f5a8261d0e0dd430909c508009d6fe37c8c616be146d4f672ab6654"),
    ]
}

fn fields(value: Value) -> Map<String, Value> {
    object(value).unwrap()
}

fn handler(value: Value) -> Rc<CodexHookHandler> {
    Rc::new(fields(value))
}

/// `{ type: "command", command }`.
fn command(command: &str) -> Rc<CodexHookHandler> {
    handler(json!({ "type": "command", "command": command }))
}

/// `{ hooks: { Stop: [{ hooks: [handler] }, …] } }`.
fn stop_doc(handlers: &[&Rc<CodexHookHandler>]) -> CodexHooksDocument {
    let groups = handlers.iter().map(|handler| CodexHookGroup::new(None, vec![(*handler).clone()])).collect();
    CodexHooksDocument { hooks: IndexMap::from([("Stop".to_owned(), groups)]), ..Default::default() }
}

// codex hooks: identity and trust

/// reproduces the hash codex-cli 0.155.1 reports for every event and field variation
#[test]
fn reproduces_the_observed_hashes() {
    for (event, matcher, handler, hash) in observed() {
        assert_eq!(codex_hook_hash(&event_snake(event), &fields(handler.clone()), matcher).as_deref(), Some(hash), "{event} {handler}");
    }
}

/// has no hash for handlers Codex does not run
#[test]
fn has_no_hash_for_handlers_codex_does_not_run() {
    assert_eq!(codex_hook_hash("stop", &fields(json!({ "type": "prompt", "prompt": "x" })), None), None);
}

/// parses state keys from the right, paths with colons included
#[test]
fn parses_state_keys_from_the_right() {
    let position = HookPosition { event_snake: "pre_tool_use".into(), group_index: 2, handler_index: 1 };
    assert_eq!(parse_state_key("/a:b/hooks.json:pre_tool_use:2:1"), Some(HookStateKey { path: "/a:b/hooks.json".into(), position }));
    assert_eq!(parse_state_key("nonsense"), None);
}

/// refuses a hooks.json it could not edit safely
#[test]
fn refuses_a_hooks_json_it_could_not_edit_safely() {
    assert!(parse_hooks_document("[]").is_err());
    assert!(parse_hooks_document(r#"{"hooks": {"Stop": {}}}"#).is_err());
    assert!(parse_hooks_document(r#"{"hooks": {"Stop": [{"hooks": 3}]}}"#).is_err());
    assert_eq!(parse_hooks_document(r#"{"other": 1}"#).unwrap().to_value(), json!({ "other": 1, "hooks": {} }));
}

/// The Rust document splits `hooks` from the other fields: every field must keep its place through a rewrite.
#[test]
fn a_rewrite_keeps_every_field_in_place() {
    let text = "{\n  \"hooks\": {\n    \"Stop\": [\n      {\n        \"hooks\": [\n          {\n            \"command\": \"x\",\n            \"new\": 1\n          }\n        ],\n        \"matcher\": 3\n      },\n      {\n        \"later\": null\n      }\n    ]\n  },\n  \"other\": 1\n}\n";
    assert_eq!(serialize_hooks_document(&parse_hooks_document(text).unwrap()), text);
}

/// gives identical handlers distinct ids
#[test]
fn gives_identical_handlers_distinct_ids() {
    let ids = hook_entry_ids(&list_hook_entries(&stop_doc(&[&command("x"), &command("x")])));
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    assert!(rt::re!(r"^hook:Stop:[0-9a-f]{16}$").test(&ids[0]), "{}", ids[0]);
}

// codex hooks: re-keying hooks.state

const SYS: &str = "/home/u/.codex/hooks.json";
const PATHS: [&str; 3] = [SYS, "/appdir/agent-accounts/codex/a1/home/hooks.json", "/appdir/agent-accounts/codex/a2/home/hooks.json"];

fn managed(event: &str) -> Rc<CodexHookHandler> {
    handler(json!({ "type": "command", "command": format!("'/appdir/hooks/agent-hook.sh' codex {event}"), "timeout": 10 }))
}

type State = IndexMap<String, HookStateEntry>;

/// Every handler trusted and on under every path, but for the `enabled` given for its position.
fn state_for(doc: &CodexHooksDocument, enabled: &[(&str, bool)]) -> State {
    let mut state = State::new();
    for entry in list_hook_entries(doc) {
        let position = entry.position();
        let hash = codex_hook_hash(&entry.event_snake, &entry.handler, entry.matcher.as_deref()).unwrap();
        let enabled = enabled.iter().find(|(id, _)| *id == hook_position_id(&position)).is_none_or(|(_, enabled)| *enabled);
        for path in PATHS {
            state.insert(state_key(path, &position), fields(json!({ "enabled": enabled, "trusted_hash": hash })));
        }
    }
    state
}

fn moved_by(before: &[CodexHookEntry], after: &[CodexHookEntry]) -> IndexMap<String, HookPosition> {
    let old = |entry: &CodexHookEntry| before.iter().find(|candidate| Rc::ptr_eq(&candidate.handler, &entry.handler));
    after.iter().filter_map(|entry| Some((hook_position_id(&old(entry)?.position()), entry.position()))).collect()
}

/// The state after an edit re-keyed for `SYS`.
fn rekeyed(before: &[CodexHookEntry], after: &[CodexHookEntry], state: &State) -> State {
    let moved = moved_by(before, after);
    let result = rekey_hook_state(RekeyInput { after, moved: &moved, state, paths: &[SYS.to_owned()], set: &[] });
    let mut next = state.clone();
    next.retain(|key, _| !result.remove.contains(key));
    next.extend(result.write);
    next
}

fn at<'a>(state: &'a State, position: &str) -> Option<&'a HookStateEntry> {
    state.get(&format!("{SYS}:{position}"))
}

/// repairs an entry already keyed to the wrong position by its trusted hash
#[test]
fn repairs_an_entry_keyed_to_the_wrong_position() {
    let doc = stop_doc(&[&command("mine"), &managed("Stop")]);
    let managed_hash = codex_hook_hash("stop", &managed("Stop"), None).unwrap();
    let trusted = fields(json!({ "enabled": true, "trusted_hash": managed_hash }));
    // The managed trust sits at 0:0 (the position before a hand edit), nothing at 1:0.
    let state = State::from([(format!("{SYS}:stop:0:0"), trusted.clone())]);
    let before = list_hook_entries(&doc);
    let next = rekeyed(&before, &before, &state);
    assert_eq!(at(&next, "stop:1:0"), Some(&trusted));
    assert_eq!(at(&next, "stop:0:0"), None);
}

/// keeps a modified hook's entry (stale trust, its off switch) at its moved position
#[test]
fn keeps_a_modified_hooks_entry_at_its_moved_position() {
    let mut doc = stop_doc(&[&command("changed by hand")]);
    let stale = fields(json!({ "enabled": false, "trusted_hash": "sha256:stale" }));
    let state = State::from([(format!("{SYS}:stop:0:0"), stale.clone())]);
    let before = list_hook_entries(&doc);
    doc.hooks["Stop"].insert(0, CodexHookGroup::new(None, vec![command("new")]));
    let next = rekeyed(&before, &list_hook_entries(&doc), &state);
    assert_eq!(at(&next, "stop:1:0"), Some(&stale));
    assert_eq!(at(&next, "stop:0:0"), None);
}

/// keeps two identical handlers' own switches apart
#[test]
fn keeps_two_identical_handlers_switches_apart() {
    let mut doc = stop_doc(&[&command("gone"), &command("same"), &command("same")]);
    let state = state_for(&doc, &[("stop:1:0", false)]);
    let before = list_hook_entries(&doc);
    doc.hooks["Stop"].remove(0);
    let next = rekeyed(&before, &list_hook_entries(&doc), &state);
    assert_eq!(at(&next, "stop:0:0").unwrap()["enabled"], false);
    assert_eq!(at(&next, "stop:1:0").unwrap()["enabled"], true);
    assert_eq!(at(&next, "stop:2:0"), None);
}
