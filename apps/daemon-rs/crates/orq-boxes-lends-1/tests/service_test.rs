//! Port of apps/daemon/src/boxes/agent-ssh/service.test.ts
//!
//! An integration test, for Cargo builds the ProxyCommand helper's binary only for those.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxAgentCapability, BoxForwardSpec, BoxSummary};
use orq_boxes_1::boxes::contracts::{
    BoxChannelHandler, BoxConnection, BoxForwardOutcome, BoxHub, BoxRawRequestHandler, BoxRegistry, BoxSetForwardsOptions, BoxWaitConnectedOptions,
    ProjectLocation,
};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_lends_1::boxes::agent_ssh::{AgentSsh, AgentSshAliasInfo, AgentSshChats, AgentSshDeps, SSH_PROXY_HELPER_COMMAND};
use orq_boxes_service_2::machines::ports::MachineSshAccessEntry;
use orq_boxes_temporary_1::boxes::temporary::project_forwards::{ProjectBoxForward, ProjectBoxForwardOpener, ProjectBoxForwardOptions, ProjectBoxUpstream};
use orq_config_3::config_pkg::{
    SSH_CONFIG_INCLUDE_LINE, StoredBox, StoredBoxProject, agent_chat_thread_ssh_dir, managed_ssh_config_path, managed_ssh_known_hosts_path,
    ssh_proxy_socket_path,
};
use rt::events::{Emitter, Subscription};
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions};
use rt::net::{ConnectOptions, Server, ServerOptions, connect, create_server};
use rt::process::{SpawnOptions, Stdio, spawn};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Error, Promise, Result, re};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

const HOST_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHostKeyOfTheBuiltInServer0000000000000000";
const HELPER: &str = env!("CARGO_BIN_EXE_ssh_proxy_helper");

fn record(id: &str) -> StoredBox {
    StoredBox {
        id: id.into(),
        purpose: "temporary".into(),
        kind: "linux".into(),
        provider: "hetzner".into(),
        name: format!("orq-{id}"),
        state: "ready".into(),
        thread_id: Some(Some("t-1".into())),
        deadline_at: Some(None),
        project: Some(None),
        ..Default::default()
    }
}

#[derive(Default)]
struct Registry {
    records: RefCell<IndexMap<String, Rc<StoredBox>>>,
    changes: Emitter<String>,
}
impl Registry {
    fn set(&self, record: StoredBox) {
        let id = record.id.clone();
        self.records.borrow_mut().insert(id.clone(), Rc::new(record));
        self.changes.emit(&id);
    }
}
#[async_trait(?Send)]
impl BoxRegistry for Registry {
    fn list(&self) -> Vec<Rc<StoredBox>> {
        self.records.borrow().values().cloned().collect()
    }
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>> {
        self.records.borrow().get(box_id).cloned()
    }
    fn summary(&self, _box_id: &str) -> Option<BoxSummary> {
        unreachable!("agent SSH asks for no summary")
    }
    fn locate(&self, path: &str) -> ProjectLocation {
        let at = |record: &&Rc<StoredBox>| record.purpose == "project" && record.project.iter().flatten().any(|project| project.path == path);
        match self.records.borrow().values().find(at) {
            Some(record) => ProjectLocation::Box { box_id: record.id.clone(), record: record.clone(), connection: None },
            None => ProjectLocation::Host,
        }
    }
    async fn require_connected(&self, _path: &str) -> Result<Option<Rc<dyn BoxConnection>>> {
        unreachable!("agent SSH takes its connections from the hub")
    }
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        self.changes.on(move |box_id| listener(box_id))
    }
}

#[derive(Default)]
struct Hub {
    connections: RefCell<IndexMap<String, Rc<LocalBoxConnection>>>,
    changes: Emitter<(String, bool)>,
}
impl Hub {
    fn add(&self, connection: &Rc<LocalBoxConnection>) {
        self.connections.borrow_mut().insert(connection.box_id().to_owned(), connection.clone());
    }
    fn set_connected(&self, box_id: &str, connected: bool) {
        self.connections.borrow()[box_id].set_connected(connected);
        self.changes.emit(&(box_id.to_owned(), connected));
    }
}
#[async_trait(?Send)]
impl BoxHub for Hub {
    fn get(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        Some(self.connections.borrow().get(box_id)?.clone())
    }
    async fn wait_connected(&self, _: &str, _: BoxWaitConnectedOptions) -> Result<Rc<dyn BoxConnection>> {
        unreachable!()
    }
    async fn issue_bootstrap_token(&self, _: &str, _: i64) -> Result<String> {
        unreachable!()
    }
    async fn revoke(&self, _: &str) -> Result<()> {
        unreachable!()
    }
    async fn set_forwards(&self, _: &str, _: Vec<BoxForwardSpec>, _: BoxSetForwardsOptions) -> Result<Vec<BoxForwardOutcome>> {
        unreachable!()
    }
    fn handle_raw(&self, _: &str, _: BoxRawRequestHandler) {
        unreachable!()
    }
    fn handle_channel(&self, _: orq_api_5::api_pkg::BoxChannelKind, _: BoxChannelHandler) {
        unreachable!()
    }
    fn on_connection_change(&self, listener: Rc<dyn Fn(&str, bool)>) -> Subscription {
        self.changes.on(move |(box_id, connected)| listener(box_id, *connected))
    }
}

