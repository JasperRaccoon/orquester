//! Port of apps/daemon/src/usage-claude.testing.ts
use crate::usage_sources::{ClaudeSourceOptions, ClaudeUsageSource, create_claude_source};
use rt::fetch::{FetchOverrideGuard, Response, fetch_fn, override_fetch};
use rt::json::Value;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

/// A signed-in Claude home whose token expires 90 minutes after `now`, an endpoint that always gives one answer, and a clock starting at `now`.
pub struct ClaudeUsageFixture {
    pub source: Rc<ClaudeUsageSource>,
    pub clock: Rc<Cell<i64>>,
    pub fetches: Rc<Cell<usize>>,
    _fetch: FetchOverrideGuard,
    _homes: (TempDir, TempDir),
}
pub fn claude_usage_fixture(now: i64, body: Value) -> ClaudeUsageFixture {
    let (claude_home, userhome) = (temp_dir("orq-usage-claude-"), temp_dir("orq-usage-claude-home-"));
    let creds = json!({ "claudeAiOauth": { "accessToken": "tok", "expiresAt": now + 90 * 60_000, "subscriptionType": "max" } });
    claude_home.write(".credentials.json", creds.to_string());
    let (clock, fetches) = (Rc::new(Cell::new(now)), Rc::new(Cell::new(0)));
    let (at, count) = (clock.clone(), fetches.clone());
    let fetch = override_fetch(fetch_fn(move |_, _| {
        count.set(count.get() + 1);
        let response = Response::from_json(&body, 200);
        async move { response }
    }));
    let source = create_claude_source(ClaudeSourceOptions {
        userhome: userhome.path().into(),
        now: Rc::new(move || at.get()),
        claude_home: Some(claude_home.path().into()),
        logger: None,
        state: None,
    });
    ClaudeUsageFixture { source, clock, fetches, _fetch: fetch, _homes: (claude_home, userhome) }
}
