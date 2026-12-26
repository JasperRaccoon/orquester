//! Port of apps/daemon/src/mcp/tools/workflow-preview.ts
//!
//! Workflows family (unified MCP design 2026-10-15 §4.1, §7.1, §7.2, D-25): the pure half the workflow tools (`workflows.rs`) and the
//! saved-prompt tools share, reaching the daemon through `DaemonApi` only (the catalog's import-graph rule):
//!
//! - the workflow route helpers (errors, problems, reads);
//! - a workflow's project UNION (D-25): its project (an existing one, or a temporary one in a workspace), every block's
//!   `project_override`, a `set_project` op's project, and, recursively, every sub-workflow a `workflow` block runs;
//! - the Admin cards' COMPLETE previews (§7.1): triggers, every block with code/shell sources, HTTP requests and agent prompts in full
//!   (a saved prompt's current body in full, labelled with its title), the union with each workspace's git identity, validation
//!   problems, and for an edit the ops and a graph diff;
//! - the pins those previews freeze (§7.2: the workflow revision, each shown prompt's SHA-256) and their re-verification
//!   (`PREVIEW_STALE`);
//! - which workflows reference a saved prompt ([`workflows_referencing_prompt`]);
//! - the workflows that run one as a sub-workflow ([`workflow_callers`]).
//!
//! The last two read the daemon's reference index (`workflow_routes.workflow_references` / `prompt_references`), which the workflow
//! store keeps in step with every save; an answer the index cannot give (a definition this build cannot read) is `None` here, and
//! callers fail closed.
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    ApprovalPreviewSection, ApprovalPreviewWarningLevel, GetWorkflowResponse, GraphLike, Workflow, WorkflowEdge, WorkflowInputDecl,
    WorkflowInputError, WorkflowMembers, WorkflowNode, WorkflowProblem, WorkflowProject, WorkflowReferenceNode, members_of,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonResponse};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalPreview, CallApprovalOutcome, ScopeClaim, ToolCaller};
use rt::Result;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::LazyLock;

// Route helpers

/// A plain JSON object: `value.as_object()` is the narrowing.
pub fn is_record(value: &Value) -> bool {
    value.is_object()
}

/// What follows an error's message, by code.
fn error_hint(code: &str) -> &'static str {
    match code {
        "WORKFLOW_NOT_FOUND" => " list_workflows shows the workflows and their ids.",
        "RUN_NOT_FOUND" => " get_workflow_runs {workflowId} lists a workflow's runs.",
        "NODE_NOT_FOUND" => " get_workflow lists the blocks' ids and names.",
        "REVISION_CONFLICT" => {
            " The workflow changed since you read it: re-read it with get_workflow (its current revision), then send your ops again."
        }
        "INVALID_WORKFLOW" => " Fix the problems listed; list_workflow_block_types shows each block's config.",
        "RUN_NOT_ACTIVE" => " The run already ended: get_workflow_runs {runId} shows how.",
        "SECRET_INVALID" => " A secret name is A-Z, 0-9 and _, starting with a letter; a value is at most 64 KiB.",
        "INVALID_REPORT" => " Fix what is listed and call report_step_result again.",
        "INVALID_INPUT" => {
            " Fix every input listed and call again: get_workflow shows the declared inputs (name, type, required, values, default)."
        }
        "GATE_NOT_FOUND" => " list_workflow_gates lists the waiting gates with their runId and gateId.",
        "GATE_NOT_DECIDER" => " Do not retry: the person (or the assigned agent) decides this gate.",
        _ => "",
    }
}

/// At most this many input errors in an error's detail (a workflow declares at most 30 inputs).
const MAX_INPUT_ERRORS: usize = 50;

/// Input errors from a daemon body, kept only when they have the shape. `None`: TS's `undefined`.
pub fn sanitize_input_errors(raw: Option<&Value>) -> Vec<WorkflowInputError> {
    todo!()
}

/// INVALID_INPUT before anything starts (a run's card): every problem in the text and in `detail.inputErrors`.
pub fn invalid_input_error(errors: &[WorkflowInputError]) -> ToolError {
    todo!()
}

/// Declared inputs as an agent reads them (`get_workflow`, `list_workflows`): what to pass, compactly.
pub fn inputs_view(inputs: &[WorkflowInputDecl]) -> Vec<Map<String, Value>> {
    todo!()
}

/// Problems listed in a result / an error's detail, and quoted in an error's text.
const MAX_PROBLEMS: usize = 100;
const MAX_PROBLEMS_IN_MESSAGE: usize = 8;

