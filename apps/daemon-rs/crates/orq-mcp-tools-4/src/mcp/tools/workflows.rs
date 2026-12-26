//! Port of apps/daemon/src/mcp/tools/workflows.ts
//!
//! Catalog family module `workflows` (Workflows) (unified MCP design 2026-10-15 §4 rows 26–37, §4.1
//! "Workflows", §7, D-22, D-25). Automated workflows through the MCP
//! (docs/superpowers/specs/2026-09-28-automated-workflows-design.md §8.3).
//!
//! Every tool is an in-process client of the daemon's workflow routes (`workflow_routes`), through DaemonApi only. The waits ride
//! the bus (`workflowRun.*` on the "workflows" channel) with a periodic re-read as the safety net, never a sleep. Every result is
//! bounded below the 60 000-byte cap by the tool itself and says what it cut.
//!
//! For chat callers (the executor's gate, `../gate/policy.rs`): reads (`list_workflows`, `get_workflow`, `get_workflow_runs`, …)
//! claim the workflow's HOME project; every change — create, update (enable/disable included), delete, run, a secret — is Admin and
//! claims the workflow's whole project UNION (`./workflow_preview.rs`), so any member other than the caller's own project makes the
//! card ungrantable. The card's preview is complete (§7.1) and pins the workflow revision and the shown prompt bodies (§7.2): `run`
//! re-verifies them (`PREVIEW_STALE`). `set_workflow_secret` takes no value from a chat caller: the user types it into the card.
//! External callers are full trust (no card); their behaviour is the pre-catalog tools' except where §4/§11 changed it.
use orq_mcp_1::mcp::result::MAX_RESULT_BYTES;
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

/// What a workflow tool plans its result to: the cap less room for `ok()`'s own framing and a few keys added last.
const WORKFLOW_RESULT_BUDGET: i64 = MAX_RESULT_BYTES - 4_000;
/// The shortest a definition's long text is cut to before the whole result is left to `ok()`'s last-resort cut.
const MIN_FIELD_CHARS: i64 = 200;
/// How often a run wait re-reads the run whatever the bus says (the safety net).
const RUN_REREAD_MS: i64 = 10_000;
/// A block output or log window read with get_workflow_runs {runId, nodeId}.
const OUTPUT_WINDOW_BYTES: i64 = 48_000;
/// The longest wait a call may ask for (spec §5.6).
const MAX_WAIT_SECONDS: i64 = 600;

/// Every Admin tool's chat note (spec §7.2). Short: the chat's instruction block already says to batch related changes and not to retry
/// a denial.
const ADMIN_NOTE: &str = "Needs the user's approval.";
/// create/update: a dry run is a read (no card).
const ADMIN_DRY_RUN_NOTE: &str = "Needs the user's approval, except with dryRun.";

const TRUNCATION_NOTE: &str = "Texts listed in truncatedFields were cut to fit the result (they end in \"… [truncated]\"). get_workflow {workflowId, node} shows one block with more room. Never send a cut text back: update_node's set.config replaces only the top-level config keys you send.";
/// Earlier passes kept on a run (spec 2026-11-10 §7.2), newest last; their outputs are not repeated.
const MAX_PASSES_SHOWN: usize = 10;
const OUTPUT_NOTE: &str = "Outputs marked outputTruncated are cut (outputText is the head of their JSON): read one whole with get_workflow_runs {runId, nodeId}.";
const INPUTS_NOTE: &str = "run_workflow's input must be an object of these inputs: required ones present, the rest optional (a default fills an absent one), no other keys.";
const PREVIEW_TRUNCATION_NOTE: &str = "Results listed in truncatedFields were cut to fit (they end in \"… [truncated]\"); preview fewer templates, or a narrower path, to see more.";
/// The card's masked field: the one place a chat caller's secret value comes from (D-11).
const SECRET_FIELD: &str = "value";

fn list_block_types() -> AnyOrquesterTool {
    todo!()
}

fn list_workflows() -> AnyOrquesterTool {
    todo!()
}

fn get_workflow() -> AnyOrquesterTool {
    todo!()
}

fn create_workflow() -> AnyOrquesterTool {
    todo!()
}

fn update_workflow() -> AnyOrquesterTool {
    todo!()
}

fn delete_workflow() -> AnyOrquesterTool {
    todo!()
}

fn preview_expression() -> AnyOrquesterTool {
    todo!()
}

fn run_workflow() -> AnyOrquesterTool {
    todo!()
}

fn get_workflow_runs() -> AnyOrquesterTool {
    todo!()
}

fn cancel_run() -> AnyOrquesterTool {
    todo!()
}

fn decide_gate() -> AnyOrquesterTool {
    todo!()
}

fn list_gates() -> AnyOrquesterTool {
    todo!()
}

fn list_secrets() -> AnyOrquesterTool {
    todo!()
}

fn set_secret() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([
        list_block_types(),
        list_workflows(),
        get_workflow(),
        create_workflow(),
        update_workflow(),
        delete_workflow(),
        preview_expression(),
        run_workflow(),
        get_workflow_runs(),
        cancel_run(),
        decide_gate(),
        list_gates(),
        list_secrets(),
        set_secret(),
    ]);
}

/// This family in the catalog (`catalog/mod.rs`), in spec §4 order: every call returns the same tools.
pub fn workflows_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
