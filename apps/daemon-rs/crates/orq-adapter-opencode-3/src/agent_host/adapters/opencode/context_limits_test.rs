//! Port of apps/daemon/src/agent-host/adapters/opencode/context-limits.test.ts
//!
//! OpenCode: the user's autocompact limits as a server starts with them, against the scripted mock peer of `testing/peer.rs`.
use crate::agent_host::adapters::opencode::server::{OpenCodeServerPool, OpenCodeServerPoolOptions};
use indexmap::IndexMap;
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::OpenCodeRequestOptions;
use orq_adapter_opencode_2::agent_host::adapters::opencode::testing::peer::make_peer;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterLogger, LogDetail};
use rt::abort::AbortController;
use rt::{Env, json};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

fn user_config() -> Value {
    json!({ "theme": "x", "provider": { "openai": { "options": { "baseURL": "http://localhost" } } } })
}

fn cli_model(slug: &str, limit: Value) -> String {
    let id = slug.split_once('/').unwrap().1;
    format!("{slug}\n{}", json::stringify_pretty(&json!({ "id": id, "name": slug, "limit": limit }), 2))
}

#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl AdapterLogger for Warnings {
    fn debug(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn info(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn warn(&self, message: &str, _: Option<LogDetail<'_>>) {
        self.0.borrow_mut().push(message.to_owned());
    }
    fn error(&self, _: &str, _: Option<LogDetail<'_>>) {}
}

struct Started {
    config: Value,
    maximums: Vec<(String, i64)>,
    warnings: Vec<String>,
}

/// The config content and maximums of a server started with `limits`, and what was logged.
async fn start_with(limits: &[(&str, i64)], models: &str) -> Started {
    let peer = make_peer();
    let (warnings, controller) = (Rc::new(Warnings::default()), AbortController::new());
    let limits: IndexMap<String, i64> = limits.iter().map(|(slug, tokens)| ((*slug).to_owned(), *tokens)).collect();
    let env = Env::from([
        ("PATH".to_owned(), rt::env::get("PATH").unwrap_or_default()),
        ("HOME".to_owned(), peer.dir.clone()),
        ("TMPDIR".to_owned(), peer.dir.clone()),
        ("OPENCODE_CONFIG_CONTENT".to_owned(), json::stringify(&user_config())),
        ("MOCK_CLI_MODELS".to_owned(), models.to_owned()),
        ("MOCK_REPORT_ENV".to_owned(), "OPENCODE_CONFIG_CONTENT".to_owned()),
    ]);
    let bin = peer.bin.clone();
    let resolve_bin = move || -> rt::LocalBoxFuture<'static, rt::Result<String>> { Box::pin(std::future::ready(Ok(bin.clone()))) };
    let pool = OpenCodeServerPool::new(OpenCodeServerPoolOptions {
        auto_compact_limits: Some(Rc::new(move || Box::pin(std::future::ready(Ok(limits.clone()))))),
        ..OpenCodeServerPoolOptions::new(warnings.clone(), Rc::new(resolve_bin), Rc::new(move |_| Ok(env.clone())), controller.signal())
    });
    let server = pool.acquire(&peer.dir, None, None).await.unwrap();
    let env: Value = server.client(&peer.dir, None).get("/__peer/env", OpenCodeRequestOptions::new(5_000)).await.unwrap();
    server.release();
    pool.stop_all().await.unwrap();
    controller.abort();
    peer.cleanup();
    Started {
        config: json::parse(env["OPENCODE_CONFIG_CONTENT"].as_str().unwrap()).unwrap(),
        maximums: server.context_maximums.iter().map(|(slug, tokens)| (slug.clone(), *tokens)).collect(),
        warnings: warnings.0.take(),
    }
}

/// a limit under the model's window becomes its `limit`, merged into the user's config, and the real one is kept
#[rt::test]
async fn a_limit_under_the_window_becomes_the_models_limit() {
    let models = [
        cli_model("openai/gpt", json!({ "context": 1_000_000, "input": 900_000, "output": 128_000 })),
        cli_model("openrouter/vendor/big", json!({ "context": 500_000, "output": 64_000 })),
        cli_model("openai/small", json!({ "context": 150_000, "output": 32_000 })),
        cli_model("openai/untouched", json!({ "context": 400_000, "output": 32_000 })),
    ]
    .join("\n");
    let limits = [("openai/gpt", 300_000), ("openrouter/vendor/big", 200_000), ("openai/small", 200_000), ("gone/model", 100_000)];
    let started = start_with(&limits, &models).await;
    let expected = json!({
        "theme": "x",
        "provider": {
            "openai": {
                "options": { "baseURL": "http://localhost" },
                "models": { "gpt": { "limit": { "context": 300_000, "input": 300_000, "output": 128_000 } } },
            },
            "openrouter": { "models": { "vendor/big": { "limit": { "context": 200_000, "output": 64_000 } } } },
        },
    });
    assert_eq!(started.config, expected);
    assert_eq!(started.maximums, [("openai/gpt".to_owned(), 1_000_000), ("openrouter/vendor/big".to_owned(), 500_000)]);
}

/// without a limit the server starts with the user's config as it is
#[rt::test]
async fn without_a_limit_the_config_is_untouched() {
    let started = start_with(&[], &cli_model("openai/gpt", json!({ "context": 1_000_000, "output": 128_000 }))).await;
    assert_eq!(started.config, user_config());
}

/// a server still starts, without the limits, when the CLI cannot list the models
#[rt::test]
async fn a_server_starts_without_limits_when_the_models_cannot_be_listed() {
    let started = start_with(&[("openai/gpt", 300_000)], "fail").await;
    assert_eq!(started.config, user_config());
    assert_eq!(started.warnings.len(), 1);
}
