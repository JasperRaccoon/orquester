//! The older-history walk's merge under the window; `history.test.ts` is ported whole in orq-mcp-6.
use super::{ReadOlderHistoryOptions, read_older_history};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    HistoryCursor, ThreadHistoryBounds, ThreadItem, ThreadMessageItem, ThreadMessageRole, ThreadSnapshotPayload, Turn, agent_chat_routes, encode_history_cursor,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::fixtures;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_3::mcp::transcript::TranscriptRange;
use rt::json;
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

/// `n` started turns and their rows: an opening message with a null turn id, a tool call and a reply.
struct Thread {
    turns: Vec<Turn>,
    rows: Vec<Vec<ThreadItem>>,
}

fn thread(n: i64) -> Thread {
    let (mut turns, mut rows) = (Vec::new(), Vec::new());
    for t in 1..=n {
        let id = format!("t{t}");
        let ask = ThreadMessageItem { turn_id: None, id: format!("ask-{t}"), ..fixtures::message(ThreadMessageRole::User, "ask") };
        let mut call = fixtures::activity("tool.completed", json!({ "itemType": "command_execution", "toolUseId": id, "status": "completed" }));
        (call.turn_id, call.id) = (Some(id.clone()), format!("call-{t}"));
        let reply = ThreadMessageItem { turn_id: Some(id.clone()), id: format!("reply-{t}"), ..fixtures::message(ThreadMessageRole::Assistant, "reply") };
        turns.push(Turn {
            turn_id: Some(id),
            turn_count: Some(t),
            requested_at: ask.created_at.clone(),
            started_at: Some(ask.created_at.clone()),
            completed_at: Some(reply.created_at.clone()),
            user_message_id: Some(ask.id.clone()),
            ..fixtures::turn()
        });
        rows.push(vec![ask.into(), call.into(), reply.into()]);
    }
    Thread { turns, rows }
}

impl Thread {
    fn rows_of(&self, from: usize, to: usize) -> Vec<ThreadItem> {
        self.rows[from - 1..to].concat()
    }

    /// The window holds turns `oldest`..n.
    fn windowed(&self, oldest: usize) -> ThreadSnapshotPayload {
        let n = self.turns.len();
        let history = ThreadHistoryBounds {
            indexed: Some(true),
            has_older: true,
            before_cursor: Some("window".into()),
            oldest_retained_ordinal: Some(oldest as i64),
            total_turns: n as i64,
            window_cut: None,
            origin: rt::Origin::new(),
        };
        ThreadSnapshotPayload { turns: self.turns.clone(), items: self.rows_of(oldest, n), history: Some(history), ..fixtures::snapshot() }
    }

    fn cursor_at(&self, k: usize, before_seq: i64) -> String {
        let turn = &self.turns[k - 1];
        encode_history_cursor(&HistoryCursor {
            thread_id: "c1".into(),
            before_anchor_at: turn.requested_at.clone(),
            before_turn_id: turn.turn_id.clone().unwrap(),
            before_seq: Some(before_seq),
        })
    }
}

fn page(items: &[ThreadItem], before_cursor: Option<String>) -> DaemonResponse {
    let body = json!({ "threadId": "c1", "turns": [], "items": json::to_value(items), "checkpoints": [], "page": { "beforeCursor": before_cursor }, "seq": 999 });
    DaemonResponse { status: 200, body }
}

/// A host answering each history request with the next of `answers`, then 404.
fn host(answers: Vec<DaemonResponse>) -> Rc<FakeDaemonApi> {
    let n = Cell::new(0);
    FakeDaemonApi::new().on_fn(DaemonMethod::Get, &agent_chat_routes::history("c1"), move |_| {
        n.set(n.get() + 1);
        Ok(answers.get(n.get() - 1).cloned().unwrap_or(DaemonResponse { status: 404, body: json!({ "code": "NOT_FOUND", "message": "no more pages" }) }))
    })
}

fn ids(snapshot: &ThreadSnapshotPayload) -> Vec<String> {
    let items = json::to_value(&snapshot.items);
    items.as_array().unwrap().iter().map(|item| item["id"].as_str().unwrap().to_owned()).collect()
}

/// Pages are merged under the window until the range's first turn is whole
#[rt::test]
async fn pages_are_merged_under_the_window() {
    let t = thread(10);
    let api = host(vec![page(&t.rows_of(6, 7), Some(t.cursor_at(6, 50))), page(&t.rows_of(3, 5), Some(t.cursor_at(3, 20)))]);
    let window = t.windowed(8);
    let read = read_older_history(&*api, "c1", &window, TranscriptRange { start: 4, end: 10 }, ReadOlderHistoryOptions::default()).await;
    assert_eq!(read.unavailable, None);
    assert_eq!(ids(&read.snapshot), ids(&ThreadSnapshotPayload { items: t.rows_of(3, 10), ..window.clone() }));
    assert_eq!(api.calls.borrow().len(), 2);
}