#[derive(Default)]
struct Chats {
    open: RefCell<HashSet<&'static str>>,
    project_path: Option<&'static str>,
}
impl Chats {
    fn of(open: &[&'static str]) -> Rc<Self> {
        Rc::new(Self { open: RefCell::new(open.iter().copied().collect()), project_path: None })
    }
}
impl AgentSshChats for Chats {
    fn is_open(&self, thread_id: &str) -> bool {
        self.open.borrow().contains(thread_id)
    }
    fn project_path(&self, _thread_id: &str) -> Option<String> {
        self.project_path.map(str::to_owned)
    }
}

/// A server that sends back what it is sent: its port.
async fn echo_server() -> u16 {
    let server = create_server(ServerOptions { allow_half_open: true, ..Default::default() }, |socket| {
        socket.pipe(socket.as_duplex());
    });
    server.listen((0, "127.0.0.1")).await.unwrap();
    server.port()
}

#[derive(Debug, PartialEq)]
struct Run {
    code: Option<i64>,
    stdout: String,
    stderr: String,
}
fn ok(stdout: &str) -> Run {
    Run { code: Some(0), stdout: stdout.into(), stderr: String::new() }
}

async fn run(command: &str, args: &[&str], input: &str) -> Run {
    let child = spawn(command, args, SpawnOptions { stdio: Stdio::Pipe.into(), ..Default::default() }).unwrap();
    let (stdout, stderr) = (rt::spawn(collect(child.stdout())), rt::spawn(collect(child.stderr())));
    child.stdin().on_error(|_| {});
    child.stdin().end_with(input);
    let status = child.exited().await.unwrap();
    Run { code: status.code, stdout: stdout.await, stderr: stderr.await }
}
async fn collect(output: rt::stream::Readable) -> String {
    output.collect_text().await.unwrap()
}

async fn read(path: &str) -> String {
    fs::read_file_to_string(path).await.unwrap()
}
async fn mode(path: &str) -> i64 {
    fs::stat(path).await.unwrap().mode & 0o777
}

/// What ssh would run: the config's ProxyCommand, through `/bin/sh -c` with ssh's `%%` unescaped.
async fn through_proxy_command(conf_path: &str, input: &str) -> Run {
    let conf = read(conf_path).await;
    let command = conf.lines().find_map(|line| line.trim_start().strip_prefix("ProxyCommand ")).expect("the config has a ProxyCommand");
    run("/bin/sh", &["-c", &format!("exec {}", command.replace("%%", "%"))], input).await
}

struct World {
    dir: TempDir,
    base_dir: String,
    home: String,
    registry: Rc<Registry>,
    hub: Rc<Hub>,
    chats: Rc<Chats>,
    agent_ssh: Rc<AgentSsh>,
}
fn agent_ssh(base_dir: &str, home: &str, hub: &Rc<Hub>, registry: &Rc<Registry>, chats: &Rc<Chats>, change: impl FnOnce(&mut AgentSshDeps)) -> Rc<AgentSsh> {
    let mut deps = AgentSshDeps::new(base_dir, home, hub.clone(), registry.clone(), chats.clone(), Rc::new(|| Box::pin(async { Ok(false) })));
    deps.helper_program = Some(HELPER.to_owned());
    change(&mut deps);
    AgentSsh::new(deps)
}
async fn setup() -> World {
    setup_with(Chats::of(&["t-1", "t-2"]), None).await
}
async fn setup_with(chats: Rc<Chats>, project_forwards: Option<Rc<dyn ProjectBoxForwardOpener>>) -> World {
    let dir = temp_dir("orq-agent-ssh-");
    let (base_dir, home) = (dir.join("appdir"), dir.join("home"));
    fs::mkdir(&home, MkdirOptions::RECURSIVE).await.unwrap();
    let (registry, hub) = (Rc::<Registry>::default(), Rc::<Hub>::default());
    let agent_ssh = agent_ssh(&base_dir, &home, &hub, &registry, &chats, |deps| {
        deps.project_forwards = project_forwards;
        deps.sshd_host_key_files = Some(vec![dir.join("sshd/ssh_host_ed25519_key.pub")]);
    });
    World { base_dir, home, registry, hub, chats, agent_ssh, dir }
}

fn built_in_server_box(box_id: &str, dir: &str, port: u16) -> Rc<LocalBoxConnection> {
    local_box_connection(LocalBoxConnectionOptions {
        box_id: Some(box_id.into()),
        sys: BoxSysInfoOverrides { home: Some(format!("{dir}/{box_id}-home")), user: Some("worker".into()), ..Default::default() },
        capabilities: Some(vec![BoxAgentCapability::SshServer]),
        ssh_host_key: Some(format!("{HOST_KEY} orq-agent")),
        ssh_server_port: Some(port),
        ..Default::default()
    })
}
fn plain_box(box_id: &str, home: &str) -> Rc<LocalBoxConnection> {
    local_box_connection(LocalBoxConnectionOptions {
        box_id: Some(box_id.into()),
        sys: BoxSysInfoOverrides { home: Some(home.into()), ..Default::default() },
        ..Default::default()
    })
}

/// The comments of the last key set pushed.
fn keys_pushed(connection: &LocalBoxConnection) -> Option<Vec<String>> {
    let calls = connection.calls.borrow();
    let keys = calls.iter().rfind(|call| call.method == "ssh.keys")?.params["keys"].as_array()?.clone();
    Some(keys.iter().map(|key| key["comment"].as_str().unwrap_or_default().to_owned()).collect())
}

/// "Phase 2: a chat's ready box gets an alias whose ProxyCommand reaches orq-agent's server; destroying the box revokes it"
#[rt::test]
async fn phase_2_a_ready_box_gets_an_alias_and_destroying_it_revokes_it() {
    let port = echo_server().await;
    let World { dir, base_dir, home, registry, hub, agent_ssh, .. } = setup().await;
    let connection = built_in_server_box("b1", dir.path(), port);
    hub.add(&connection);
    registry.set(record("b1"));
    agent_ssh.start().await.unwrap();

    let info = agent_ssh.settled("t-1", "b1").await;
    let conf = managed_ssh_config_path(&home, "b1");
    assert_eq!(info, Some(AgentSshAliasInfo { alias: "orq-b1".into(), command: format!("ssh -F {conf} orq-b1") }));
    // Only this chat's key, tagged; the host key from hello pinned under the alias; nothing written in the box.
    assert_eq!(keys_pushed(&connection), Some(vec!["orquester chat=t-1 box=b1".to_owned()]));
    assert_eq!(read(&managed_ssh_known_hosts_path(&home)).await, format!("orq-b1 {HOST_KEY}\n"));
    assert!(!fs::exists(&dir.join("b1-home/.ssh")).await);
    let ssh_dir = agent_chat_thread_ssh_dir(&base_dir, "t-1");
    let key_path = format!("{ssh_dir}/orq-b1");
    assert_eq!(mode(&key_path).await, 0o600);
    assert_eq!(mode(&ssh_dir).await, 0o700);
    assert!(read(&conf).await.contains("\n  HostKeyAlias orq-b1\n  StrictHostKeyChecking yes\n"));

    assert_eq!(through_proxy_command(&conf, "SSH-2.0-test\r\n").await, ok("SSH-2.0-test\r\n"));

    registry.set(StoredBox { state: "destroyed".into(), ..record("b1") });
    assert_eq!(agent_ssh.settled("t-1", "b1").await, None);
    assert!(!fs::exists(&conf).await);
    assert!(!fs::exists(&key_path).await);
    assert_eq!(read(&managed_ssh_known_hosts_path(&home)).await, "");
    assert_eq!(keys_pushed(&connection), Some(vec![]));
    let refused = run(HELPER, &[SSH_PROXY_HELPER_COMMAND, &ssh_proxy_socket_path(&base_dir), "orq-b1", "t-1"], "").await;
    assert_eq!(refused.code, Some(255));
    assert!(refused.stderr.starts_with("orq-b1: orq-b1 is not a live Orquester alias"), "{}", refused.stderr);
    agent_ssh.stop().await;
}

/// "the proxy serves a chat only its own alias, and every chat a live machine-level alias until the registry drops it"
#[rt::test]
async fn the_proxy_serves_a_chat_only_its_own_alias() {
    let port = echo_server().await;
    let World { dir, base_dir, home, registry, hub, agent_ssh, .. } = setup().await;
    let connection = built_in_server_box("b1", dir.path(), port);
    hub.add(&connection);
    hub.add(&built_in_server_box("m1", dir.path(), port));
    registry.set(record("b1"));
    registry.set(StoredBox { purpose: "machine".into(), provider: "byo".into(), machine_name: Some("Jasper".into()), thread_id: Some(None), ..record("m1") });
    agent_ssh.start().await.unwrap();
    agent_ssh.sync_machines(vec![MachineSshAccessEntry { machine_id: "ts:jasper".into(), box_id: "m1".into(), alias: "jasper".into() }]).await;
    agent_ssh.settled("t-1", "b1").await;
    let socket = ssh_proxy_socket_path(&base_dir);
    let helper = async |alias: &str, thread_id: Option<&str>| {
        let mut args = vec![SSH_PROXY_HELPER_COMMAND, &socket, alias];
        args.extend(thread_id);
        run(HELPER, &args, "hello").await
    };

    assert_eq!(helper("orq-b1", Some("t-1")).await, ok("hello"));
    let other = helper("orq-b1", Some("t-2")).await;
    assert_eq!(other.code, Some(255));
    assert!(other.stderr.contains("belongs to another chat"), "{}", other.stderr);
    assert_eq!(helper("orq-jasper", None).await, ok("hello"));
    let command = format!("ssh -F {} orq-jasper", managed_ssh_config_path(&home, "jasper"));
    assert_eq!(agent_ssh.machine_alias_for("m1", None), Some(AgentSshAliasInfo { alias: "orq-jasper".into(), command }));

    agent_ssh.sync_machines(vec![]).await;
    assert_eq!(agent_ssh.machine_alias_for("m1", None), None);
    let revoked = helper("orq-jasper", None).await;
    assert_eq!(revoked.code, Some(255));
    assert!(revoked.stderr.contains("not a live Orquester alias"), "{}", revoked.stderr);
    hub.set_connected("b1", false);
    let offline = helper("orq-b1", Some("t-1")).await;
    assert_eq!(offline.code, Some(255));
    assert!(offline.stderr.contains("offline"), "{}", offline.stderr);
    agent_ssh.stop().await;
}

/// "Phase 1: a lent machine's authorized_keys gets one tagged line beside the owner's; handing it back removes exactly that line"
#[rt::test]
async fn phase_1_a_lent_machine_gets_one_tagged_line_until_it_is_handed_back() {
    let World { dir, home, registry, hub, agent_ssh, .. } = setup().await;
    dir.write("sshd/ssh_host_ed25519_key.pub", &format!("{HOST_KEY} root@jasper\n"));
    let machine_home = dir.join("jasper-home");
    fs::mkdir(&format!("{machine_home}/.ssh"), MkdirOptions::new().recursive(true).mode(0o700)).await.unwrap();
    let owners = "# the owner's keys\nssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOwnersLaptopKey000000000000000000000000 me@laptop\n";
    let authorized = format!("{machine_home}/.ssh/authorized_keys");
    fs::write_file_with(&authorized, owners, WriteFileOptions::new().mode(0o600)).await.unwrap();
    hub.add(&plain_box("m1", &machine_home));
    let deadline = rt::time::now_ms() + 2 * 3_600_000;
    let lent = StoredBox { provider: "byo".into(), machine_name: Some("Jasper PC".into()), deadline_at: Some(Some(rt::date::iso(deadline))), ..record("m1") };
    registry.set(lent.clone());
    agent_ssh.start().await.unwrap();

    let info = agent_ssh.settled("t-1", "m1").await;
    assert_eq!(info.map(|info| info.alias).as_deref(), Some("orq-jasper-pc"));
    let written = read(&authorized).await;
    let line = written.strip_prefix(owners).expect("the owner's lines stay");
    assert!(re!(r#"^expiry-time="\d{12}" ssh-ed25519 \S+ orquester chat=t-1 box=m1\n$"#).test(line), "{line}");
    assert_eq!(read(&managed_ssh_known_hosts_path(&home)).await, format!("orq-jasper-pc {HOST_KEY}\n"));

    registry.set(StoredBox { purpose: "machine".into(), thread_id: Some(None), deadline_at: Some(None), ..lent });
    assert_eq!(agent_ssh.settled("t-1", "m1").await, None);
    assert_eq!(read(&authorized).await, owners);
    assert!(!fs::exists(&managed_ssh_config_path(&home, "jasper-pc")).await);
    agent_ssh.stop().await;
}

/// "a machine that was away when it was handed back loses its line at its next connect"
#[rt::test]
async fn a_machine_handed_back_while_away_loses_its_line_at_its_next_connect() {
    let World { dir, registry, hub, agent_ssh, .. } = setup().await;
    dir.write("sshd/ssh_host_ed25519_key.pub", &format!("{HOST_KEY}\n"));
    let machine_home = dir.join("away-home");
    hub.add(&plain_box("m2", &machine_home));
    let lent = StoredBox { provider: "byo".into(), machine_name: Some("away".into()), ..record("m2") };
    registry.set(lent.clone());
    agent_ssh.start().await.unwrap();
    agent_ssh.settled("t-1", "m2").await;
    let authorized = format!("{machine_home}/.ssh/authorized_keys");
    assert!(read(&authorized).await.contains("orquester chat=t-1 box=m2"));

    hub.set_connected("m2", false);
    registry.set(StoredBox { purpose: "machine".into(), thread_id: Some(None), state: "offline".into(), ..lent });
    agent_ssh.settled("t-1", "m2").await;
    assert!(read(&authorized).await.contains("orquester chat=t-1 box=m2"), "unreachable while away");
    hub.set_connected("m2", true);
    // Waits for the work the connect started, and starts none itself.
    agent_ssh.stop().await;
    assert_eq!(read(&authorized).await, "");
}

/// "a box that reconnects gets its keys again, though nothing about it changed"
#[rt::test]
async fn a_box_that_reconnects_gets_its_keys_again() {
    let port = echo_server().await;
    let World { dir, registry, hub, agent_ssh, .. } = setup().await;
    let connection = built_in_server_box("b1", dir.path(), port);
    hub.add(&connection);
    registry.set(record("b1"));
    agent_ssh.start().await.unwrap();
    agent_ssh.settled("t-1", "b1").await;
    connection.calls.borrow_mut().clear();

    hub.set_connected("b1", false);
    hub.set_connected("b1", true);
    agent_ssh.settled("t-1", "b1").await;
    assert_eq!(keys_pushed(&connection), Some(vec!["orquester chat=t-1 box=b1".to_owned()]));
    agent_ssh.stop().await;
}

/// "an authorized_keys file too large to be read whole is left as it is: no alias without the built-in SSH server, one with it"
#[rt::test]
async fn an_authorized_keys_file_too_large_to_be_read_whole_is_left_as_it_is() {
    let port = echo_server().await;
    let World { dir, registry, hub, agent_ssh, .. } = setup().await;
    dir.write("sshd/ssh_host_ed25519_key.pub", &format!("{HOST_KEY}\n"));
    let padding = "# padding\n".repeat(110_000);
    let owners = format!("{padding}ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOwnersLaptopKey000000000000000000000000 me@laptop\n");
    hub.add(&plain_box("m1", &dir.join("m1-home")));
    hub.add(&built_in_server_box("b1", dir.path(), port));
    for id in ["m1", "b1"] {
        dir.write(&format!("{id}-home/.ssh/authorized_keys"), &owners);
        registry.set(record(id));
    }
    agent_ssh.start().await.unwrap();

    assert_eq!(agent_ssh.settled("t-1", "m1").await, None);
    assert_eq!(agent_ssh.settled("t-1", "b1").await.map(|info| info.alias).as_deref(), Some("orq-b1"));
    for id in ["m1", "b1"] {
        assert!(read(&dir.join(&format!("{id}-home/.ssh/authorized_keys"))).await == owners, "{id}'s file is unchanged");
    }
    agent_ssh.stop().await;
}

/// "two machines of the same name lent at the same time get an alias each"
#[rt::test]
async fn two_machines_of_the_same_name_get_an_alias_each() {
    let port = echo_server().await;
    let World { dir, registry, hub, agent_ssh, .. } = setup().await;
    for (id, thread_id) in [("m1", "t-1"), ("m2", "t-2")] {
        hub.add(&built_in_server_box(id, dir.path(), port));
        let thread_id = Some(Some(thread_id.into()));
        registry.set(StoredBox { provider: "byo".into(), machine_name: Some("Laptop".into()), thread_id, ..record(id) });
    }
    agent_ssh.start().await.unwrap();
    assert_eq!(agent_ssh.settled("t-1", "m1").await.map(|info| info.alias).as_deref(), Some("orq-laptop"));
    assert_eq!(agent_ssh.settled("t-2", "m2").await.map(|info| info.alias).as_deref(), Some("orq-laptop-2"));
    agent_ssh.stop().await;
}

/// "a closed chat's aliases go, and so does its thread ssh dir"
#[rt::test]
async fn a_closed_chats_aliases_go_with_its_ssh_dir() {
    let port = echo_server().await;
    let World { dir, base_dir, home, registry, hub, chats, agent_ssh } = setup().await;
    let connection = built_in_server_box("b1", dir.path(), port);
    hub.add(&connection);
    registry.set(record("b1"));
    agent_ssh.start().await.unwrap();
    assert!(agent_ssh.settled("t-1", "b1").await.is_some());

    chats.open.borrow_mut().remove("t-1");
    agent_ssh.chat_closed("t-1").await;
    assert_eq!(agent_ssh.alias_for("t-1", "b1"), None);
    assert!(!fs::exists(&agent_chat_thread_ssh_dir(&base_dir, "t-1")).await);
    assert!(!fs::exists(&managed_ssh_config_path(&home, "b1")).await);
    assert_eq!(keys_pushed(&connection), Some(vec![]));
    agent_ssh.stop().await;
}

/// "the Include setting adds one line on top of ~/.ssh/config and removes exactly it, keeping the file's mode"
#[rt::test]
async fn the_include_setting_adds_one_line_and_removes_exactly_it() {
    let port = echo_server().await;
    let World { dir, home, registry, hub, agent_ssh, .. } = setup().await;
    hub.add(&built_in_server_box("b1", dir.path(), port));
    registry.set(record("b1"));
    let owner = "Host work\n  User me\n";
    fs::mkdir(&format!("{home}/.ssh"), MkdirOptions::new().mode(0o700)).await.unwrap();
    let config = format!("{home}/.ssh/config");
    fs::write_file(&config, owner).await.unwrap();
    fs::chmod(&config, 0o640).await.unwrap();
    agent_ssh.start().await.unwrap();

    agent_ssh.set_include_enabled(true).await;
    assert_eq!(read(&config).await, format!("{SSH_CONFIG_INCLUDE_LINE}\n{owner}"));
    assert_eq!(mode(&config).await, 0o640);
    assert_eq!(agent_ssh.settled("t-1", "b1").await.map(|info| info.command).as_deref(), Some("ssh orq-b1"));

    agent_ssh.set_include_enabled(false).await;
    assert_eq!(read(&config).await, owner);
    assert_eq!(mode(&config).await, 0o640);
    assert!(agent_ssh.alias_for("t-1", "b1").unwrap().command.starts_with("ssh -F "));

    fs::rm(&config, RmOptions::new()).await.unwrap();
    agent_ssh.set_include_enabled(true).await;
    assert_eq!(read(&config).await, format!("{SSH_CONFIG_INCLUDE_LINE}\n"));
    assert_eq!(mode(&config).await, 0o600);
    agent_ssh.stop().await;
}

/// "listeners hear when a machine alias starts or stops working, and when its command changes"
#[rt::test]
async fn listeners_hear_when_a_machine_alias_or_its_command_changes() {
    let World { dir, home, registry, hub, agent_ssh, .. } = setup().await;
    registry.set(StoredBox { purpose: "machine".into(), provider: "byo".into(), machine_name: Some("Jasper".into()), thread_id: Some(None), ..record("m1") });
    agent_ssh.start().await.unwrap();
    agent_ssh.sync_machines(vec![MachineSshAccessEntry { machine_id: "ts:jasper".into(), box_id: "m1".into(), alias: "jasper".into() }]).await;
    let heard: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
    let first: Deferred<()> = Deferred::new();
    let (commands, ssh, once) = (heard.clone(), agent_ssh.clone(), first.clone());
    let listening = agent_ssh.on_change(Rc::new(move || {
        commands.borrow_mut().push(ssh.machine_alias_for("m1", None).map(|alias| alias.command));
        once.resolve(());
    }));
    hub.add(&built_in_server_box("m1", dir.path(), 1));
    hub.set_connected("m1", true);
    first.promise().await;
    agent_ssh.set_include_enabled(true).await;
    agent_ssh.sync_machines(vec![]).await;
    listening.off();
    let by_config = format!("ssh -F {} orq-jasper", managed_ssh_config_path(&home, "jasper"));
    assert_eq!(*heard.borrow(), [Some(by_config), Some("ssh orq-jasper".into()), None]);
    agent_ssh.stop().await;
}

/// "after a restart a live alias keeps its name and key, served before its box reconnects"
#[rt::test]
async fn after_a_restart_a_live_alias_keeps_its_name_and_key() {
    let port = echo_server().await;
    let first = setup().await;
    first.hub.add(&built_in_server_box("b1", first.dir.path(), port));
    first.registry.set(record("b1"));
    first.agent_ssh.start().await.unwrap();
    first.agent_ssh.settled("t-1", "b1").await;
    let key_path = format!("{}/orq-b1", agent_chat_thread_ssh_dir(&first.base_dir, "t-1"));
    let key = read(&key_path).await;
    first.agent_ssh.stop().await;

    let again = agent_ssh(&first.base_dir, &first.home, &Rc::default(), &first.registry, &Chats::of(&["t-1"]), |_| {});
    again.start().await.unwrap();
    assert_eq!(again.alias_for("t-1", "b1").map(|info| info.alias).as_deref(), Some("orq-b1"));
    assert_eq!(read(&key_path).await, key);
    again.stop().await;
}

/// "a chat closed while the daemon was down loses its aliases once the chat list is loaded"
#[rt::test]
async fn a_chat_closed_while_the_daemon_was_down_loses_its_aliases_once_loaded() {
    let port = echo_server().await;
    let first = setup().await;
    first.hub.add(&built_in_server_box("b1", first.dir.path(), port));
    first.registry.set(record("b1"));
    first.agent_ssh.start().await.unwrap();
    first.agent_ssh.settled("t-1", "b1").await;
    first.agent_ssh.stop().await;

    let connection = built_in_server_box("b1", first.dir.path(), port);
    let hub = Rc::<Hub>::default();
    hub.add(&connection);
    let again = agent_ssh(&first.base_dir, &first.home, &hub, &first.registry, &Chats::of(&[]), |_| {});
    again.start().await.unwrap();
    // Until the chat list is loaded, no chat is taken for closed.
    assert_eq!(again.alias_for("t-1", "b1").map(|info| info.alias).as_deref(), Some("orq-b1"));

    again.chats_loaded().await;
    assert_eq!(again.alias_for("t-1", "b1"), None);
    assert!(!fs::exists(&managed_ssh_config_path(&first.home, "b1")).await);
    assert!(!fs::exists(&agent_chat_thread_ssh_dir(&first.base_dir, "t-1")).await);
    assert_eq!(read(&managed_ssh_known_hosts_path(&first.home)).await, "");
    assert_eq!(keys_pushed(&connection), Some(vec![]));
    again.stop().await;
}

struct Forward {
    project_box_id: String,
    server: Server,
}
#[async_trait(?Send)]
impl ProjectBoxForward for Forward {
    fn project_box_id(&self) -> &str {
        &self.project_box_id
    }
    fn box_port(&self) -> u16 {
        self.server.port()
    }
    async fn alive(&self) -> bool {
        self.server.listening()
    }
    async fn close(&self) -> Result<()> {
        if self.server.listening() {
            _ = self.server.close().await;
        }
        Ok(())
    }
}
struct Forwards;
impl ProjectBoxForwardOpener for Forwards {
    fn open(
        &self,
        project_box_id: &str,
        _preferred_port: u16,
        upstream: ProjectBoxUpstream,
        _options: ProjectBoxForwardOptions,
    ) -> Promise<Result<Rc<dyn ProjectBoxForward>>> {
        let project_box_id = project_box_id.to_owned();
        rt::spawn(async move {
            let server = create_server(ServerOptions { allow_half_open: true, ..Default::default() }, move |client| {
                let (client, opened) = (client.clone(), upstream());
                rt::spawn(async move {
                    match opened.await {
                        Ok(stream) => {
                            client.pipe(&stream).pipe(client.as_duplex());
                        }
                        Err(_) => client.destroy(),
                    }
                })
                .detach();
            });
            server.listen((0, "127.0.0.1")).await?;
            Ok(Rc::new(Forward { project_box_id, server }) as Rc<dyn ProjectBoxForward>)
        })
    }
}

/// A box project `/work/app` in box `p1`, whose chat `t-1` owns the box `b1`; forwards listen on this machine.
/// With the project's home and its box.
async fn box_project() -> (World, String, Rc<LocalBoxConnection>) {
    let port = echo_server().await;
    let chats = Rc::new(Chats { open: RefCell::new(HashSet::from(["t-1", "t-2"])), project_path: Some("/work/app") });
    let world = setup_with(chats, Some(Rc::new(Forwards))).await;
    let World { dir, registry, hub, .. } = &world;
    let project_home = dir.join("project-home");
    let project_box = plain_box("p1", &project_home);
    hub.add(&project_box);
    let project = StoredBoxProject { path: "/work/app".into(), ..Default::default() };
    registry.set(StoredBox { purpose: "project".into(), thread_id: Some(None), project: Some(Some(project)), ..record("p1") });
    hub.add(&built_in_server_box("b1", dir.path(), port));
    registry.set(record("b1"));
    (world, project_home, project_box)
}

/// "a box project's chat gets the alias in its own box, dialling a forward that goes through the same checks"
#[rt::test]
async fn a_box_projects_chat_gets_the_alias_in_its_own_box() {
    let (World { dir: _dir, chats, agent_ssh, .. }, project_home, _) = box_project().await;
    agent_ssh.start().await.unwrap();

    let info = agent_ssh.settled("t-1", "b1").await;
    let box_dir = format!("{project_home}/.ssh/orquester");
    let box_conf = format!("{box_dir}/b1.conf");
    assert_eq!(info, Some(AgentSshAliasInfo { alias: "orq-b1".into(), command: format!("ssh -F {box_conf} orq-b1") }));
    let conf = read(&box_conf).await;
    let forward_port: u16 = re!(r"\n {2}Port (\d+)\n").exec(&conf).and_then(|found| found.str(1).parse().ok()).expect("a port");
    assert!(conf.contains("HostName 127.0.0.1"));
    assert_eq!(mode(&format!("{box_dir}/keys/orq-b1")).await, 0o600);
    assert_eq!(read(&format!("{box_dir}/known_hosts")).await, format!("orq-b1 {HOST_KEY}\n"));
    let socket = connect(ConnectOptions::from((forward_port, "127.0.0.1")));
    socket.end_with("via the project box");
    assert_eq!(socket.collect_text().await.unwrap(), "via the project box");
    agent_ssh.sync_machines(vec![MachineSshAccessEntry { machine_id: "ts:jasper".into(), box_id: "b1".into(), alias: "jasper".into() }]).await;
    assert_eq!(agent_ssh.machine_alias_for("b1", None).map(|info| info.alias).as_deref(), Some("orq-jasper"));
    assert_eq!(agent_ssh.machine_alias_for("b1", Some("t-1")), None, "the host's config is out of the chat's reach");

    chats.open.borrow_mut().remove("t-1");
    agent_ssh.chat_closed("t-1").await;
    assert!(!fs::exists(&box_conf).await);
    assert!(!fs::exists(&format!("{box_dir}/keys/orq-b1")).await);
    agent_ssh.stop().await;
}

/// "an alias whose pin could not be written into the project box is not offered, and the next reconcile writes it"
#[rt::test]
async fn an_alias_whose_pin_could_not_be_written_is_offered_once_it_is() {
    let (World { dir: _dir, agent_ssh, .. }, project_home, project_box) = box_project().await;
    let write_file = project_box.write_file.borrow().clone();
    let working = write_file.clone();
    project_box.write_file.replace(Rc::new(move |path, data, options| {
        if path.ends_with("/known_hosts") {
            return Box::pin(async { Err(Error::new("timed out")) });
        }
        write_file(path, data, options)
    }));
    agent_ssh.start().await.unwrap();
    assert_eq!(agent_ssh.settled("t-1", "b1").await, None);

    project_box.write_file.replace(working);
    assert_eq!(agent_ssh.settled("t-1", "b1").await.map(|info| info.alias).as_deref(), Some("orq-b1"));
    assert_eq!(read(&format!("{project_home}/.ssh/orquester/known_hosts")).await, format!("orq-b1 {HOST_KEY}\n"));
    agent_ssh.stop().await;
}

/// "with a real sshd (Phase 1), plain ssh -F <conf> orq-<name> logs in with the chat's key and the pinned host key" (skipped without sshd)
#[rt::test]
async fn with_a_real_sshd_plain_ssh_logs_in_with_the_chats_key() {
    if !fs::exists("/usr/sbin/sshd").await {
        eprintln!("skipped: no sshd on this host");
        return;
    }
    let World { dir, home, registry, hub, agent_ssh, .. } = setup().await;
    let sshd_dir = dir.join("sshd");
    fs::mkdir(&sshd_dir, MkdirOptions::new()).await.unwrap();
    let host_key = format!("{sshd_dir}/ssh_host_ed25519_key");
    run("ssh-keygen", &["-q", "-t", "ed25519", "-N", "", "-f", &host_key], "").await;
    let machine_home = dir.join("machine-home");
    let accepted = Deferred::new();
    let accept = accepted.clone();
    let probe = create_server(ServerOptions::default(), move |socket| {
        accept.resolve(socket.clone());
    });
    probe.listen((0, "127.0.0.1")).await.unwrap();
    let sshd_port = probe.port();
    // The port is kept for sshd: while a connection accepted on it is open, Linux gives it to nobody else, yet lets sshd listen on it.
    let mut kept = Vec::new();
    if cfg!(target_os = "linux") {
        let client = connect((sshd_port, "127.0.0.1"));
        kept.extend([client, accepted.promise().await]);
    }
    probe.close().detach();
    let config = [
        "ListenAddress 127.0.0.1",
        &format!("Port {sshd_port}"),
        &format!("HostKey {host_key}"),
        &format!("AuthorizedKeysFile {machine_home}/.ssh/authorized_keys"),
        "UsePAM no",
        "StrictModes no",
        "PasswordAuthentication no",
        "KbdInteractiveAuthentication no",
        "PidFile none",
        "",
    ]
    .join("\n");
    fs::write_file(&format!("{sshd_dir}/sshd_config"), config).await.unwrap();
    let stdio = vec![Stdio::Ignore, Stdio::Ignore, Stdio::Pipe].into();
    let sshd = spawn("/usr/sbin/sshd", &["-D", "-e", "-f", &format!("{sshd_dir}/sshd_config")], SpawnOptions { stdio, ..Default::default() }).unwrap();
    let log = Rc::new(RefCell::new(String::new()));
    let listening: Deferred<Result<()>> = Deferred::new();
    let (output, up) = (log.clone(), listening.clone());
    sshd.stderr().on_data(move |chunk| {
        output.borrow_mut().push_str(&rt::stream::text(chunk));
        if output.borrow().contains("Server listening") {
            up.resolve(Ok(()));
        }
    });
    let (output, down) = (log.clone(), listening.clone());
    sshd.once_exit(move |_, _| {
        down.reject(Error::new(format!("sshd exited: {}", output.borrow())));
    });
    listening.promise().await.unwrap();
    let machine = plain_box("m1", &machine_home);
    let open_tcp = machine.open_tcp.borrow().clone();
    machine.open_tcp.replace(Rc::new(move |port, host| if port == 22 { open_tcp(sshd_port, Some("127.0.0.1".into())) } else { open_tcp(port, host) }));
    hub.add(&machine);
    let deadline_at = Some(Some(rt::date::iso(rt::time::now_ms() + 3_600_000)));
    registry.set(StoredBox { provider: "byo".into(), machine_name: Some("sshd box".into()), deadline_at, ..record("m1") });
    agent_ssh.start().await.unwrap();
    let info = agent_ssh.settled("t-1", "m1").await;
    assert_eq!(info.map(|info| info.alias).as_deref(), Some("orq-sshd-box"));

    let ssh = run("ssh", &["-F", &managed_ssh_config_path(&home, "sshd-box"), "-o", "BatchMode=yes", "orq-sshd-box", "true"], "").await;
    // Its log is whole once sshd and the sessions it started have closed it.
    let closed = Deferred::new();
    let done = closed.clone();
    sshd.once_close(move |_, _| {
        done.resolve(());
    });
    sshd.kill(rt::process::SIGTERM);
    closed.promise().await;
    let log = log.borrow().clone();
    assert!(re!(r"Accepted publickey for \S+ from 127\.0\.0\.1").test(&log), "{log}\n{ssh:?}");
    for socket in kept {
        socket.destroy();
    }
    agent_ssh.stop().await;
}
