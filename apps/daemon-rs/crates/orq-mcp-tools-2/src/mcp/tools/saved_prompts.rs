//! Port of apps/daemon/src/mcp/tools/saved-prompts.ts
//!
//! Catalog family module `saved-prompts` (`list_saved_prompts`, `update_saved_prompts`): unified MCP design 2026-10-15 §4 rows 24–25,
//! §4.1 "Saved prompts" (D-16). Both audiences.
//!
//! Tiers of `update_saved_prompts` (chat callers; external callers are full trust):
//! - create: Act; the daemon stamps `createdBy: agent` from the call's principal;
//! - update / delete of an agent-created prompt no workflow references: Act;
//! - of a prompt no agent created (the user's): Admin, family `saved-prompts`;
//! - of any prompt a workflow's agent block references (the daemon's workflow reference index, `workflows_referencing_prompt`): Admin,
//!   family `workflows`; the card names those workflows and shows the change, because a referenced prompt is live workflow code; never
//!   grantable. When the index cannot tell (a definition this build cannot read), the prompt counts as used: fail closed.
//!
//! The prompt's kind is read in `scope`, which resolves the call's tier and family on the claim (`ScopeClaim::resolved`); `approval`
//! reads it again and pins what it showed; `run` re-reads it before writing: a prompt that became referenced meanwhile is refused
//! (`PERMISSION_DENIED`, call again), and one whose claimed project changed, or that changed after its card, is `PREVIEW_STALE`.
//! Pinning is external-only, and the daemon refuses pinning an agent-created prompt from anyone but the user.
//!
//! Which project a prompt belongs to, for the gate: the project of its stored `project_path`, the checkout that first saved it,
//! validated by the daemon when the prompt was created (a create stamps the project it is made in: by default the chat's own). NEVER
//! its repository key: the key comes from the checkout's Git origin, which an agent can rewrite. The daemon still shares a project
//! prompt with every checkout of its repository (the right rail lists it there), but that sharing never widens what the gate treats as
//! the caller's own: a sibling checkout's prompt is that sibling's (same workspace, or another), classified as §5.2 says (S13). A
//! prompt whose first checkout is no project any more cannot be classified: `unknown_projects`, a boundary card naming it in every
//! mode, never grantable. `list_saved_prompts` shows a shared prompt only as that first checkout's prompts would be shown; one from
//! another workspace reaches a chat below Full access only as a count.
//!
//! Every read before an approval (scope, the card) is read-only: `?readOnly=1` lists upgrade no stored record.
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

const ROUTE: &str = "/api/saved-prompts";
/// The longest-common-subsequence table is used while it stays small; past it, the changed middle is one block.
const LCS_MAX_CELLS: usize = 4_000_000;
/// Lines of context around a hunk.
const CONTEXT: usize = 3;

fn list_saved_prompts() -> AnyOrquesterTool {
    todo!()
}

fn update_saved_prompts() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([list_saved_prompts(), update_saved_prompts()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn saved_prompts_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
