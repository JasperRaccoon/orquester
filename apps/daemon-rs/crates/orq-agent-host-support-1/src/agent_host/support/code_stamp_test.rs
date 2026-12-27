//! Port of apps/daemon/src/agent-host/support/code-stamp.test.ts
use super::*;
use rt::fs::FileTime;
use rt::testing::{TempDir, temp_dir};

const ENTRY: &str = "apps/daemon/src/agent-host/main.ts";

/// A miniature checkout: the host entry importing a sibling, a module outside `agent-host/`, a workspace package through its
/// `exports`, an npm package and a `node:` builtin, and files nothing imports.
const CHECKOUT: [(&str, &str); 17] = [
    ("pnpm-workspace.yaml", "packages:\n  - \"apps/*\"\n  - \"packages/*\"\n"),
    ("pnpm-lock.yaml", "lockfileVersion: '9.0'\n"),
    ("apps/daemon/package.json", r#"{"name":"@orquester/daemon"}"#),
    (
        ENTRY,
        r#"import { join } from "node:path";
import { helper } from "./support/helper.ts";
import type { Thread } from "@orquester/api/agent-chat";
import { z } from "zod";
export { boxes } from "../boxes/relay.ts";
export const main = helper;"#,
    ),
    ("apps/daemon/src/agent-host/support/helper.ts", "import \"../side-effect.ts\";\nexport const helper = 1;\n"),
    ("apps/daemon/src/agent-host/side-effect.ts", "export {};\n"),
    ("apps/daemon/src/boxes/relay.ts", "export const boxes = await import(\"./lazy.ts\");\n"),
    ("apps/daemon/src/boxes/lazy.ts", "export const lazy = 1;\n"),
    // Not reached: the daemon's own code, a UI package, a test beside the host.
    ("apps/daemon/src/index.ts", "import \"./agent-host/main.ts\";\n"),
    ("apps/daemon/src/agent-host/main.test.ts", "import \"./main.ts\";\n"),
    ("packages/api/package.json", r#"{"name":"@orquester/api","exports":{".":"./src/index.ts","./agent-chat":"./src/agent-chat/index.ts"}}"#),
    ("packages/api/src/agent-chat/index.ts", "export * from \"./thread.ts\";\n"),
    ("packages/api/src/agent-chat/thread.ts", "export interface Thread { id: string }\n"),
    ("packages/api/src/index.ts", "export const unrelated = 1;\n"),
    ("packages/ui/package.json", r#"{"name":"@orquester/ui","exports":{".":"./src/index.ts"}}"#),
    ("packages/ui/src/index.ts", "export const ui = 1;\n"),
    ("README.md", "readme\n"),
];

fn checkout() -> TempDir {
    let root = temp_dir("code-stamp-");
    for (path, content) in CHECKOUT {
        root.write(path, content);
    }
    root
}

/// Rewrite a file and move its mtime, so the per-process cache cannot hide the change.
fn rewrite(root: &TempDir, path: &str, content: &str) {
    let file = root.write(path, content);
    let later = FileTime::date(rt::time::now_ms() + 60_000);
    fs::utimes(&file, later, later).unwrap();
}

fn stamp_with(root: &TempDir, node_major: i64) -> Option<String> {
    compute_code_stamp(&CodeStampInput { entry: Some(root.join(ENTRY)), node_major: Some(node_major) })
}
fn stamp_of(root: &TempDir) -> Option<String> {
    stamp_with(root, 24)
}

/// "is deterministic: the same code gives the same stamp, run after run and checkout after checkout"
#[test]
fn is_deterministic_run_after_run_and_checkout_after_checkout() {
    let (first, second) = (checkout(), checkout());
    let stamp = stamp_of(&first);
    assert!(stamp.as_ref().is_some_and(|stamp| !stamp.is_empty()));
    assert_eq!(stamp_of(&first), stamp);
    assert_eq!(stamp_of(&second), stamp, "only paths relative to the checkout count");
}

/// "does not move for a change outside the host's import graph"
#[test]
fn does_not_move_for_a_change_outside_the_import_graph() {
    let root = checkout();
    let before = stamp_of(&root);
    rewrite(&root, "apps/daemon/src/index.ts", "import \"./agent-host/main.ts\";\nexport const daemonOnly = 2;\n");
    rewrite(&root, "apps/daemon/src/agent-host/main.test.ts", "// a test edit\n");
    rewrite(&root, "packages/ui/src/index.ts", "export const ui = 2;\n");
    rewrite(&root, "packages/api/src/index.ts", "export const unrelated = 2;\n");
    root.write("README.md", "docs\n");
    assert_eq!(stamp_of(&root), before);
}

fn assert_moves_with(path: &str) {
    let root = checkout();
    let before = stamp_of(&root);
    let content = CHECKOUT.iter().find(|(name, _)| *name == path).unwrap().1;
    rewrite(&root, path, &format!("{content}\n// changed\n"));
    let after = stamp_of(&root);
    assert_ne!(after, None);
    assert_ne!(after, before);
}

/// "moves when the entry changes"
#[test]
fn moves_when_the_entry_changes() {
    assert_moves_with(ENTRY);
}
/// "moves when a relative import changes"
#[test]
fn moves_when_a_relative_import_changes() {
    assert_moves_with("apps/daemon/src/agent-host/support/helper.ts");
}
/// "moves when a side-effect import changes"
#[test]
fn moves_when_a_side_effect_import_changes() {
    assert_moves_with("apps/daemon/src/agent-host/side-effect.ts");
}
/// "moves when a module outside agent-host/ it imports changes"
#[test]
fn moves_when_a_module_outside_agent_host_changes() {
    assert_moves_with("apps/daemon/src/boxes/relay.ts");
}
/// "moves when a literal dynamic import outside agent-host/ changes"
#[test]
fn moves_when_a_literal_dynamic_import_changes() {
    assert_moves_with("apps/daemon/src/boxes/lazy.ts");
}
/// "moves when a workspace package reached through its exports changes"
#[test]
fn moves_when_a_workspace_package_reached_through_its_exports_changes() {
    assert_moves_with("packages/api/src/agent-chat/thread.ts");
}

/// "moves when the lockfile changes (third-party versions) and with the Node major"
#[test]
fn moves_with_the_lockfile_and_the_node_major() {
    let root = checkout();
    let before = stamp_of(&root);
    assert_ne!(stamp_with(&root, 22), before);
    rewrite(&root, "pnpm-lock.yaml", "lockfileVersion: '9.0'\n# zod bumped\n");
    assert_ne!(stamp_of(&root), before);
}

/// "follows a new import after its graph was cached"
#[test]
fn follows_a_new_import_after_its_graph_was_cached() {
    let root = checkout();
    stamp_of(&root);
    let helper = "import \"../side-effect.ts\";\nimport \"@orquester/api\";\nexport const helper = 1;\n";
    rewrite(&root, "apps/daemon/src/agent-host/support/helper.ts", helper);
    let imported = stamp_of(&root);
    rewrite(&root, "packages/api/src/index.ts", "export const unrelated = 2;\n");
    assert_ne!(stamp_of(&root), imported);
}

/// "is null without an entry or a workspace, and never throws"
#[test]
fn is_none_without_an_entry_or_a_workspace() {
    let root = checkout();
    assert_eq!(compute_code_stamp(&CodeStampInput { entry: Some(root.join("apps/missing.ts")), node_major: None }), None);
    fs::unlink(&root.join("pnpm-workspace.yaml")).unwrap();
    assert_eq!(stamp_of(&root), None);
}

/// Not in the TS file: a target the cache resolved to is gone, so the graph is walked again from the disk.
#[test]
fn a_removed_import_is_resolved_again() {
    let root = checkout();
    let before = stamp_of(&root);
    fs::unlink(&root.join("apps/daemon/src/boxes/lazy.ts")).unwrap();
    let after = stamp_of(&root);
    assert_ne!(after, None);
    assert_ne!(after, before);
}

/// "stamps this checkout's agent host" (here: the running executable)
#[test]
fn stamps_the_running_agent_host() {
    let stamp = read_code_stamp();
    assert_eq!(stamp, Some(crypto::sha256_hex(fs::read_file(&rt::process::exec_path()).unwrap())));
    assert_eq!(read_code_stamp(), stamp);
}
