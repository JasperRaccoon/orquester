//! Port of apps/daemon/src/agent-host/boxes/box-tools.test.ts
use super::testing::{hide_host_bin_dirs, recording_sync, recording_tokens, write_executable};
use crate::agent_host::index::testing::test_logger;
use orq_agent_host_boxes_1::agent_host::boxes::{
    AgentHostBoxes, AgentHostBoxesOptions, BoxConnector, BoxLaunch, BoxLaunchAgent, BoxLaunchInput, create_agent_host_boxes,
};
use orq_agent_host_orchestration_1::agent_host::boxes::box_tools::{EnsureBoxAgentCliInput, box_login_path, ensure_box_agent_cli};
use orq_agent_host_orchestration_1::agent_host::boxes::errors::{BoxLaunchError, BoxLaunchErrorCode};
use orq_agent_host_orchestration_1::agent_host::checkpoints::git::GitRunInput;
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadBox;
use orq_api_5::api_pkg::BoxOs;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountHome, AccountHomeKind, AgentAdapterId};
use orq_boxes_1::boxes::contracts::{AgentTokenGrant, BoxConnection, BoxExecOptions};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct NpmlessBox {
    connection: Rc<dyn BoxConnection>,
    local: Rc<LocalBoxConnection>,
    log: String,
    path: String,
    target: String,
    home: TempDir,
}
impl NpmlessBox {
    fn calls(&self) -> Vec<String> {
        sync::read_file_to_string(&self.log).unwrap().lines().map(str::to_owned).collect()
    }
    /// The first command that has `arg` among its arguments runs `script` instead. Returns how often such a command ran.
    fn replace_first(&self, arg: &'static str, script: &'static str) -> Rc<Cell<usize>> {
        let runs = Rc::new(Cell::new(0));
        let (exec, counted) = (self.local.exec.borrow().clone(), runs.clone());
        self.local.exec.replace(Rc::new(move |exe: BoxExecOptions| {
            if !exe.args.iter().any(|given| given == arg) {
                return exec(exe);
            }
            counted.set(counted.get() + 1);
            exec(if counted.get() == 1 { BoxExecOptions { command: "/bin/sh".into(), args: vec!["-c".into(), script.into()], ..exe } } else { exe })
        }));
        runs
    }
}

/// A "box" with neither Node.js nor npm: its login PATH holds only stubs (with this machine's npm out of reach), and its `mise` puts an
/// `npm` in the shims dir (one whose `install` drops the CLI under the prefix), or fails with `mise_error`.
fn box_without_npm(mise_error: Option<&str>) -> NpmlessBox {
    let home = temp_dir("box-tools-");
    let write = |path: &str, body: &str| write_executable(&home.join(path), &format!("#!/bin/sh\n{body}\n"));
    let (stubs, shims, mise_bin) = (home.join("stubs"), home.join(".local/share/mise/shims"), home.join(".local/bin"));
    for dir in [&stubs, &shims, &mise_bin] {
        sync::mkdir(dir, rt::fs::MkdirOptions::RECURSIVE).unwrap();
    }
    let log = home.write("calls.log", "");
    sync::symlink("/bin/grep", &format!("{stubs}/grep")).unwrap();
    sync::symlink("/usr/bin/env", &format!("{stubs}/env")).unwrap();
    write("sh", &format!("printf \"%s\" \"{stubs}\""));
    write("stubs/id", "echo 0");
    write("stubs/apt-get", &format!("echo \"apt-get $*\" >> \"{log}\""));
    write(
        "npm-stub",
        concat!(
            "[ \"$1\" = install ] || exit 0\n/bin/mkdir -p \"$NPM_CONFIG_PREFIX/bin\"\n",
            "printf \"#!/bin/sh\\n\" > \"$NPM_CONFIG_PREFIX/bin/codex\"\n/bin/chmod +x \"$NPM_CONFIG_PREFIX/bin/codex\"",
        ),
    );
    let npm = home.join("npm-stub");
    let after = match mise_error {
        Some(error) => format!("echo '{error}' >&2; exit 1"),
        None => format!("/bin/cp \"{npm}\" \"{shims}/npm\"; /bin/cp \"{npm}\" \"{shims}/node\""),
    };
    write(".local/bin/mise", &format!("echo \"mise $*\" >> \"{log}\"\n{after}"));
    let connection = local_box_connection(LocalBoxConnectionOptions {
        sys: BoxSysInfoOverrides {
            os: Some(BoxOs::Linux),
            home: Some(home.path().to_owned()),
            shell: Some(home.join("sh")),
            agent_path: Some("/opt/orq-agent".into()),
            ..BoxSysInfoOverrides::default()
        },
        ..LocalBoxConnectionOptions::default()
    });
    let (exec, box_home) = (connection.exec.borrow().clone(), home.path().to_owned());
    connection.exec.replace(Rc::new(move |exe: BoxExecOptions| {
        let mut env = exe.env.clone().unwrap_or_default();
        env.insert("HOME".into(), box_home.clone());
        exec(BoxExecOptions { env: Some(env), ..exe })
    }));
    hide_host_bin_dirs(&connection);
    NpmlessBox { connection: connection.clone(), local: connection, log, path: format!("{stubs}:{shims}"), target: home.join(".npm-global/bin/codex"), home }
}

