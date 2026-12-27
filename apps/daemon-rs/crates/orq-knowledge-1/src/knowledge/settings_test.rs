//! Port of apps/daemon/src/knowledge/settings.test.ts
//!
//! The plugin's settings on its plugins.json record, through a real PluginsService over a temp appdir (the runtime install is faked): defaults, validation,
//! persistence with unknown keys kept, the port's change signal, and the GET/PUT routes.
use super::*;
use crate::knowledge::settings_routes::{KnowledgeSettingsRoutesDeps, register_knowledge_settings_routes};
use fastify::{Fastify, Inject, InjectResponse};
use orq_agent_host_checkpoints_1::plugins::ts_rust::installer::HostLibc;
use orq_api_5::api_pkg::{KNOWLEDGE_DEFAULT_ACCOUNT_POLICY, SetPluginEnabledRequest, knowledge_routes};
use orq_config_3::config_pkg::plugins_config_path;
use orq_html_preview_1::plugins::plugins_service::{PluginsService, PluginsServiceOptions};
use orq_knowledge_linking_1::knowledge::install::testing::{
    FakeKnowledgeHost, FakeKnowledgeHostOptions, FakeModelOptions, fake_knowledge_host, make_model, make_uv_build,
};
use orq_knowledge_linking_1::knowledge::install::updater::{KnowledgeGraphUpdaterOptions, create_knowledge_graph_updater};
use rt::fs::{MkdirOptions, mkdir, read_file_to_string, write_file};
use rt::path::dirname;
use rt::regex::Regex;
use rt::testing::{TempDir, temp_dir};
use rt::{json, re};
use serde_json::json;
use std::cell::Cell;

const ID: PluginId = PluginId::KnowledgeGraph;

struct Accounts;
impl KnowledgeSettingsAccounts for Accounts {
    fn accounts(&self) -> Vec<KnowledgeSettingsAccount> {
        let account = |(id, agent): (&str, &str)| KnowledgeSettingsAccount { id: id.to_owned(), agent: agent.to_owned() };
        [("claude-1", "claude"), ("codex-1", "codex"), ("claude-2", "claude")].map(account).to_vec()
    }
}

/// The host's Claude accounts.
fn claude() -> Vec<String> {
    vec!["claude-1".to_owned(), "claude-2".to_owned()]
}

/// As the wire says it: `80` and `80.0` are one number there.
fn wire(value: &impl serde::Serialize) -> Value {
    json::parse(&json::stringify(value)).unwrap()
}

/// `value` with the fields of `patch`.
fn with(mut value: Value, patch: Value) -> Value {
    let Value::Object(patch) = patch else { panic!("a patch is an object") };
    value.as_object_mut().unwrap().extend(patch);
    value
}

fn auto(patch: Value) -> Value {
    with(wire(&*KNOWLEDGE_DEFAULT_ACCOUNT_POLICY), patch)
}
/// A host with Claude accounts and nothing stored: automatic over them.
fn defaults(patch: Value) -> Value {
    with(wire(&*KNOWLEDGE_DEFAULT_SETTINGS), patch)
}
fn fixed(accounts: &[&str], extra: Value) -> Value {
    auto(with(json!({ "strategy": "fixed", "accounts": accounts }), extra))
}

fn from(stored: Value, claude_account_ids: &[String]) -> Value {
    wire(&knowledge_settings_from(Some(&stored), claude_account_ids))
}
fn policy_from(stored: Value, claude_account_ids: &[String]) -> Value {
    from(stored, claude_account_ids)["accountPolicy"].take()
}

