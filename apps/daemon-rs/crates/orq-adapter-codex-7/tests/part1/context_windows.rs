//! Port of apps/daemon/src/agent-host/adapters/codex/context-windows.test.ts
//!
//! A model's autocompact limit, from the CLI's catalogue to the thread config, against the scripted mock app-server.
use crate::support::{Cleanups, resolve_bin, start_input, system_home};
use orq_adapter_codex_7::agent_host::adapters::codex::testing::{MockCodexServer, MockConfig, create_fake_context};
use orq_agent_host_boxes_1::agent_host::adapter::{AgentAdapter, RefreshSnapshotInput, StartSessionInput};
use rt::json;
use serde_json::{Value, json};
use std::rc::Rc;

struct Setup {
    cleanups: Cleanups,
    server: MockCodexServer,
    adapter: Rc<dyn AgentAdapter>,
}
async fn setup(mock: MockConfig) -> Setup {
    let mut cleanups = Cleanups::default();
    let server = cleanups.server(mock);
    let fake = create_fake_context(|context| context.resolve_bin = resolve_bin(&server.bin));
    let adapter = cleanups.adapter(&fake).await;
    Setup { cleanups, server, adapter }
}
impl Setup {
    /// Starts (or resumes) the thread; the method that opened it and its `config`.
    async fn start(&self, limits: &[(&str, i64)], resume_cursor: Option<Value>) -> (String, Value) {
        let input = StartSessionInput {
            auto_compact_limits: Some(limits.iter().map(|(key, tokens)| ((*key).to_owned(), *tokens)).collect()),
            resume_cursor,
            ..start_input("t1", system_home(&self.server.dir))
        };
        self.adapter.start_session(input).await.unwrap();
        let opened = self.server.received().unwrap().into_iter().rfind(|frame| matches!(frame.method.as_deref(), Some("thread/start" | "thread/resume")));
        let opened = opened.unwrap();
        (opened.method.unwrap(), opened.params.unwrap().get("config").cloned().unwrap_or_else(|| json!({})))
    }
}

fn gpt_5_5() -> Value {
    json!({ "slug": "gpt-5.5", "context_window": 272_000, "max_context_window": 872_000, "effective_context_window_percent": 95 })
}

/// offers what the CLI hands out of each window, and asks for the raw window that hands out the limit
#[rt::test]
async fn offers_what_the_cli_hands_out_and_asks_for_the_raw_window() {
    let s = setup(MockConfig { debug_models: Some(vec![gpt_5_5()]), ..Default::default() }).await;
    let snapshot = s.adapter.refresh_snapshot(RefreshSnapshotInput::default()).await.unwrap();
    let model = snapshot.models.iter().find(|entry| entry.slug == "gpt-5.5").unwrap();
    assert_eq!(json::to_value(&model.auto_compact), json!({ "key": "gpt-5.5", "maxTokens": 828_400, "defaultTokens": 258_400 }));

    let (method, config) = s.start(&[("gpt-5.5", 828_400), ("gpt-other", 200_000)], None).await;
    assert_eq!(method, "thread/start");
    assert_eq!(config["model_context_window"], 872_000);
    assert_eq!(config["model_auto_compact_token_limit"], 784_800, "a lower one in config.toml must not win");

    let (method, config) = s.start(&[("gpt-5.5", 400_000)], Some(json!({ "threadId": "thread-mock-1" }))).await;
    assert_eq!(method, "thread/resume");
    assert_eq!(config["model_context_window"], 421_053);
    s.cleanups.run().await;
}

/// leaves the CLI's own window alone when the model has no limit
#[rt::test]
async fn leaves_the_clis_own_window_alone_when_the_model_has_no_limit() {
    let s = setup(MockConfig { debug_models: Some(vec![gpt_5_5()]), ..Default::default() }).await;
    let (_, config) = s.start(&[("gpt-other", 200_000)], None).await;
    assert_eq!(config.get("model_context_window"), None);
    assert_eq!(config.get("model_auto_compact_token_limit"), None);
    s.cleanups.run().await;
}

/// a CLI that prints no catalogue still probes, without offering a limit
#[rt::test]
async fn a_cli_that_prints_no_catalogue_still_probes() {
    let s = setup(MockConfig::default()).await;
    let snapshot = s.adapter.refresh_snapshot(RefreshSnapshotInput::default()).await.unwrap();
    assert_eq!(json::to_value(&snapshot)["status"], "ready");
    assert!(snapshot.models.first().is_none_or(|model| model.auto_compact.is_none()));
    s.cleanups.run().await;
}