/// a CLI that installs with npm, in a box without npm: Node.js goes in first, then the CLI
#[rt::test]
async fn a_cli_that_installs_with_npm_in_a_box_without_npm_nodejs_goes_in_first_then_the_cli() {
    let npmless = box_without_npm(None);
    let progress: Rc<RefCell<Vec<String>>> = Rc::default();
    let lines = progress.clone();
    let input = EnsureBoxAgentCliInput {
        path: npmless.path.clone(),
        on_progress: Some(Rc::new(move |line| lines.borrow_mut().push(line.to_owned()))),
        ..EnsureBoxAgentCliInput::default()
    };
    let found = ensure_box_agent_cli(&npmless.connection, AgentAdapterId::Codex, input).await.unwrap();
    assert_eq!(found.bin, npmless.target);
    assert!(found.installed);
    let calls = npmless.calls();
    assert!(calls.iter().any(|call| call == "mise use -g node@lts"), "{calls:?}");
    assert!(!calls.iter().any(|call| call.contains("apt-get")), "system packages are not asked for");
    assert!(progress.borrow().iter().any(|line| line.contains("Node.js")));
}

/// The box service of an agent host whose only box is `connection`.
fn boxes_of(connection: &Rc<dyn BoxConnection>) -> Rc<dyn AgentHostBoxes> {
    let opened = connection.clone();
    let connector: BoxConnector = Rc::new(move |_, _| {
        let connection = opened.clone();
        Box::pin(async move { Ok(connection) })
    });
    create_agent_host_boxes(AgentHostBoxesOptions::new(
        rt::path::join(&[&connection.sys().home, "appdir"]),
        Some(connector),
        recording_tokens(AgentTokenGrant { access_token: "t".into(), expires_at: None, ..AgentTokenGrant::default() }),
        recording_sync(),
        test_logger(),
    ))
}

/// The box as a thread names it.
fn thread_box(connection: &Rc<dyn BoxConnection>) -> HostThreadBox {
    HostThreadBox {
        box_id: connection.box_id().to_owned(),
        socket_path: "/unused".into(),
        sys: (*connection.sys()).clone(),
        paths: connection.paths(),
        system_packages: Some(true),
        ..HostThreadBox::default()
    }
}

/// A Codex chat launched in the box.
async fn launch_codex(connection: &Rc<dyn BoxConnection>) -> Rc<BoxLaunch> {
    let home = AccountHome { kind: AccountHomeKind::Account, account_id: Some("a".into()), path: "/accounts/codex/a/home".into() };
    boxes_of(connection).launch(BoxLaunchInput::new("t1", BoxLaunchAgent::Codex, thread_box(connection), home, "/w/p")).await.unwrap()
}

/// a chat's launch in a box whose system is Orquester's to change: the Node.js install gets libatomic too
#[rt::test]
async fn a_chats_launch_in_a_box_whose_system_is_orquesters_to_change_gets_libatomic_too() {
    let npmless = box_without_npm(None);
    let launch = launch_codex(&npmless.connection).await;
    assert_eq!(launch.bin, npmless.target);
    let calls = npmless.calls();
    assert!(calls.iter().any(|call| call.starts_with("apt-get install ") && call.ends_with("libatomic1")), "{calls:?}");
}

/// a link that drops while the agent CLI is looked up runs the launch again: the CLI the box has is not installed over
#[rt::test]
async fn a_link_that_drops_while_the_agent_cli_is_looked_up_runs_the_launch_again() {
    for arg in ["-lc", "command -v \"$1\""] {
        let npmless = box_without_npm(None);
        let codex = npmless.home.join("stubs/codex");
        write_executable(&codex, "#!/bin/sh\n");
        // A dropped link ends a command that is not detached as SIGHUP.
        npmless.replace_first(arg, "kill -HUP $$");
        assert_eq!(launch_codex(&npmless.connection).await.bin, codex);
        assert_eq!(npmless.calls(), Vec::<String>::new());
    }
}