struct Harness {
    plugins: Rc<PluginsService>,
    settings: Rc<KnowledgeSettingsService>,
    /// How often the port signalled a change.
    changes: Rc<Cell<usize>>,
    app: Fastify,
    file: String,
    _host: Rc<FakeKnowledgeHost>,
    _root: TempDir,
}
impl Harness {
    async fn new(seed: Option<&str>) -> Self {
        let root = temp_dir("orq-kg-settings-");
        let base_dir = root.join("appdir");
        let file = plugins_config_path(&base_dir);
        if let Some(seed) = seed {
            mkdir(&dirname(&file), MkdirOptions::RECURSIVE).await.unwrap();
            write_file(&file, seed).await.unwrap();
        }
        let uv = make_uv_build(root.path(), None).await.unwrap();
        let model = make_model(FakeModelOptions::default());
        let host = fake_knowledge_host(FakeKnowledgeHostOptions { uv: uv.clone(), model: model.clone(), now: None });
        let workspaces = root.join("workspaces");
        let plugins = PluginsService::new(PluginsServiceOptions {
            env: Some(Default::default()),
            platform: Some("linux".to_owned()),
            arch: Some("x64".to_owned()),
            libc: Some(HostLibc::Glibc),
            write_preload: Some(Rc::new(|_, _| Box::pin(async { Ok(()) }))),
            set_session_preload: Some(Rc::new(|_| {})),
            knowledge_graph: Some(create_knowledge_graph_updater(KnowledgeGraphUpdaterOptions {
                deps: Some(host.deps()),
                uv: Some(Some(uv.build)),
                model: Some(model.spec),
                ..KnowledgeGraphUpdaterOptions::new(base_dir.as_str(), "linux", "x64", HostLibc::Glibc, Default::default())
            })),
            logger: Some(rt::console::silent()),
            ..PluginsServiceOptions::new(
                base_dir.as_str(),
                Rc::new(move || workspaces.clone()),
                Rc::new(|path, value| {
                    Box::pin(async move {
                        mkdir(&dirname(&path), MkdirOptions::RECURSIVE).await?;
                        write_file(&path, json::stringify(&value)).await
                    })
                }),
            )
        })
        .unwrap();
        plugins.start().await;
        let settings =
            KnowledgeSettingsService::new(KnowledgeSettingsServiceOptions { plugins: plugins.clone(), accounts: Rc::new(Accounts), logger: None });
        let changes = Rc::new(Cell::new(0));
        let counted = changes.clone();
        settings.on_change(Rc::new(move || counted.set(counted.get() + 1)));
        let app = Fastify::default();
        register_knowledge_settings_routes(&app, KnowledgeSettingsRoutesDeps { settings: settings.clone(), logger: Some(rt::console::silent()) });
        Self { plugins, settings, changes, app, file, _host: host, _root: root }
    }
    async fn on_disk(&self) -> Value {
        json::parse(&read_file_to_string(&self.file).await.unwrap()).unwrap()["plugins"]["knowledge-graph"].take()
    }
    /// An update that is accepted, and the settings it answers.
    async fn update(&self, body: Value) -> Value {
        wire(&self.settings.update(&body).await.unwrap())
    }
    async fn refused(&self, body: Value, pattern: &Regex, code: KnowledgeErrorCode) {
        let error = self.settings.update(&body).await.expect_err(&body.to_string());
        let error = error.downcast_ref::<KnowledgeSettingsError>().unwrap();
        assert_eq!((error.status, error.code), (400, code), "{body}");
        assert!(pattern.test(&error.message), "{body}: {}", error.message);
    }
    async fn invalid(&self, body: Value, pattern: &Regex) {
        self.refused(body, pattern, KnowledgeErrorCode::Invalid).await;
    }
    async fn unknown_account(&self, body: Value, pattern: &Regex) {
        self.refused(body, pattern, KnowledgeErrorCode::UnknownAccount).await;
    }
    async fn get(&self) -> InjectResponse {
        self.app.inject(Inject::get(knowledge_routes::SETTINGS)).await.unwrap()
    }
    async fn put(&self, body: Value) -> InjectResponse {
        self.app.inject(Inject::put(knowledge_routes::SETTINGS).json(&body)).await.unwrap()
    }
    async fn enable(&self, id: PluginId) {
        self.plugins.update(id, SetPluginEnabledRequest { enabled: Some(true), ..Default::default() }).await.unwrap();
        self.plugins.settled().await;
    }
    async fn stop(self) {
        self.settings.dispose();
        self.app.close().await.unwrap();
        self.plugins.stop().await;
    }
}

