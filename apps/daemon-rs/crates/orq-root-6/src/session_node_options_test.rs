//! Port of apps/daemon/src/session-node-options.test.ts
//!
//! The plugins' NODE_OPTIONS preload in shell sessions, on both backends and for real: each session's command writes the NODE_OPTIONS it got to a
//! file and exits. The tmux cases run on throwaway `-S` servers.
use super::session_initial_command_test::{OneEntry, sh_in};
use super::session_resize_settle_test::TmuxServer;
use super::*;
use orq_html_preview_1::plugins::session_env::set_session_node_preload;
use orq_root_5::tmux::NewServiceSessionOptions;
use rt::testing::{TempDir, temp_dir};

const PRELOAD: &str = "/srv/orq/daemon/plugins/ts-rust/preload.cjs";
const REQUIRE: &str = r#"--require "/srv/orq/daemon/plugins/ts-rust/preload.cjs""#;
/// The daemon's own NODE_OPTIONS for these tests (valid, so nothing Node-based trips on it).
const DAEMON_NODE_OPTIONS: &str = "--no-deprecation";

/// What the launcher (the account's env) does to NODE_OPTIONS.
#[derive(Clone, Copy)]
enum Launcher {
    Absent,
    Sets(&'static str),
    Unsets,
    SetsAndUnsets(&'static str),
}

/// Where a test's sessions run: a tmux server's, or direct PTYs. The environment and the preload are this thread's own.
struct Backend {
    root: TempDir,
    server: Option<TmuxServer>,
    runs: Cell<usize>,
}
impl Backend {
    fn local() -> Self {
        rt::env::set("NODE_OPTIONS", DAEMON_NODE_OPTIONS);
        Self { root: temp_dir("orq-session-node-options-"), server: None, runs: Cell::new(0) }
    }
    fn tmux() -> Option<Self> {
        Some(Self { server: Some(TmuxServer::new("orq-session-node-options-")?), ..Self::local() })
    }
    /// A server that is kept running (and so its global env), whose NODE_OPTIONS is not the daemon's.
    async fn running_tmux() -> Option<Self> {
        let backend = Self::tmux()?;
        let keeper = NewServiceSessionOptions {
            name: "orqsvc-keeper".to_owned(),
            cwd: backend.root.to_string(),
            env: Env::new(),
            bin: "sleep".to_owned(),
            args: vec!["600".to_owned()],
            window_name: None,
        };
        backend.server().tmux.new_service_session(keeper).await.unwrap();
        backend.server().run(&["set-environment", "-g", "NODE_OPTIONS", "--trace-deprecation"]);
        Some(backend)
    }
    fn server(&self) -> &TmuxServer {
        self.server.as_ref().unwrap()
    }
    /// The NODE_OPTIONS (or `<unset>`) the command of a session saw, launched by an entry with `entry` as its NODE_OPTIONS.
    async fn node_options(&self, launcher: Launcher, entry: Option<&str>) -> String {
        self.runs.set(self.runs.get() + 1);
        let out = self.root.join(&format!("node-options-{}", self.runs.get()));
        let mut sh = OneEntry::sh(&["-c", &format!("printf '%s' \"${{NODE_OPTIONS-<unset>}}\" > '{out}'")]);
        let node_options = |value: &str| Env::from([("NODE_OPTIONS".to_owned(), value.to_owned())]);
        sh.0.env = entry.map(node_options);
        let mut options = SessionManagerOptions::default();
        let (env, unsets) = match launcher {
            Launcher::Absent => (None, false),
            Launcher::Sets(value) => (Some(node_options(value)), false),
            Launcher::Unsets => (Some(Env::new()), true),
            Launcher::SetsAndUnsets(value) => (Some(node_options(value)), true),
        };
        if let Some(env) = env {
            let unset = if unsets { vec!["NODE_OPTIONS".to_owned()] } else { vec![] };
            let extra = SessionExtraEnv { env, unset, account_id: None };
            options.resolve_extra_env = Some(Rc::new(move |_, _| {
                let extra = extra.clone();
                Box::pin(async move { Ok(Some(extra)) })
            }));
        }

        let exited = Deferred::new();
        let resolve = exited.clone();
        let wait_for_exit = |lifecycle: &SessionLifecycle| {
            lifecycle.exited.once(move |_| {
                resolve.resolve(());
            });
        };
        let exit = async { rt::time::timeout(10_000, exited.promise()).await.expect("an exit") };
        match &self.server {
            Some(server) => {
                let index = server.root.join(&format!("sessions-{}.json", self.runs.get()));
                let manager = SessionManager::new(Rc::new(sh), server.tmux.clone(), index, options);
                wait_for_exit(manager.lifecycle());
                manager.create(sh_in(&self.root)).await.unwrap();
                exit.await;
                server.close(&manager).await;
            }
            None => {
                let manager = LocalSessionManager::new(Rc::new(sh), options, None);
                wait_for_exit(manager.lifecycle());
                manager.create(sh_in(&self.root)).await.unwrap();
                exit.await;
                manager.close_all();
            }
        }
        std::fs::read_to_string(out).unwrap()
    }
    /// The launcher's unset applies first, then the preload is appended.
    async fn assert_launcher_unset(&self) {
        let entry = Some("--trace-warnings");
        assert_eq!(self.node_options(Launcher::Unsets, entry).await, "<unset>");
        set_session_node_preload(Some(PRELOAD));
        assert_eq!(self.node_options(Launcher::Unsets, entry).await, REQUIRE);
        assert_eq!(self.node_options(Launcher::SetsAndUnsets("--no-warnings"), entry).await, REQUIRE);
    }
}

// Direct PTY sessions.

/// "no preload active: the child's NODE_OPTIONS is the daemon's, untouched"
#[rt::test]
async fn direct_without_a_preload_it_is_the_daemons() {
    assert_eq!(Backend::local().node_options(Launcher::Absent, None).await, DAEMON_NODE_OPTIONS);
}

/// "a preload active: appended to the daemon's, the entry's or the launcher's NODE_OPTIONS"
#[rt::test]
async fn direct_the_preload_is_appended_to_whichever_applies() {
    let backend = Backend::local();
    set_session_node_preload(Some(PRELOAD));
    let entry = Some("--trace-warnings");
    assert_eq!(backend.node_options(Launcher::Absent, None).await, format!("--no-deprecation {REQUIRE}"));
    assert_eq!(backend.node_options(Launcher::Absent, entry).await, format!("--trace-warnings {REQUIRE}"));
    assert_eq!(backend.node_options(Launcher::Sets("--no-warnings"), entry).await, format!("--no-warnings {REQUIRE}"));
}

/// "a preload active and no NODE_OPTIONS anywhere: just the preload"
#[rt::test]
async fn direct_with_no_node_options_it_is_just_the_preload() {
    let backend = Backend::local();
    rt::env::delete("NODE_OPTIONS");
    set_session_node_preload(Some(PRELOAD));
    assert_eq!(backend.node_options(Launcher::Absent, None).await, REQUIRE);
}

/// "a launcher that unsets NODE_OPTIONS clears the inherited value; the preload is still added"
#[rt::test]
async fn direct_a_launchers_unset_clears_the_inherited_value() {
    Backend::local().assert_launcher_unset().await;
}

// tmux-backed sessions.

/// "the first session on a new server appends to the daemon's NODE_OPTIONS": it starts the server, whose global env is then the daemon's.
#[rt::test]
async fn tmux_the_first_session_appends_to_the_daemons() {
    let Some(backend) = Backend::tmux() else { return };
    set_session_node_preload(Some(PRELOAD));
    assert_eq!(backend.node_options(Launcher::Absent, None).await, format!("--no-deprecation {REQUIRE}"));
}

/// "a running server: appended to its global NODE_OPTIONS, which stays unchanged"
#[rt::test]
async fn tmux_a_running_servers_global_value_is_appended_to_and_kept() {
    let Some(backend) = Backend::running_tmux().await else { return };
    set_session_node_preload(Some(PRELOAD));
    assert_eq!(backend.node_options(Launcher::Absent, None).await, format!("--trace-deprecation {REQUIRE}"));
    set_session_node_preload(None);
    assert_eq!(backend.server().tmux.inherited_env_value("NODE_OPTIONS").await.as_deref(), Some("--trace-deprecation"));
    // No preload: the pane gets the global value as it is.
    assert_eq!(backend.node_options(Launcher::Absent, None).await, "--trace-deprecation");
}

/// "the entry's and the launcher wrapper's NODE_OPTIONS are appended to"
#[rt::test]
async fn tmux_the_entrys_and_the_wrappers_are_appended_to() {
    let Some(backend) = Backend::running_tmux().await else { return };
    set_session_node_preload(Some(PRELOAD));
    let entry = Some("--trace-warnings");
    assert_eq!(backend.node_options(Launcher::Absent, entry).await, format!("--trace-warnings {REQUIRE}"));
    assert_eq!(backend.node_options(Launcher::Sets("--no-warnings"), entry).await, format!("--no-warnings {REQUIRE}"));
}

/// "a launcher that unsets NODE_OPTIONS clears the inherited value; the preload is still added"
#[rt::test]
async fn tmux_a_launchers_unset_clears_the_inherited_value() {
    let Some(backend) = Backend::running_tmux().await else { return };
    backend.assert_launcher_unset().await;
}

/// "a global value unset on the server: just the preload"
#[rt::test]
async fn tmux_a_global_value_unset_on_the_server_leaves_just_the_preload() {
    let Some(backend) = Backend::running_tmux().await else { return };
    backend.server().run(&["set-environment", "-g", "-u", "NODE_OPTIONS"]);
    assert_eq!(backend.server().tmux.inherited_env_value("NODE_OPTIONS").await, None);
    set_session_node_preload(Some(PRELOAD));
    assert_eq!(backend.node_options(Launcher::Absent, None).await, REQUIRE);
    set_session_node_preload(None);
    assert_eq!(backend.node_options(Launcher::Absent, None).await, "<unset>");
}
