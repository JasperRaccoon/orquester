//! Port of apps/daemon/src/mcp/tools/machines.ts
//!
//! Catalog family `machines` (tailnet machines spec 2026-11-22 §4.1.8, §4.8, §5): `list_machines`, the owner's tailnet and paired
//! machines this chat may use, and `wake_machine`, Wake-on-LAN for one of them. Chat-only, advertised only while at least one
//! machine is visible to agents (`session_tools/manifest.rs`).
//!
//! `wake_machine` follows the machine's visibility: a Free-use machine wakes without a card; an Ask-first one only after the owner
//! approves a `machines` spend card (every permission mode, never a grant, like `create_box`'s "Use your machine" card); a Hidden
//! one is unknown (the daemon answers 404 for it exactly as for an id that does not exist). The daemon enforces it too: its wake
//! route wakes only a Free-use machine for an agent (an Ask-first one is 403 `MACHINE_APPROVAL_REQUIRED`), and the approved wake
//! goes through `DaemonApi::machine_wake_approved`, which no HTTP route reaches. The daemon sends an agent's wake only through
//! machines that are not Hidden.
//!
//! The daemon decides what is visible: `GET machine_routes::list` with the chat's agent principal answers only machines that are not
//! Hidden, not the daemon's own host and not switched off for every use, with the SSH alias this chat may use right now. Nothing
//! here filters or knows about Hidden machines.
//!
//! Everything goes through `DaemonApi` (D-1): this module uses types and pure contracts only.
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

const UNATTENDED_WARNING: &str = "This chat runs unattended (an automated workflow, or a turn another agent started). It waits for your answer here; unanswered, it is denied after 30 minutes.";

fn list_machines() -> AnyOrquesterTool {
    todo!()
}

fn wake_machine() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([list_machines(), wake_machine()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn machines_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