/// A plugins.json whose Knowledge Graph record is `record`.
fn seed(record: Value) -> String {
    json!({ "version": 1, "plugins": { "knowledge-graph": record } }).to_string()
}

/// defaults until set; a stored value of the wrong type or out of range reads as its default
#[rt::test]
async fn defaults_until_set() {
    assert_eq!(wire(&knowledge_settings_from(None, &claude())), defaults(json!({})));
    assert_eq!(
        from(json!({ "accountId": "a", "model": "m", "concurrency": 8 }), &claude()),
        json!({ "accountPolicy": fixed(&["a", "claude-1", "claude-2"], json!({})), "accountId": "a", "model": "m", "concurrency": 8, "relink": true })
    );
    assert_eq!(from(json!({ "accountId": 3, "model": "", "concurrency": 2.5 }), &claude()), defaults(json!({})));
    assert_eq!(from(json!({ "concurrency": 200 }), &claude())["concurrency"], 200, "no upper bound");
    assert_eq!(from(json!({ "concurrency": 0 }), &claude()), defaults(json!({})));
    assert_eq!(from(json!([1]), &claude()), defaults(json!({})));
    assert_eq!(from(json!({ "accountPolicy": "fixed" }), &claude()), defaults(json!({})));
}

/// a legacy accountId reads as the policy it meant
#[rt::test]
async fn a_legacy_account_id_reads_as_the_policy_it_meant() {
    // Automatic: the least used Claude account; the System login only while there is none.
    assert_eq!(policy_from(json!({ "accountId": null }), &claude()), auto(json!({})));
    assert_eq!(policy_from(json!({ "accountId": null }), &[]), auto(json!({ "includeSystem": true })));
    assert_eq!(wire(&knowledge_settings_from(None, &[]).account_policy), auto(json!({ "includeSystem": true })));
    // A chosen account first, every other Claude account after it.
    let chosen = defaults(json!({ "accountPolicy": fixed(&["claude-2", "claude-1"], json!({})), "accountId": "claude-2" }));
    assert_eq!(from(json!({ "accountId": "claude-2" }), &claude()), chosen);
    let system = fixed(&["system", "claude-1", "claude-2"], json!({ "includeSystem": true }));
    assert_eq!(policy_from(json!({ "accountId": "system" }), &claude()), system);
}

/// a stored policy is read field by field, and wins unless an older build changed accountId after it
#[rt::test]
async fn a_stored_policy_is_read_field_by_field() {
    let policy = fixed(&["claude-2", "claude-1"], json!({ "maxWeeklyPct": 80, "future": 1 }));
    assert_eq!(
        from(json!({ "accountPolicy": policy, "accountId": "claude-2" }), &claude()),
        defaults(json!({ "accountPolicy": policy, "accountId": "claude-2" }))
    );
    // No accountId beside it (or one of the wrong type) is no sign of an older build.
    assert_eq!(policy_from(json!({ "accountPolicy": policy }), &claude()), policy);
    assert_eq!(policy_from(json!({ "accountPolicy": policy, "accountId": 7 }), &claude()), policy);
    // Bad fields read as their defaults.
    let bad = json!({ "strategy": "soonest-reset", "maxSessionPct": 400, "unknownUsage": 3 });
    assert_eq!(policy_from(json!({ "accountPolicy": bad, "accountId": null }), &claude()), auto(json!({ "strategy": "soonest-reset" })));
    // An older build chose another account (or automatic) since: its choice wins.
    assert_eq!(policy_from(json!({ "accountPolicy": policy, "accountId": "claude-1" }), &claude()), fixed(&["claude-1", "claude-2"], json!({})));
    assert_eq!(policy_from(json!({ "accountPolicy": policy, "accountId": null }), &claude()), auto(json!({})));
    assert_eq!(from(json!({ "accountPolicy": { "strategy": "least-used" }, "accountId": "claude-2" }), &claude())["accountId"], "claude-2");
}