/// Problems from a daemon body, kept only when they have the shape (a route from another build may send anything). `None`: TS's
/// `undefined`.
pub fn sanitize_problems(raw: Option<&Value>) -> Vec<WorkflowProblem> {
    todo!()
}

/// One problem as an error's text or a card says it.
pub fn problem_line(problem: &WorkflowProblem) -> String {
    todo!()
}

/// Errors first, then warnings, then infos: the order a reader fixes them in.
pub fn sorted_problems(problems: &[WorkflowProblem]) -> Vec<WorkflowProblem> {
    todo!()
}

/// What [`problems_view`] answers; its keys are spread into a result.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProblemsView {
    pub problems: Vec<WorkflowProblem>,
    pub error_count: usize,
    pub warning_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problems_omitted: Option<usize>,
}

/// A result's problems: sorted, at most 100, with counts.
pub fn problems_view(problems: &[WorkflowProblem]) -> ProblemsView {
    todo!()
}

/// A failed workflow route as a [`ToolError`]. The workflow envelope `{error: {code, message, problems?}}` passes its code through; its
/// problems go into the text (the part every client shows) and, whole, into `detail.problems`. Anything else falls back to the MCP's
/// generic mapping (`daemon_error`), which never echoes a 5xx body.
pub fn workflow_error(res: &DaemonResponse) -> ToolError {
    todo!()
}

/// The body of a successful workflow response, or [`workflow_error`]. TS only casts the body: with `T = Value` a success never fails.
pub fn expect_workflow_ok<T: DeserializeOwned>(res: DaemonResponse) -> Result<T> {
    todo!()
}

/// One workflow's definition and problems (WORKFLOW_NOT_FOUND passes through).
pub async fn read_workflow(api: &dyn DaemonApi, workflow_id: &str) -> Result<GetWorkflowResponse> {
    todo!()
}

/// Validation problems of a definition the daemon has not saved (the validate route).
pub async fn validate_definition(api: &dyn DaemonApi, workflow: &(impl Serialize + ?Sized)) -> Result<Vec<WorkflowProblem>> {
    todo!()
}

// Labels

/// "Claude" for a chat caller's agent; "An agent" otherwise.
pub fn agent_label(caller: &ToolCaller) -> String {
    super::desktop_preview::agent_label(caller.thread().map(|caller| caller.agent_id.as_str()))
}

/// "ws/project" for an existing project, words for a temp one.
pub fn workflow_project_label(project: &WorkflowProject, workspaces_dir: &str) -> String {
    todo!()
}

// The project union (D-25)

/// A sub-workflow of a [`WorkflowUnion`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowUnionChild {
    pub workflow_id: String,
    /// `None` = not found.
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<WorkflowProject>,
}

/// Every project some definitions touch. `Default` is the empty union.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowUnion {
    /// Canonical project roots, deduplicated, first seen first.
    pub projects: Vec<String>,
    /// Workspaces of temporary projects not created yet.
    pub pending_workspaces: Vec<String>,
    /// Stored members that resolve to no project any more (the card names them; a run fails there).
    pub missing: Vec<String>,
    /// Sub-workflows reached through `workflow` blocks (recursively), with their names.
    pub children: Vec<WorkflowUnionChild>,
}

/// A definition as [`workflow_union`] reads it: `{ id?, project?, nodes? }` with its members already taken (`members_of`, pure), so
/// that a caller holding blocks no schema has read can build them itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnionDefinition {
    pub id: Option<String>,
    pub members: WorkflowMembers,
}

impl UnionDefinition {
    /// `{ project, nodes }`: a definition without an id.
    pub fn new(project: Option<&WorkflowProject>, nodes: &[WorkflowNode]) -> Self {
        Self { id: None, members: members_of(project, nodes) }
    }
}

impl From<&Workflow> for UnionDefinition {
    fn from(workflow: &Workflow) -> Self {
        Self { id: Some(workflow.id.clone()), members: members_of(Some(&workflow.project), &workflow.nodes) }
    }
}

/// The union of every project `definitions` touch (D-25), sub-workflows included (a `workflow` block runs its child in the child's own
/// projects: they are part of what the parent does): `workflow_union(api, [&current, &after])`. Stored members are lenient: a project
/// removed since is listed in `missing`, not refused, so a broken workflow can still be fixed or deleted; members a caller names in
/// ARGUMENTS are resolved strictly before they reach here (`PROJECT_NOT_FOUND`). Children are read up to the sub-workflow depth cap,
/// each once (a cycle stops).
pub async fn workflow_union(
    api: &dyn DaemonApi,
    definitions: impl IntoIterator<Item = impl Into<UnionDefinition>>,
) -> Result<WorkflowUnion> {
    todo!()
}

