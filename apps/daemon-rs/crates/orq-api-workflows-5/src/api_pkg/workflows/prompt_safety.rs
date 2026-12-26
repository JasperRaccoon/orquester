//! Port of packages/api/src/workflows/prompt-safety.ts
//!
//! Automated workflows: untrusted data in an agent prompt.
//!
//! A workflow's own template text is the author's instructions; some of what its `{{…}}` inserts was written by someone else. That
//! data is inserted framed: wrapped in `<workflow-data-ID>` tags (the daemon picks a fresh random ID per render, so a value cannot
//! close its own frame), with `$skill`, `@file` and `/command` mentions broken so the agent CLI never acts on them, credentials
//! redacted, and one closing note telling the agent the tagged text is data, not instructions.
//!
//! What counts as untrusted ([`create_prompt_trust`]):
//! - a git trigger's event text: PR title, body, author and branches, release name, tag and body, the pushed ref, branch and tag;
//!   read as `trigger.*`, the git trigger block's output, or `input` from it. The repository, SHAs, numbers, action and GitHub URLs
//!   are not free text.
//! - an HTTP block's response (headers, body; not the status code), and a Run workflow block's output (another run's data).
//! - a sub-workflow's `trigger.input` when the parent passed untrusted data in.
//! - the output of a Code, Shell or flow block (IF, Switch, Merge, Wait, Stop) when the run carries untrusted data it could have
//!   read: a git-triggered run, a child given untrusted input, or an HTTP / Run workflow block that is not after it in the graph.
//! - a loop's feedback (`loop.feedback`, spec 2026-11-10 §7.2): a reviewer's summary or a gate decision's comment, carried back into
//!   the step a loop edge runs again.
//!
//! Agent outputs, secrets, project, run and workflow fields, a manual run's input and a schedule's times are the author's own and
//! stay as written. A number or a boolean carries no text and is never framed. The editor's `untrusted_prompt_input` warning
//! (validate) still flags the direct references.
use orq_api_workflows_1::api_pkg::workflows::expressions::{ExpressionContext, ExpressionPathKey, ExpressionRoot};
use orq_api_workflows_2::api_pkg::workflows::types::Workflow;
use rt::json::Value;
use serde::Serialize;

/// The tag name prefix; the frame ID follows it (`workflow-data-1a2b3c4d5e6f`).
pub const PROMPT_DATA_TAG_PREFIX: &str = "workflow-data-";

/// `text` with every mention broken by a word joiner (U+2060), so no agent CLI acts on it.
pub fn defuse_prompt_mentions(text: &str) -> String {
    todo!()
}

/// Whether an object key names a credential. Matched per word (`x-auth-token` → x, auth, token; `apiKey` → api, key), so `author` or
/// `keyboard` never match.
pub fn is_credential_name(name: &str) -> bool {
    todo!()
}

/// `text` with credential-shaped values (tokens, keys, `Bearer …`, URL passwords) replaced by `[redacted]`.
pub fn redact_credential_text(text: &str) -> String {
    todo!()
}

/// A value with credentials redacted: inside an object (rendered whole, like an HTTP block's `headers`) every entry whose key names a
/// credential, and in every text a credential-shaped value. A key the template names itself (`headers.authorization`) is not inside
/// the value, so only its shape is checked.
pub fn redact_credentials(value: &Value) -> Value {
    todo!()
}

/// The note appended once to a prompt that framed anything.
pub fn prompt_data_note(frame_id: &str) -> String {
    todo!()
}

/// One untrusted value as inserted: redacted, mentions broken, `{variables}` escaped, framed. "" stays "".
pub fn frame_untrusted_value(value: &Value, frame_id: &str) -> String {
    todo!()
}

/// A live input of the block: the block it comes from. TS's list also takes the engine's `{ nodeId, name, output }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptLiveInput {
    pub node_id: String,
    pub name: String,
}

/// What [`create_prompt_trust`] reads.
#[derive(Clone, Debug)]
pub struct PromptTrustInput<'a> {
    pub workflow: &'a Workflow,
    /// The block whose template renders.
    pub node_id: &'a str,
    /// The run's trigger payload, as `{{ trigger }}` reads it (any JSON); `null` when there is none.
    pub trigger: &'a Value,
    /// The block's live inputs (the engine's `live_inputs`), in edge order.
    pub live_inputs: Vec<PromptLiveInput>,
}

/// Whether a value read at `root.path` may carry text someone other than the author wrote.
pub type PromptTrust<'a> = Box<dyn Fn(ExpressionRoot, &[ExpressionPathKey]) -> bool + 'a>;

/// The trust of one block's template in one run. It borrows the workflow; the trigger is read now.
pub fn create_prompt_trust<'a>(input: PromptTrustInput<'a>) -> PromptTrust<'a> {
    todo!()
}

/// A rendered agent prompt.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPromptRender {
    pub text: String,
    pub warnings: Vec<String>,
    /// `RenderResult.truncated`; never set, as an agent prompt renders without a length limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    /// Set when any value was framed (the closing note was appended).
    pub framed: bool,
}

/// Options of [`render_agent_prompt_template`].
#[derive(Clone, Copy)]
pub struct RenderAgentPromptOptions<'a> {
    pub trust: &'a PromptTrust<'a>,
    pub frame_id: &'a str,
}

/// Render an agent prompt's `{{…}}`: every inserted value escaped for the `{variables}` pass, and an untrusted one (per `trust`)
/// framed in `<workflow-data-<frame_id>>` tags, with the closing note appended once when anything was framed. The template's own text
/// is never changed.
pub fn render_agent_prompt_template(template: &str, ctx: &ExpressionContext, opts: RenderAgentPromptOptions<'_>) -> AgentPromptRender {
    todo!()
}