/// an update is validated, merged into the record and kept beside keys another build wrote
#[rt::test]
async fn an_update_is_merged_into_the_record() {
    let h = Harness::new(Some(&seed(json!({ "settings": { "future": "kept", "model": "old" }, "other": 1 })))).await;
    assert_eq!(wire(&h.settings.get()), defaults(json!({ "model": "old" })));

    let next = h.update(json!({ "accountId": "claude-1", "concurrency": 2, "unknownField": "ignored" })).await;
    let policy = fixed(&["claude-1", "claude-2"], json!({}));
    assert_eq!(next, json!({ "accountPolicy": policy, "accountId": "claude-1", "model": "old", "concurrency": 2, "relink": true }));
    let stored = h.on_disk().await;
    assert_eq!(stored["settings"], json!({ "future": "kept", "model": "old", "accountId": "claude-1", "concurrency": 2 }));
    assert_eq!(stored["other"], 1);

    let model = json!({ "model": "claude-sonnet-4-5", "concurrency": 2 });
    assert_eq!(h.update(json!({ "accountId": null, "model": "  claude-sonnet-4-5  " })).await, defaults(model));
    assert_eq!(h.update(json!({ "model": null })).await, defaults(json!({ "concurrency": 2 })));
    assert_eq!(h.update(json!({})).await, defaults(json!({ "concurrency": 2 })));
    h.stop().await;
}

/// a policy update is stored with the accountId an older build would run; a legacy accountId update drops it
#[rt::test]
async fn a_policy_update_is_stored_with_the_account_id_an_older_build_would_run() {
    let h = Harness::new(Some(&seed(json!({ "settings": { "future": "kept" } })))).await;
    // Schema defaults filled, duplicates dropped, unknown keys kept; the System login is allowed.
    let sent = json!({ "strategy": "fixed", "accounts": ["claude-2", "system", "claude-2"], "maxWeeklyPct": 90, "newer": true });
    let stored = fixed(&["claude-2", "system"], json!({ "maxWeeklyPct": 90, "newer": true }));
    let next = h.update(json!({ "accountPolicy": sent, "accountId": "claude-1" })).await;
    assert_eq!(next, defaults(json!({ "accountPolicy": stored, "accountId": "claude-2" })));
    assert_eq!(h.on_disk().await["settings"], json!({ "future": "kept", "accountPolicy": stored, "accountId": "claude-2" }));

    // Not a fixed order: an older build runs automatic.
    let scoped = json!([{ "label": "Fable", "maxPct": 70, "onlyForModels": ["opus"] }]);
    let least_used = auto(json!({ "accounts": ["claude-1"], "includeSystem": true, "maxSessionPct": 50, "scoped": scoped }));
    assert_eq!(h.update(json!({ "accountPolicy": least_used })).await, defaults(json!({ "accountPolicy": least_used, "accountId": null })));
    assert_eq!(h.on_disk().await["settings"].get("accountId"), Some(&Value::Null));
    assert_eq!(h.update(json!({ "accountPolicy": { "strategy": "fixed", "accounts": ["system"] } })).await["accountId"], "system");

    // As in a workflow, an id no account has (one removed since) is kept; the selector skips it.
    let gone = json!({ "strategy": "fixed", "accounts": ["gone", "claude-1"] });
    let expected = defaults(json!({ "accountPolicy": auto(gone.clone()), "accountId": "gone" }));
    assert_eq!(h.update(json!({ "accountPolicy": gone })).await, expected);

    // An older client's accountId: the record then means what it chose.
    let expected = defaults(json!({ "accountPolicy": fixed(&["claude-2", "claude-1"], json!({})), "accountId": "claude-2" }));
    assert_eq!(h.update(json!({ "accountId": "claude-2" })).await, expected);
    assert_eq!(h.on_disk().await["settings"], json!({ "future": "kept", "accountId": "claude-2" }));
    h.stop().await;
}