/// What a card needs for grants (§7.6): the [`ApprovalPreview`] fields [`union_grant_fields`] and [`caller_parts`] decide.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowGrantFields {
    pub child_workflow_ids: Option<Vec<String>>,
    pub caller_workflow_ids: Option<Vec<String>>,
    /// `Some(true)` or absent.
    pub ungrantable: Option<bool>,
}

impl WorkflowGrantFields {
    /// `{ ...preview, ...fields }`: an absent field leaves the preview's as it is.
    pub fn apply_to(self, preview: &mut ApprovalPreview) {
        let Self { child_workflow_ids, caller_workflow_ids, ungrantable } = self;
        if child_workflow_ids.is_some() {
            preview.child_workflow_ids = child_workflow_ids;
        }
        if caller_workflow_ids.is_some() {
            preview.caller_workflow_ids = caller_workflow_ids;
        }
        if ungrantable.is_some() {
            preview.ungrantable = ungrantable;
        }
    }
}

/// What a card needs for grants (§7.6): every sub-workflow the call runs must be covered by the same grant (`child_workflow_ids`), and a
/// member that no longer resolves to a project, or a sub-workflow that does not exist, can be judged by no grant: fail closed
/// (`ungrantable`).
pub fn union_grant_fields(union: &WorkflowUnion) -> WorkflowGrantFields {
    todo!()
}

// Callers: the workflows that run one as a sub-workflow (final review: the reverse direction)

/// A workflow that runs another as a sub-workflow.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowCaller {
    pub workflow_id: String,
    pub name: String,
    pub enabled: bool,
}

/// Every workflow that runs `workflow_id` as a sub-workflow, directly or through others (the reverse of the union's children): a change
/// to it changes what they run. From the daemon's reference index (one read). `None` when they are unknown (the index cannot tell, or
/// cannot be read): the caller fails closed (`ungrantable`).
pub async fn workflow_callers(api: &dyn DaemonApi, workflow_id: &str) -> Result<Option<Vec<WorkflowCaller>>> {
    todo!()
}

const CALLERS_PIN: &str = "callers:";
const UNKNOWN: &str = "unknown";

/// The pin of what a card showed about `workflow_id`'s callers: their ids, sorted (`unknown` when they were).
pub fn callers_pin(workflow_id: &str, callers: Option<&[WorkflowCaller]>) -> IndexMap<String, String> {
    todo!()
}

/// The write's `expect_callers` precondition from a card's pins: the callers it showed, which the daemon re-checks in the same step as
/// the write (409 `CALLERS_CHANGED`). `None` without such a pin, or when the card showed them as unknown (the user approved not
/// knowing).
pub fn expected_callers(pins: Option<&IndexMap<String, String>>, workflow_id: &str) -> Option<Vec<String>> {
    todo!()
}

rt::string_enum! {
    /// What a card does to the workflow whose callers [`caller_parts`] names.
    pub enum CallerVerb { Change = "change", Delete = "delete" }
}

/// What [`caller_parts`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallerParts {
    pub sections: Vec<ApprovalPreviewSection>,
    pub grant: WorkflowGrantFields,
}

/// The card's part for the workflows that run this one: the fields naming each, and the grant fields (`caller_workflow_ids`; unreadable
/// → `ungrantable`).
pub fn caller_parts(callers: Option<&[WorkflowCaller]>, verb: CallerVerb) -> CallerParts {
    todo!()
}

// Secrets: a change to what a workflow does with one is never granted (final review)

/// Whether an edit changes what the workflow does with a secret; then no grant covers it and the user approves every such call
/// (`ungrantable`): an edit that adds or changes a block that reads a secret, or makes one newly reachable (`touched`, the graph diff's
/// set), or changes a block upstream of one that also interpolates other blocks' data (that can retarget it: an HTTP URL built from an
/// earlier block's output). `after`: a [`Workflow`], or a `GraphView` over raw blocks.
pub fn changes_secret_use<G: GraphLike + ?Sized>(after: &G, touched: &IndexSet<String>) -> bool {
    todo!()
}

/// The card's note when [`changes_secret_use`]: why no grant is offered.
pub static SECRET_USE_NOTE: LazyLock<ApprovalPreviewSection> = LazyLock::new(|| ApprovalPreviewSection::Warning {
    level: ApprovalPreviewWarningLevel::Caution,
    text: "This changes a block that reads a workflow secret (or what feeds it): a chat grant never covers such a change, so it asks you every time."
        .into(),
});

