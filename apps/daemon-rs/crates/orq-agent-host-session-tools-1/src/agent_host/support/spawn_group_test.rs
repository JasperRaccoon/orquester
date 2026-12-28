//! Port of apps/daemon/src/agent-host/support/spawn-group.test.ts
//!
//! E20: a provider CLI starts MCP servers of its own. Signalling only the direct child leaves them running, reparented to init:
//! one orphaned server per chat session, for the life of the box.
use super::*;

/// A "provider" that spawns its own long-lived server and prints its pid: the shape of a CLI bringing up an MCP server.
const PARENT_SCRIPT: &str = r#"
const { spawn } = require("node:child_process");
const child = spawn(process.execPath, ["-e", `
  process.stdout.write("ready");
  setInterval(() => {}, 1000);
`], { stdio: ["ignore", "pipe", "ignore"] });
child.stdout.once("data", () => process.stdout.write(String(child.pid) + "\n"));
process.on("SIGTERM", () => {
  if (child.exitCode !== null || child.signalCode !== null) process.exit(0);
  child.once("exit", () => process.exit(0));
});
setInterval(() => {}, 1000);
"#;

struct Stop(i64);
impl Drop for Stop {
    fn drop(&mut self) {
        // Already gone, when all is well.
        let _ = process::kill(self.0, SIGKILL);
    }
}

/// a grandchild dies with the provider child
#[rt::test]
async fn a_grandchild_dies_with_the_provider_child() {
    let child = spawn_provider_child(SpawnProviderChildOptions {
        command: process::node_path(),
        args: vec!["-e".into(), PARENT_SCRIPT.into()],
        env: Env::from([("PATH".into(), process::env_var("PATH").unwrap_or_else(|| "/usr/bin".into()))]),
        cwd: process::cwd().unwrap(),
        // Far more than two loaded processes need to exit: only a signal the group did not get reaches escalation.
        kill_grace_ms: Some(60_000),
    })
    .unwrap();

    let lines = rt::readline::create_interface(&child.stdout);
    let announced = lines.lines().next().await.unwrap().unwrap();
    lines.close();
    let grandchild: i64 = announced.parse().unwrap();
    assert!(grandchild > 0);
    let _stop = Stop(grandchild);
    assert!(process::kill(grandchild, 0).is_ok(), "the grandchild is up before the kill");

    // The parent exits only after its child has exited; parent-only signals reach escalation.
    assert_eq!(child.kill().await, ChildExitReason::Exit { code: 0 });
}