/// concurrency has no upper bound
#[rt::test]
async fn concurrency_has_no_upper_bound() {
    let h = Harness::new(None).await;
    assert_eq!(h.update(json!({ "concurrency": 200 })).await["concurrency"], 200);
    assert_eq!(h.settings.get().concurrency, 200);
    h.stop().await;
}

/// re-linking can be switched off, and an answer that is not a boolean is refused
#[rt::test]
async fn re_linking_can_be_switched_off() {
    let h = Harness::new(None).await;
    assert!(h.settings.get().relink, "on by default");
    assert_eq!(h.update(json!({ "relink": false })).await["relink"], false);
    assert_eq!(h.on_disk().await["settings"]["relink"], false);
    assert_eq!(from(json!({ "relink": "no" }), &claude())["relink"], true, "a stored value of the wrong type reads as the default");
    h.invalid(json!({ "relink": "off" }), re!(r"`relink` must be true or false")).await;
    h.stop().await;
}

/// refusals: concurrency below 1, a bad policy, a non-Claude account, an unknown legacy accountId, an empty model, a non-object
#[rt::test]
async fn refusals() {
    let h = Harness::new(None).await;
    h.invalid(json!({ "concurrency": 0 }), re!(r"whole number of at least 1")).await;
    h.invalid(json!({ "concurrency": 2.5 }), re!(r"whole number")).await;
    h.invalid(json!({ "concurrency": "4" }), re!(r"whole number")).await;
    h.unknown_account(json!({ "accountId": "codex-1" }), re!(r"codex account; indexing runs on Claude accounts")).await;
    h.unknown_account(json!({ "accountId": "nope" }), re!(r#"no agent account "nope""#)).await;
    h.invalid(json!({ "accountId": "" }), re!(r"accountId")).await;
    h.invalid(json!({ "accountPolicy": "fixed" }), re!(r"accountPolicy")).await;
    h.invalid(json!({ "accountPolicy": [] }), re!(r"accountPolicy")).await;
    h.invalid(json!({ "accountPolicy": null }), re!(r"accountPolicy")).await;
    h.invalid(json!({ "accountPolicy": { "strategy": "round-robin" } }), re!(r"accountPolicy\.strategy")).await;
    h.invalid(json!({ "accountPolicy": { "maxWeeklyPct": 101 } }), re!(r"accountPolicy\.maxWeeklyPct")).await;
    h.invalid(json!({ "accountPolicy": { "accounts": [""] } }), re!(r"accountPolicy\.accounts\.0")).await;
    h.invalid(json!({ "accountPolicy": { "scoped": [{ "label": "Fable" }] } }), re!(r"accountPolicy\.scoped\.0\.maxPct")).await;
    h.unknown_account(json!({ "accountPolicy": { "accounts": ["claude-1", "codex-1"] } }), re!(r#""codex-1" is a codex account"#)).await;
    h.invalid(json!({ "model": "" }), re!(r"model")).await;
    h.invalid(json!({ "model": 5 }), re!(r"model")).await;
    h.invalid(json!({ "model": "x".repeat(201) }), re!(r"longer than 200")).await;
    h.invalid(json!(null), re!(r"JSON object")).await;
    h.invalid(json!([1]), re!(r"JSON object")).await;
    // One bad field writes nothing.
    h.unknown_account(json!({ "concurrency": 2, "accountId": "codex-1" }), re!(r"Claude")).await;
    h.invalid(json!({ "concurrency": 2, "accountPolicy": { "strategy": "x" } }), re!(r"strategy")).await;
    assert_eq!(wire(&h.settings.get()), defaults(json!({})));
    h.stop().await;
}

/// the port: enabled follows the plugin, and onChange fires on a toggle or a settings change only
#[rt::test]
async fn the_port_signals_a_toggle_or_a_settings_change_only() {
    let h = Harness::new(None).await;
    assert!(!h.settings.enabled());
    h.update(json!({ "concurrency": 3 })).await;
    assert_eq!(h.changes.get(), 1);
    h.update(json!({ "concurrency": 3 })).await;
    assert_eq!(h.changes.get(), 1, "no change, no signal");
    h.update(json!({ "accountPolicy": { "strategy": "soonest-reset" } })).await;
    assert_eq!(h.changes.get(), 2);

    h.enable(ID).await;
    assert!(h.settings.enabled());
    assert_eq!(h.changes.get(), 3);

    h.enable(PluginId::Excalidraw).await;
    assert_eq!(h.changes.get(), 3, "another plugin's change is not ours");
    h.stop().await;
}

/// GET and PUT the settings route; refusals are { code, message }
#[rt::test]
async fn get_and_put_the_settings_route() {
    let h = Harness::new(None).await;
    let get = h.get().await;
    assert_eq!(get.status_code, 200);
    assert_eq!(get.json().unwrap(), defaults(json!({})));

    let put = h.put(json!({ "concurrency": 6 })).await;
    assert_eq!(put.status_code, 200);
    assert_eq!(put.json().unwrap(), defaults(json!({ "concurrency": 6 })));

    let policy = h.put(json!({ "accountPolicy": { "strategy": "fixed", "accounts": ["claude-2"] } })).await;
    assert_eq!(policy.status_code, 200);
    let expected = json!({ "accountPolicy": fixed(&["claude-2"], json!({})), "accountId": "claude-2", "concurrency": 6 });
    assert_eq!(policy.json().unwrap(), defaults(expected));

    let bad = h.put(json!({ "accountId": "codex-1" })).await;
    assert_eq!(bad.status_code, 400);
    let body = bad.json().unwrap();
    let mut keys: Vec<_> = body.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["code", "message"]);
    assert_eq!(body["code"], "KNOWLEDGE_UNKNOWN_ACCOUNT");

    let bad_policy = h.put(json!({ "accountPolicy": { "strategy": 1 } })).await;
    assert_eq!(bad_policy.status_code, 400);
    assert_eq!(bad_policy.json().unwrap()["code"], "KNOWLEDGE_INVALID");
    h.stop().await;
}

/// an unreadable plugins.json is reported and never written over
#[rt::test]
async fn an_unreadable_plugins_json_is_reported() {
    let h = Harness::new(Some("{ not json")).await;
    let put = h.put(json!({ "concurrency": 2 })).await;
    assert_eq!(put.status_code, 500);
    assert_eq!(put.json().unwrap()["code"], "PLUGINS_UNREADABLE");
    assert_eq!(h.get().await.json().unwrap(), defaults(json!({})));
    h.stop().await;
}

/// settings route: bad JSON, an oversized body and a wrong media type answer { code, message }
#[rt::test]
async fn the_settings_route_answers_a_bad_body() {
    let h = Harness::new(None).await;
    let answer = async |content_type: &str, payload: String| {
        let response = h.app.inject(Inject::put(knowledge_routes::SETTINGS).header("content-type", content_type).payload(payload)).await.unwrap();
        (response.status_code, response.json().unwrap())
    };
    let (status, body) = answer("application/json", r#"{"model": secret"#.to_owned()).await;
    assert_eq!((status, &body["code"]), (400, &json!("KNOWLEDGE_INVALID")));
    let message = body["message"].as_str().unwrap();
    assert!(!message.is_empty() && !message.contains("secret"));
    let (status, body) = answer("application/json", json!({ "model": "x".repeat(2 * 1024 * 1024) }).to_string()).await;
    assert_eq!((status, &body["code"]), (413, &json!("KNOWLEDGE_TOO_LARGE")));
    let (status, body) = answer("text/plain", "model".to_owned()).await;
    assert_eq!((status, &body["code"]), (400, &json!("KNOWLEDGE_INVALID")));
    h.stop().await;
}
