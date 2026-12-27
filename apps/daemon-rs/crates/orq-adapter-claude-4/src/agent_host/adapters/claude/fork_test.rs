//! Port of apps/daemon/src/agent-host/adapters/claude/fork.test.ts
//!
//! Thread lineage: Claude's native fork (spec 2026-10-14 §6), the SDK's `fork_session`, cut by turn id through the rewind planner, against a
//! fake history reader.
use super::super::history::{ClaudeHistoryForkInput, ClaudeHistoryReadInput, ClaudeHistoryReader, ForkSessionResult};
use super::super::rollback::{ClaudeHistoryMessage, ClaudeHistoryMessageType};
use super::{ForkClaudeConversationInput, fork_claude_conversation};
use async_trait::async_trait;
use orq_adapter_claude_3::agent_host::adapters::claude::cursor::{ClaudeResumeCursor, ClaudeTurnBoundary};
use rt::Result;
use serde_json::json;
use std::cell::RefCell;

fn human(uuid: &str, text: &str) -> ClaudeHistoryMessage {
    let message = json!({ "role": "user", "content": text });
    ClaudeHistoryMessage { parent_tool_use_id: Some(None), ..ClaudeHistoryMessage::new(ClaudeHistoryMessageType::User, uuid, Some(message)) }
}
fn reply(uuid: &str) -> ClaudeHistoryMessage {
    let message = json!({ "role": "assistant", "content": [{ "type": "text", "text": uuid }] });
    ClaudeHistoryMessage::new(ClaudeHistoryMessageType::Assistant, uuid, Some(message))
}

fn transcript() -> Vec<ClaudeHistoryMessage> {
    vec![human("t1", "one"), reply("a1"), human("t2", "two"), reply("a2"), human("t3", "three"), reply("a3")]
}

struct FakeHistory {
    messages: Vec<ClaudeHistoryMessage>,
    forks: RefCell<Vec<ClaudeHistoryForkInput>>,
    /// The fork comes back without its last message.
    drops_last: bool,
}

fn fake_history(messages: Vec<ClaudeHistoryMessage>) -> FakeHistory {
    FakeHistory { messages, forks: RefCell::default(), drops_last: false }
}

#[async_trait(?Send)]
impl ClaudeHistoryReader for FakeHistory {
    async fn read_messages(&self, input: ClaudeHistoryReadInput) -> Result<Vec<ClaudeHistoryMessage>> {
        if input.session_id != "forked-session" {
            return Ok(self.messages.clone());
        }
        let forks = self.forks.borrow();
        let last = forks.last().map(|fork| fork.up_to_message_id.as_str());
        let end = self.messages.iter().position(|message| Some(message.uuid.as_str()) == last).map_or(0, |index| index + 1);
        let copy = self.messages[..end].iter().map(|message| ClaudeHistoryMessage { uuid: format!("fork-{}", message.uuid), ..message.clone() });
        let mut copy: Vec<_> = copy.collect();
        if self.drops_last {
            copy.pop();
        }
        Ok(copy)
    }
    async fn fork(&self, input: ClaudeHistoryForkInput) -> Result<ForkSessionResult> {
        self.forks.borrow_mut().push(input);
        Ok(ForkSessionResult { session_id: "forked-session".into() })
    }
}

fn cursor(resume: &str) -> ClaudeResumeCursor {
    ClaudeResumeCursor { resume: resume.into(), ..Default::default() }
}

async fn fork(history: &FakeHistory, cursor: ClaudeResumeCursor, cwd: &str, first_removed_turn_id: Option<&str>) -> Result<ClaudeResumeCursor> {
    let input = ForkClaudeConversationInput { history, cursor: &cursor, thread_id: "child", cwd, first_removed_turn_id, preserved_uuids: None };
    fork_claude_conversation(input).await
}

fn rejects(result: Result<ClaudeResumeCursor>, message: &str) {
    let error = result.expect_err("the fork is refused");
    assert!(error.message().contains(message), "{}", error.message());
}

/// forks at the last message before the first removed turn
#[rt::test]
async fn forks_at_the_last_message_before_the_first_removed_turn() {
    let history = fake_history(transcript());
    let source = ClaudeResumeCursor { thread_id: Some("parent".into()), ..cursor("source-session") };
    let child = fork(&history, source, "/work/project", Some("t3")).await.unwrap();
    let expected = ClaudeHistoryForkInput { session_id: "source-session".into(), up_to_message_id: "a2".into(), cwd: Some("/work/project".into()) };
    assert_eq!(*history.forks.borrow(), [expected]);
    // The child's minimal create-time cursor, never the parent's.
    assert_eq!(child, ClaudeResumeCursor { thread_id: Some("child".into()), ..cursor("forked-session") });
}

/// resolves a turn through the cursor's boundary pairs after a rewind re-minted the uuids
#[rt::test]
async fn resolves_a_turn_through_the_cursors_boundary_pairs() {
    let history = fake_history(vec![human("x1", "one"), reply("y1"), human("x2", "two"), reply("y2")]);
    let pair = |turn_id: &str, uuid: &str| ClaudeTurnBoundary { turn_id: turn_id.into(), uuid: Some(uuid.into()) };
    let source = ClaudeResumeCursor {
        thread_id: Some("parent".into()),
        turn_boundaries: Some(vec![pair("t1", "x1"), pair("t2", "x2")]),
        ..cursor("source-session")
    };
    fork(&history, source, "/work/project", Some("t2")).await.unwrap();
    assert_eq!(history.forks.borrow()[0].up_to_message_id, "y1");
}

/// copies the whole conversation when nothing is removed, up to a resume-at point
#[rt::test]
async fn copies_the_whole_conversation_up_to_a_resume_at_point() {
    let history = fake_history(transcript());
    let source = ClaudeResumeCursor { thread_id: Some("parent".into()), resume_session_at: Some("a2".into()), ..cursor("s") };
    fork(&history, source, "/w", None).await.unwrap();
    assert_eq!(history.forks.borrow()[0].up_to_message_id, "a2");
}

/// does not copy past a missing resume point
#[rt::test]
async fn does_not_copy_past_a_missing_resume_point() {
    let history = fake_history(transcript());
    let source = ClaudeResumeCursor { resume_session_at: Some("missing".into()), ..cursor("s") };
    rejects(fork(&history, source, "/w", None).await, "boundary is unavailable");
    assert!(history.forks.borrow().is_empty());
}

/// rejects a child whose conversation drops a retained reply
#[rt::test]
async fn rejects_a_child_whose_conversation_drops_a_retained_reply() {
    let history = FakeHistory { drops_last: true, ..fake_history(transcript()) };
    rejects(fork(&history, cursor("s"), "/w", Some("t3")).await, "did not preserve");
}

/// refuses a turn the transcript cannot place, before any fork exists
#[rt::test]
async fn refuses_a_turn_the_transcript_cannot_place() {
    let history = fake_history(transcript());
    rejects(fork(&history, cursor("s"), "/w", Some("unknown")).await, "boundary is unavailable");
    assert_eq!(history.forks.borrow().len(), 0);
}

/// refuses an empty transcript
#[rt::test]
async fn refuses_an_empty_transcript() {
    let history = fake_history(vec![]);
    rejects(fork(&history, cursor("s"), "/w", None).await, "no saved conversation");
    assert!(history.forks.borrow().is_empty(), "an empty conversation never creates a native fork");
}