/// Whether a chat grant could be offered on this card at all (the executor and the port decide; this only keeps the card's wording
/// true): a full-access chat that is not workflow-owned, a union inside its own project, nothing missing.
pub async fn union_grantable(api: &dyn DaemonApi, union: &WorkflowUnion, caller: &ToolCaller) -> bool {
    todo!()
}

/// The union as the gate judges it: a claim of its `projects` and `pending_projects` alone (`ScopeClaim { writes, ..union_scope(&u) }`).
pub fn union_scope(union: &WorkflowUnion) -> ScopeClaim {
    todo!()
}

/// A workflow's HOME as reads and run control judge it: its existing project (when it still is one), or its temporary project's
/// workspace; a claim of `projects` and `pending_projects` alone. The definition belongs there; the union is what it changes and runs
/// in (Admin).
pub async fn home_scope(api: &dyn DaemonApi, project: Option<&WorkflowProject>) -> ScopeClaim {
    todo!()
}

// Saved prompts a workflow references

/// A saved prompt as a card shows and pins it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferencedPrompt {
    pub id: String,
    pub title: String,
    pub body: String,
    /// `None` = global.
    pub project_path: Option<String>,
    pub sha256: String,
}

/// Prompts by id, in the order asked; `None`: no such prompt.
pub type ReferencedPrompts = IndexMap<String, Option<ReferencedPrompt>>;

/// The current body of every prompt in `ids` (`None`: no such prompt; the block fails at run, and validation says so), each read by id
/// (`GET /api/saved-prompts/:id`): the very lookup the engine renders an agent block's saved prompt with, so a card shows and pins what a
/// run would use, a repository prompt no current checkout lists too. Any refusal but 404 fails the call: a card never calls a prompt
/// missing that it could not read.
pub async fn resolve_saved_prompts(api: &dyn DaemonApi, ids: &[String]) -> Result<ReferencedPrompts> {
    todo!()
}

/// A workflow that references a saved prompt, and the blocks that do.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptWorkflowUse {
    pub workflow_id: String,
    pub name: String,
    pub revision: i64,
    /// `None` when the index's entry holds none this build can read (TS casts it).
    pub project: Option<WorkflowProject>,
    /// The workspace of its own project, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// The agent blocks whose prompt is `{kind: "saved", promptId}`.
    pub nodes: Vec<WorkflowReferenceNode>,
}

/// For `update_saved_prompts` (spec §4.1 "Saved prompts", §7.1 "saved prompt edit"): every workflow whose agent blocks reference
/// `prompt_id`. A non-empty answer makes an agent's update/delete of that prompt Admin `workflows`
/// (`ApprovalPreview::workflow_referenced_prompt`, never grantable); the card names these workflows. From the daemon's reference index
/// (one read). `None` when the answer may be incomplete (a definition this build cannot read) or cannot be read: the caller treats the
/// prompt as used, fail closed.
pub async fn workflows_referencing_prompt(api: &dyn DaemonApi, prompt_id: &str) -> Result<Option<Vec<PromptWorkflowUse>>> {
    todo!()
}

// Pins (§7.2)

const WORKFLOW_PIN: &str = "workflow:";
const PROMPT_PIN: &str = "prompt:";
const MISSING: &str = "missing";

/// The pin's name for a workflow's revision.
pub fn workflow_pin(workflow_id: &str) -> String {
    format!("{WORKFLOW_PIN}{workflow_id}")
}

/// `{ id, revision }` of a workflow, as the pins read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkflowRevision<'a> {
    pub id: &'a str,
    pub revision: i64,
}

impl<'a> From<&'a Workflow> for WorkflowRevision<'a> {
    fn from(workflow: &'a Workflow) -> Self {
        Self { id: &workflow.id, revision: workflow.revision }
    }
}

/// Pins for a preview: the workflow's revision (when it exists), every sub-workflow's revision (or `missing`) the union reached, and
/// every prompt the card showed.
pub fn preview_pins(
    workflow: Option<WorkflowRevision<'_>>,
    prompts: &ReferencedPrompts,
    union: Option<&WorkflowUnion>,
) -> IndexMap<String, String> {
    todo!()
}

/// How a gated call passed: a card the user approved, or this chat's grant (no card). `ctx.approval`'s `outcome`.
pub type PassedBy = CallApprovalOutcome;

/// "after the user approved the card" / "after this chat's grant allowed the call".
pub fn passed_phrase(via: Option<PassedBy>) -> &'static str {
    match via {
        Some(PassedBy::Granted) => "after this chat's grant allowed the call",
        _ => "after the user approved the card",
    }
}

