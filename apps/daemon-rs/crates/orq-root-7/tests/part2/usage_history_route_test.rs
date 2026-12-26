//! Port of apps/daemon/src/usage-history-route.test.ts
//!
//! The Usage view's routes through the daemon's own router: `GET /api/usage/history` merges the chat logs before answering from the ledger,
//! and `PUT /api/usage/prices` validates, persists and reprices that answer.
use crate::assert_matches_re;
use crate::support::{LOCAL, body, call, send, server};
use async_trait::async_trait;
use orq_api_5::api_pkg::{UsageHistoryScope, UsageSpeed};
use orq_root_1::usage_pricing::{UsagePricingConfig, set_usage_pricing_config};
use orq_root_1::usage_pricing_store::{UsagePricingStore, UsagePricingStoreOptions};
use orq_root_2::usage_history::{UsageHistory, UsageHistoryOptions};
use orq_root_2::usage_records::{HOUR_MS, UsageRecord, UsageRecordSource};
use orq_root_7::daemon_index::{ChatThreadUsage, Services, UsageTokens};
use rt::json::Value;
use rt::testing::temp_dir;
use rt::{Promise, Result};
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

/// The prices are the thread's: back to none when the test ends.
struct ResetPrices;
impl Drop for ResetPrices {
    fn drop(&mut self) {
        set_usage_pricing_config(UsagePricingConfig::default());
    }
}

fn chat_record() -> UsageRecord {
    UsageRecord {
        source: UsageHistoryScope::OrquesterChats,
        agent: "opencode".into(),
        model: "house-model".into(),
        hour: rt::time::now_ms().div_euclid(HOUR_MS),
        session: Some("t1".into()),
        speed: UsageSpeed::Standard,
        input: 1_000_000,
        requests: 1,
        ..Default::default()
    }
}

#[derive(Default)]
struct ChatLogs {
    refreshes: Cell<u32>,
}
impl UsageRecordSource for ChatLogs {
    fn history_records(&self) -> Option<Rc<Vec<UsageRecord>>> {
        Some(Rc::new(vec![chat_record()]))
    }
}
#[async_trait(?Send)]
impl ChatThreadUsage for ChatLogs {
    fn refresh(self: Rc<Self>) -> Promise<()> {
        self.refreshes.set(self.refreshes.get() + 1);
        Promise::resolved(())
    }
}

/// Transcripts nothing has scanned yet.
#[derive(Default)]
struct Transcripts {
    scan_requests: Cell<u32>,
}
impl UsageRecordSource for Transcripts {
    fn history_records(&self) -> Option<Rc<Vec<UsageRecord>>> {
        None
    }
}
#[async_trait(?Send)]
impl UsageTokens for Transcripts {
    fn recompute(self: Rc<Self>) -> Promise<Result<()>> {
        Promise::resolved(Ok(()))
    }
    fn request_recompute(self: Rc<Self>) {
        self.scan_requests.set(self.scan_requests.get() + 1);
    }
}

/// The named fields of each entry of `list`.
fn rows(list: &Value, fields: &[&str]) -> Vec<Value> {
    list.as_array().unwrap().iter().map(|row| fields.iter().map(|field| row[*field].clone()).collect()).collect()
}

/// history answers from the ledger after merging the chat logs; a price edit is validated, then reprices it
#[rt::test]
async fn history_answers_from_the_ledger_after_merging_the_chat_logs_and_a_price_edit_reprices_it() {
    let _reset = ResetPrices;
    let root = temp_dir("orq-usage-history-route-");
    let (chat_logs, transcripts) = (Rc::new(ChatLogs::default()), Rc::new(Transcripts::default()));
    let workspaces = root.path().to_owned();
    let usage_history = UsageHistory::new(UsageHistoryOptions {
        path: root.join("usage-history.json"),
        workspaces_dir: Rc::new(move || workspaces.clone()),
        now: None,
        logger: None,
    });
    let usage_pricing = UsagePricingStore::new(UsagePricingStoreOptions { path: root.join("usage-pricing.json"), now: None, logger: None });
    usage_pricing.load().await;
    let services = Services {
        usage_tokens: Some(transcripts.clone()),
        chat_thread_usage: Some(chat_logs.clone()),
        usage_history: Some(usage_history),
        usage_pricing: Some(usage_pricing),
        ..Default::default()
    };
    let app = server(&root, services, LOCAL);
    const HISTORY: &str = "/api/usage/history?range=7d&tz=Europe/Berlin";

    let bad = call(&app, "GET", "/api/usage/history?range=91d").await;
    assert_eq!(bad.status_code, 400);
    assert_eq!(body(&bad)["code"], "INVALID_REQUEST");

    let before = body(&call(&app, "GET", HISTORY).await);
    assert_eq!(chat_logs.refreshes.get(), 1);
    assert_eq!(transcripts.scan_requests.get(), 1, "no transcript scan yet: one is asked for, and the answer says so");
    assert_eq!(before["scanning"], true);
    let unpriced = json!(["opencode", "house-model", "unpriced", null]);
    assert_eq!(rows(&before["buckets"], &["agent", "model", "costSource", "costUsd"]), [unpriced]);

    let refused = send(&app, "PUT", "/api/usage/prices", json!({ "overrides": { "house-model": { "input": -1, "output": 1 } } })).await;
    assert_eq!(refused.status_code, 400);
    assert_eq!(body(&refused)["code"], "INVALID_REQUEST");
    let message = body(&refused)["message"].as_str().unwrap().to_owned();
    assert_matches_re!(message, "input price of house-model");

    let saved = send(&app, "PUT", "/api/usage/prices", json!({ "overrides": { "house-model": { "input": 2, "output": 8 } } })).await;
    assert_eq!(saved.status_code, 200);
    let prices = body(&saved);
    assert_eq!(prices["overrides"], json!({ "house-model": { "input": 2, "output": 8 } }));
    assert_eq!(rows(&prices["seenModels"], &["model", "status"]), [json!(["house-model", "override"])]);

    let after = body(&call(&app, "GET", HISTORY).await);
    assert_eq!(rows(&after["buckets"], &["costSource", "costUsd"]), [json!(["estimated", 2])]);
    app.close().await.unwrap();
}