/// a login PATH probe that failed is asked again by the next chat, and one that answered is kept
#[rt::test]
async fn a_login_path_probe_that_failed_is_asked_again_by_the_next_chat_and_one_that_answered_is_kept() {
    let npmless = box_without_npm(None);
    let stubs = npmless.home.join("stubs");
    let probes = npmless.replace_first("-lc", "exit 1");
    let has_stubs = async || box_login_path(&npmless.connection, false).await.unwrap().split(':').any(|dir| dir == stubs);
    assert!(!has_stubs().await);
    assert!(has_stubs().await);
    assert!(has_stubs().await);
    assert_eq!(probes.get(), 2);
}

/// a login PATH probe that fails after one that answered keeps what the box reported
#[rt::test]
async fn a_login_path_probe_that_fails_after_one_that_answered_keeps_what_the_box_reported() {
    let npmless = box_without_npm(None);
    let reported = box_login_path(&npmless.connection, false).await.unwrap();
    let probes = npmless.replace_first("-lc", "exit 1");
    assert_eq!(box_login_path(&npmless.connection, true).await.unwrap(), reported);
    box_login_path(&npmless.connection, false).await.unwrap();
    assert_eq!(probes.get(), 2, "the failed probe is asked again");
}

/// a box's git takes the login PATH a later probe reports, after one that failed
#[rt::test]
async fn a_boxs_git_takes_the_login_path_a_later_probe_reports_after_one_that_failed() {
    let npmless = box_without_npm(None);
    write_executable(&npmless.home.join("stubs/git"), "#!/bin/sh\necho own git\n");
    npmless.replace_first("-lc", "exit 1");
    let (boxes, box_) = (boxes_of(&npmless.connection), thread_box(&npmless.connection));
    boxes.git_runner(&box_).await.unwrap();
    // The next git command asks for the PATH again, without waiting for it.
    boxes.git_runner(&box_).await.unwrap();
    box_login_path(&npmless.connection, false).await.unwrap();
    rt::promise::after_microtasks(12).await;
    let git = boxes.git_runner(&box_).await.unwrap();
    let version = GitRunInput { operation: "version".into(), cwd: npmless.home.path().into(), args: vec!["--version".into()], ..GitRunInput::default() };
    assert_eq!(git.run(version).await.unwrap().stdout, "own git\n");
}

/// a lookup of the agent CLI that takes too long is the box's error: nothing is installed
#[rt::test(paused)]
async fn a_lookup_of_the_agent_cli_that_takes_too_long_is_the_boxs_error_nothing_is_installed() {
    let npmless = box_without_npm(None);
    npmless.replace_first("command -v \"$1\"", "exec /bin/sleep 600");
    let input = EnsureBoxAgentCliInput { path: npmless.path.clone(), ..EnsureBoxAgentCliInput::default() };
    let error = ensure_box_agent_cli(&npmless.connection, AgentAdapterId::Codex, input).await.unwrap_err();
    let refused = error.downcast_ref::<BoxLaunchError>().expect("a BoxLaunchError");
    assert_eq!(refused.code, BoxLaunchErrorCode::BoxUnavailable);
    assert!(refused.message.contains("timed out"), "{}", refused.message);
    assert_eq!(npmless.calls(), Vec::<String>::new());
}

/// Node.js that cannot be installed is the chat's error, with its cause rather than npm's absence
#[rt::test]
async fn nodejs_that_cannot_be_installed_is_the_chats_error_with_its_cause_rather_than_npms_absence() {
    let npmless = box_without_npm(Some("node: error while loading shared libraries: libfoo.so.1"));
    let input = EnsureBoxAgentCliInput { path: npmless.path.clone(), ..EnsureBoxAgentCliInput::default() };
    let error = ensure_box_agent_cli(&npmless.connection, AgentAdapterId::Codex, input).await.unwrap_err();
    let refused = error.downcast_ref::<BoxLaunchError>().expect("a BoxLaunchError");
    assert_eq!(refused.code, BoxLaunchErrorCode::BoxCliInstallFailed);
    assert!(refused.message.contains("installing Node.js in the box failed"), "{}", refused.message);
    assert!(refused.message.contains("libfoo.so.1"), "{}", refused.message);
    assert!(!refused.message.contains("not found"), "{}", refused.message);
}
