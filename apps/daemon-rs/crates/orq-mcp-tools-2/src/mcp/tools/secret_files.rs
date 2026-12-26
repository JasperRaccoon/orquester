//! Port of apps/daemon/src/mcp/tools/secret-files.ts
//!
//! Catalog family module `secret-files` (spec docs/superpowers/specs/2026-10-19-secret-files-plugin-design.md §8):
//! `secret_files_status` (read; chat and external) and `push_secret_files` (Admin, chat only, never grantable).
//!
//! Both are in-process clients of the daemon's secret-files routes (`secret_files_routes`) through `DaemonApi` only. A vault is
//! `(workspace, repo_key)`: the project's workspace and its `ProjectSummary::repo_key` (the workspace's project listing). Nothing here
//! ever carries a secret VALUE: the routes answer paths, opaque versions, states and key-name compares, and every view below copies
//! only those fields (never a whole route body), so a value a route sent by mistake still stops here.
//!
//! `push_secret_files` pushes from the chat's OWN project only. Its card names the repo, the source clone, each file's
//! added/removed/changed variable names (line counts for non-KEY=VALUE files) and the other clones the push overwrites. The card pins
//! each file's vault version, its compare and the opaque `content_token` of the clone copy it compared; `run` re-reads them and refuses
//! `PREVIEW_STALE` on a change, then pushes exactly the previewed files with the chat's principal (the daemon records the agent's
//! thread) and `expect` = the pinned tokens, so the daemon itself refuses (409 CONTENT_CHANGED, nothing pushed) a copy edited between
//! that re-read and the push.
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use serde::{Deserialize, Serialize};
use std::rc::Rc;

/// A variable name or path as a result or a card shows it, at most.
const MAX_NAME_CHARS: i64 = 200;

rt::string_enum! {
    /// [`CompareView::Missing`]: which copy does not exist.
    pub enum CompareMissingIn { Clone = "clone", Vault = "vault" }
}

/// A compare as a result or card shows it: names and counts only, picked field by field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "format", rename_all = "lowercase", rename_all_fields = "camelCase")]
pub enum CompareView {
    Env {
        added: Vec<String>,
        removed: Vec<String>,
        changed: Vec<String>,
        unchanged: i64,
    },
    /// The counts as the daemon sent them (0 for anything but a finite number).
    Lines {
        lines_added: f64,
        lines_removed: f64,
    },
    Missing {
        missing_in: CompareMissingIn,
    },
}

fn secret_files_status() -> AnyOrquesterTool {
    todo!()
}

fn push_secret_files() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([secret_files_status(), push_secret_files()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn secret_files_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
