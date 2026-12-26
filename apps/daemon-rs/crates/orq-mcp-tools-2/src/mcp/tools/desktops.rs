//! Port of apps/daemon/src/mcp/tools/desktops.ts
//!
//! Catalog family module `desktops` (`get_desktops`, `control_desktop`, `desktop_action`): unified MCP design 2026-10-15 §4 rows
//! 40–41, §4.1 (ruling S4); `desktop_action`: desktop agents spec 2026-11-10 §2.5. Both audiences, toolset `desktops`.
//!
//! A desktop is a virtual X display on the daemon's host that GUI apps run in, shown to the user as a tab
//! (docs/superpowers/specs/2026-09-30-desktop-tab-design.md §7.4). Every call is an in-process client of the daemon's desktop routes
//! (`desktop_routes`) through `DaemonApi` only, so a desktop an agent opens appears in every client as the GUI's own would
//! (`desktop.created`).
//!
//! Chat tiers: `open` and `launch_app` start processes on the host: Admin (`desktops`), with a card naming the command, the working
//! directory and every env value in full (`desktop_preview.rs`); `stop_app`, `close_window` and `close` only stop things: Act. A
//! desktop's project is its target (§5.2); a chat caller's `cwd` must lie inside a project (ruling S6). `desktop_action` (screen,
//! pointer, keys, clipboard) raises no card: Read for screenshot / wait / clipboard_get, Act otherwise.
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

/// What an app's log returns at most: its tail, well under `ok()`'s 60 000-byte cap once JSON-escaped.
const LOG_RESULT_BYTES: i64 = 50_000;
/// The most of the daemon's install hint an error quotes.
const MAX_HINT_CHARS: i64 = 500;
/// The chat row's summary cap (`DesktopToolReference::summary`, one line), in code points.
const REF_SUMMARY_MAX: usize = 200;

const NOT_FOUND_HINT: &str = " get_desktops shows the desktops with their apps and windows.";

/// Box errors of a project whose VM cannot be asked right now (`boxes/remote/fs/errors.rs`).
const VM_AWAY_CODES: &[&str] = &["BOX_NOT_READY", "BOX_DESTROYED", "DESKTOP_BOX_UNREACHABLE"];

fn get_desktops() -> AnyOrquesterTool {
    todo!()
}

fn control_desktop() -> AnyOrquesterTool {
    todo!()
}

fn desktop_action() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([get_desktops(), control_desktop(), desktop_action()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn desktops_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
