//! Port of apps/daemon/src/mcp/tools/secret-runs.ts
//!
//! Catalog family `secrets` (Secrets management): `list_secrets`, `run_with_secrets`, `get_secret_run`, `cancel_secret_run` —
//! chat-only. Agents use the owner's named secrets without reading them: Orquester runs the command with each secret in its
//! environment, on the Orquester host or one of the owner's paired machines, and answers its output with every value masked.
//!
//! - A command every named secret allows on that target (the owner's allowed commands, Secrets panel) runs without a card: `scope`
//!   finds it allowed (`resolved.tier: "act"`), and the daemon checks it again when it starts the run (the authority:
//!   `secrets/runs.rs`).
//! - Any other command is Admin, family `secrets`: a card in every permission mode that shows the command, the secrets, the machine
//!   and the plain variables; never a grant. "Always allow" on the card (`rememberOption`) adds the exact command to each secret's
//!   allowed commands for that target.
//! - A workflow-owned chat cannot raise the card (`ADMIN_NOT_AVAILABLE`): it runs allowed commands only.
//!
//! Everything goes through `DaemonApi` (D-1): the list route, and the run operations (`secret_run_start` / `secret_run_read` /
//! `secret_run_cancel`, bound to the calling chat's principal).
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

const HOST_NAME: &str = "Orquester host";
/// How long run_with_secrets waits for the run to end by default, in seconds.
const DEFAULT_START_WAIT_SECONDS: i64 = 20;
const MAX_WAIT_SECONDS: i64 = 600;

fn list_secrets() -> AnyOrquesterTool {
    todo!()
}

fn run_with_secrets() -> AnyOrquesterTool {
    todo!()
}

fn get_secret_run() -> AnyOrquesterTool {
    todo!()
}

fn cancel_secret_run() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([list_secrets(), run_with_secrets(), get_secret_run(), cancel_secret_run()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn secret_runs_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