/// [`verify_pins`]'s options.
#[derive(Clone, Copy, Debug, Default)]
pub struct VerifyPinsOptions<'a> {
    /// The definition the caller just read (it saves a read).
    pub current: Option<WorkflowRevision<'a>>,
    pub via: Option<PassedBy>,
    /// A create has no workflow yet: every workflow pin is a sub-workflow.
    pub creating: bool,
}

/// Re-verify a card's pins immediately before the write (§7.2): the workflow's revision, then each shown prompt's body hash. Any
/// mismatch is `PREVIEW_STALE`, nothing written. No pins: nothing to verify.
pub async fn verify_pins(api: &dyn DaemonApi, pins: Option<&IndexMap<String, String>>, opts: VerifyPinsOptions<'_>) -> Result<()> {
    todo!()
}

/// After a run started: the first sub-workflow whose revision the run froze (`sub_workflow_revisions`, the engine's map) differs from
/// the card's pin ("wf-child (revision 2 → 3)"), or `None` when every pinned child is what the run will run (a `missing` pin: not frozen
/// either).
pub fn frozen_child_mismatch(pins: &IndexMap<String, String>, parent_id: &str, frozen: Option<&IndexMap<String, i64>>) -> Option<String> {
    todo!()
}

// Preview sections (§7.1)

/// Each workspace's git account label, by workspace name (best effort: a card still opens without them).
pub async fn git_identities(api: &dyn DaemonApi) -> IndexMap<String, String> {
    todo!()
}

/// [`union_sections`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnionSectionsOptions {
    /// A grant chosen on this card really records the sub-workflows too (grantable update / run / create cards).
    pub children_join_grant: bool,
}

/// The union with each member's git identity (§5.5: a workflow runs with each member project's workspace identity), the caller's own
/// project marked, temp workspaces and missing members named.
pub async fn union_sections(
    api: &dyn DaemonApi,
    union: &WorkflowUnion,
    caller: &ToolCaller,
    opts: UnionSectionsOptions,
) -> Vec<ApprovalPreviewSection> {
    todo!()
}

/// One block, complete (§7.1): code and shell sources in full, an HTTP request whole (secret refs by name; a definition never holds a
/// value), an agent's chain, session, accounts and its prompt in full (a saved prompt's current body, labelled with its title),
/// anything else as its config JSON.
pub fn block_sections(node: &WorkflowNode, prompts: &ReferencedPrompts, workspaces_dir: &str) -> Vec<ApprovalPreviewSection> {
    todo!()
}

/// Every trigger, one line each. Reads `workflow.nodes` only.
pub fn trigger_section(workflow: &Workflow) -> ApprovalPreviewSection {
    todo!()
}

/// Every edge in block names: "HasTickets (true) → FixTickets", `(success)` left implicit. Reads `nodes` and `edges` only.
pub fn connections_of(workflow: &Workflow) -> Vec<String> {
    todo!()
}

/// One edge in block names (`names`: block id → name); a loop edge says so with its settings: "Review (outcome:changes) ↺ Fix (loop: at
/// most 3, same chat)".
pub fn connection_text(names: &IndexMap<&str, &str>, edge: &WorkflowEdge) -> String {
    todo!()
}

/// The validation problems of a card; none, no section.
pub fn problem_sections(problems: &[WorkflowProblem]) -> Vec<ApprovalPreviewSection> {
    todo!()
}

/// The whole definition, complete: settings, triggers, every block (`only`: those in full, the rest named as unchanged), connections.
pub fn definition_sections(
    workflow: &Workflow,
    prompts: &ReferencedPrompts,
    workspaces_dir: &str,
    only: Option<&IndexSet<String>>,
) -> Vec<ApprovalPreviewSection> {
    todo!()
}

/// A workflow's name, project and settings. `title`: `None` is "Workflow".
pub fn workflow_fields(workflow: &Workflow, workspaces_dir: &str, title: Option<&str>) -> ApprovalPreviewSection {
    todo!()
}

// Graph diff (update cards)

/// What [`graph_diff`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GraphDiff {
    /// Block ids added or whose content changed (their full content goes on the card).
    pub touched: IndexSet<String>,
    /// The first is always the `changes` section.
    pub sections: Vec<ApprovalPreviewSection>,
}

/// The graph diff of an edit (§7.1): blocks, connections, settings, project, name, enabled, pinned data.
pub fn graph_diff(before: &Workflow, after: &Workflow, workspaces_dir: &str) -> GraphDiff {
    todo!()
}
