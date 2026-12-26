//! Port of apps/daemon/src/boxes/agent-ssh/go-server.integration.test.ts
//!
//! Agent SSH Phase 2 against the real `orq-agent` (built from apps/box-agent with Go, its built-in SSH server on `ssh` channels) dialling a hub on a
//! loopback port; the "box" is this machine. Plain `ssh -F <conf> orq-<name>` must log in with the chat's key pushed by `ssh.keys` and the host key
//! pinned from hello. Skipped when Go is not installed.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxAgentCapability, BoxSummary};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxHub, BoxRegistry, BoxWaitConnectedOptions, ProjectLocation};
use orq_boxes_lends_1::boxes::agent_ssh::{AgentSsh, AgentSshChats, AgentSshDeps};
use orq_boxes_service_1::boxes::hub::builds::{BoxAgentBuild, BoxAgentBuilds};
use orq_boxes_service_1::boxes::hub::hub::{BoxHubDeps, BoxHubServer, BoxRecordStore, create_box_hub};
use orq_boxes_service_2::boxes::hub::test_helpers::{MemoryRecords, build_test_agent, start_hub_server};
use orq_config_3::config_pkg::{StoredBox, managed_ssh_config_path};
use rt::Result;
use rt::events::Subscription;
use rt::fs::{self, MkdirOptions, WriteFileOptions};
use rt::process::{SIGKILL, SpawnOptions, Stdio, spawn};
use rt::testing::temp_dir;
use std::rc::Rc;

const BOX_ID: &str = "box-ssh-000001";

struct Builds;
#[async_trait(?Send)]
impl BoxAgentBuilds for Builds {
    async fn current(&self) -> Result<Option<String>> {
        Ok(Some("ssh-it-1".into()))
    }
    async fn resolve(&self, _platform: &str) -> Result<Option<BoxAgentBuild>> {
        Ok(None)
    }
}

struct Registry(Rc<MemoryRecords>);
#[async_trait(?Send)]
impl BoxRegistry for Registry {
    fn list(&self) -> Vec<Rc<StoredBox>> {
        self.0.records.borrow().values().cloned().collect()
    }
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>> {
        self.0.get(box_id)
    }
    fn summary(&self, _box_id: &str) -> Option<BoxSummary> {
        None
    }
    fn locate(&self, _path: &str) -> ProjectLocation {
        ProjectLocation::Host
    }
    async fn require_connected(&self, _path: &str) -> Result<Option<Rc<dyn BoxConnection>>> {
        Ok(None)
    }
    fn on_change(&self, _listener: Rc<dyn Fn(&str)>) -> Subscription {
        Subscription::new(|| {})
    }
}

struct Chats;
impl AgentSshChats for Chats {
    fn is_open(&self, _thread_id: &str) -> bool {
        true
    }
    fn project_path(&self, _thread_id: &str) -> Option<String> {
        None
    }
}

/// "Phase 2 with the real orq-agent: ssh -F <conf> orq-<name> runs a command through its built-in server"
#[rt::test]
async fn phase_2_with_the_real_orq_agent_ssh_runs_a_command() {
    let root = temp_dir("orq-agent-ssh-go-");
    let agent_bin = root.join("bin/orq-agent");
    fs::mkdir(&root.join("bin"), MkdirOptions::new()).await.unwrap();
    if !build_test_agent(&agent_bin, "ssh-it-1").await.unwrap() {
        eprintln!("skipped: Go toolchain not installed");
        return;
    }

    let records = MemoryRecords::new();
    records.add(BOX_ID, |record| {
        record.state = "ready".into();
        record.thread_id = Some(Some("t-1".into()));
        record.deadline_at = Some(None);
        record.project = Some(None);
    });
    let mut deps = BoxHubDeps::new(root.path(), records.clone(), Rc::new(|_, _, _| Box::pin(async { Ok(Err("unused".into())) })), Rc::new(Vec::new));
    deps.builds = Some(Rc::new(Builds));
    deps.relay = Some(false);
    let hub: Rc<dyn BoxHubServer> = create_box_hub(deps);
    let server = start_hub_server(hub.clone()).await.unwrap();
    let token_file = root.join("bootstrap-token");
    let token = hub.issue_bootstrap_token(BOX_ID, 10 * 60_000).await.unwrap();
    fs::write_file_with(&token_file, token, WriteFileOptions::new().mode(0o600)).await.unwrap();
    let mut env = rt::process::env();
    env.retain(|name, _| !name.starts_with("ORQ_"));
    // SHELL: the server runs commands with the login shell, and this host's service user may have none.
    for (name, value) in [("ORQ_DAEMON_URL", &*server.url), ("ORQ_BOOTSTRAP_TOKEN_FILE", &token_file), ("ORQ_DATA_DIR", &root.join("agent-data")), ("SHELL", "/bin/sh")] {
        env.insert(name.into(), value.into());
    }
    let agent = spawn(&agent_bin, &["run"], SpawnOptions { env: Some(env), stdio: Stdio::Ignore.into(), ..Default::default() }).unwrap();
    let connection = hub.wait_connected(BOX_ID, BoxWaitConnectedOptions { timeout_ms: Some(120_000), ..Default::default() }).await.unwrap();
    assert!(connection.capabilities().contains(&BoxAgentCapability::SshServer), "this orq-agent build serves ssh channels");

    let home = root.join("home");
    fs::mkdir(&home, MkdirOptions::new()).await.unwrap();
    let mut deps = AgentSshDeps::new(
        root.join("appdir"),
        &*home,
        hub.clone() as Rc<dyn BoxHub>,
        Rc::new(Registry(records)),
        Rc::new(Chats),
        Rc::new(|| Box::pin(async { Ok(false) })),
    );
    deps.helper_program = Some(env!("CARGO_BIN_EXE_ssh_proxy_helper").to_owned());
    let agent_ssh = AgentSsh::new(deps);
    agent_ssh.start().await.unwrap();
    let info = agent_ssh.settled("t-1", BOX_ID).await;
    let alias = format!("orq-{BOX_ID}");
    assert_eq!(info.map(|info| info.alias).as_ref(), Some(&alias));

    let args = ["-F", &managed_ssh_config_path(&home, BOX_ID), "-o", "BatchMode=yes", &alias, "echo hello-$((1+1))"];
    let ssh = spawn("ssh", &args, SpawnOptions { stdio: vec![Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into(), ..Default::default() }).unwrap();
    let (stdout, stderr) = (ssh.stdout(), ssh.stderr());
    let (stdout, stderr) = (rt::spawn(async move { stdout.collect_text().await }), rt::spawn(async move { stderr.collect_text().await }));
    let status = ssh.exited().await.unwrap();
    let (stdout, stderr) = (stdout.await.unwrap(), stderr.await.unwrap());

    agent_ssh.stop().await;
    agent.kill(SIGKILL);
    hub.close().await;
    _ = server.app.close().await;
    assert_eq!((status.code, stdout.as_str()), (Some(0), "hello-2\n"), "{stderr}");
}
