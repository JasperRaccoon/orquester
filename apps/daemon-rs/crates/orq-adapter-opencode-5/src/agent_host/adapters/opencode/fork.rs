//! Port of apps/daemon/src/agent-host/adapters/opencode/fork.ts
//!
//! OpenCode adapter: forking a conversation into ANOTHER thread (thread lineage, spec 2026-10-14 §6).
//!
//! Native: `POST /session/:id/fork {messageID?, directory}` copies the source session's messages BEFORE `messageID` (all of them without one)
//! into a new session, re-minting every message id (fixtures README observation 17): the call a rewind already makes (`session.rs`
//! `rollback_thread`), and which is likewise verified here by the fork's message count. The source session is only read: unlike a rewind, nothing
//! re-points it. The child resumes the fork in place (`OpenCodeThreadSession::start`, same directory), which re-asserts its own ruleset.
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::{OpenCodeClient, OpenCodeRequestOptions};
use orq_adapter_opencode_1::agent_host::adapters::opencode::routes::{ForkBody, OpenCodeMessageWithParts, open_code_routes};
use orq_agent_host_support_2::agent_host::support::deadline::AGENT_HOST_DEADLINES;
use rt::{Error, Result, json};
use serde_json::Value;

/// The refusal of a thread with no upstream session, or of a cut that keeps nothing.
pub const OPENCODE_FORK_NO_SESSION: &str = "OpenCode has no saved conversation for this thread yet, so there is nothing to fork.";
const OPENCODE_FORK_BOUNDARY_GONE: &str = "opencode: the message to fork from is no longer in this conversation";

/// Where a fork cuts, and how many messages it must then hold.
struct ForkPlan {
    /// `None`: the whole conversation.
    message_id: Option<String>,
    expected_count: usize,
}

/// Where to cut: the fork keeps every message before the user message that opens the first removed turn. A turn id the fold holds for OpenCode is
/// an OpenCode message id (a live turn's prompt, a replayed turn's assistant message or trailing prompt), so it is looked up in the list itself
/// and walked back to its prompt, as a rewind does. An id that is not there is a refusal, never a guess.
fn plan_open_code_fork(messages: &[OpenCodeMessageWithParts], first_removed_message_id: Option<&str>) -> Result<ForkPlan> {
    let Some(first_removed) = first_removed_message_id else {
        return Ok(ForkPlan { message_id: None, expected_count: messages.len() });
    };
    let gone = || Error::new(OPENCODE_FORK_BOUNDARY_GONE);
    let index = messages.iter().position(|entry| entry.id() == Some(first_removed)).ok_or_else(gone)?;
    let prompt = messages[..=index].iter().enumerate().rev().filter(|(_, entry)| json::get_str(&entry.info, &["role"]) == Some("user"));
    let cut = prompt.filter_map(|(at, entry)| Some((at, entry.id()?))).next();
    let (at, message_id) = cut.ok_or_else(gone)?;
    Ok(ForkPlan { message_id: Some(message_id.to_owned()), expected_count: at })
}

fn options() -> OpenCodeRequestOptions {
    OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.session_open_ms)
}

async fn list_messages(client: &OpenCodeClient, session_id: &str) -> Result<Vec<OpenCodeMessageWithParts>> {
    let list = client.get::<Value>(&open_code_routes::messages(session_id), options()).await?;
    Ok(match list {
        Value::Array(entries) => entries.into_iter().map(Into::into).collect(),
        _ => vec![],
    })
}

/// [`fork_open_code_session`]'s input.
#[derive(Clone)]
pub struct ForkOpenCodeSessionInput {
    /// A test's fake is a client over its own `fetch_impl`.
    pub client: OpenCodeClient,
    pub source_session_id: String,
    /// The message the first removed turn is known by; `None` keeps the whole conversation.
    pub first_removed_message_id: Option<String>,
    pub directory: String,
}

/// Fork `source_session_id` before `first_removed_message_id` and answer the new session id. A fork that did not keep the asked part, or that
/// cannot be read back, is deleted before this fails.
pub async fn fork_open_code_session(input: ForkOpenCodeSessionInput) -> Result<String> {
    let ForkOpenCodeSessionInput { client, source_session_id, first_removed_message_id, directory } = input;
    let source = list_messages(&client, &source_session_id).await?;
    let plan = plan_open_code_fork(&source, first_removed_message_id.as_deref())?;
    if plan.expected_count == 0 {
        return Err(Error::new(OPENCODE_FORK_NO_SESSION));
    }
    let body = ForkBody { message_id: plan.message_id.clone(), directory: Some(directory) };
    let fork = client.post::<Value>(&open_code_routes::fork(&source_session_id), options().body(&body)).await?;
    let Some(fork_id) = json::get_str(&fork, &["id"]) else {
        return Err(Error::new("OpenCode session fork returned no session payload."));
    };
    // A whole-session fork may legitimately hold more than was read a moment ago (the source moved on); a cut fork must hold exactly the kept
    // part. One that does not, or cannot be read back, is deleted before the host falls back to the transcript, or it would sit in OpenCode's
    // session list as an orphan no thread owns.
    let kept = |count: usize| if plan.message_id.is_some() { count == plan.expected_count } else { count >= plan.expected_count };
    let refused = match list_messages(&client, fork_id).await {
        Ok(forked) if kept(forked.len()) => return Ok(fork_id.to_owned()),
        Ok(_) => Error::new("OpenCode did not preserve the requested fork point."),
        Err(error) => error,
    };
    let _ = client.delete::<Value>(&open_code_routes::session(fork_id), options()).await;
    Err(refused)
}

#[cfg(test)]
#[path = "fork_test.rs"]
mod fork_test;
