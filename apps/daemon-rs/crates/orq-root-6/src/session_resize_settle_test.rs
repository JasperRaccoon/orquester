//! Port of apps/daemon/src/session-resize-settle.test.ts
//!
//! `settle_resize` against a real tmux server on a throwaway `-S` socket: the resize resync on /ws snapshots only after this resolves, so it must
//! resolve exactly when tmux has the new size, with an idle program that prints nothing, and without a timer.
use super::session_initial_command_test::{OneEntry, sh_in};
use super::*;
use rt::abort::AbortController;
use rt::process::{SpawnSyncOptions, spawn_sync};
use rt::testing::TempDir;

/// A tmux server on a socket of its own in a temp dir (never the daemon's); it is killed when dropped.
pub(super) struct TmuxServer {
    pub root: TempDir,
    pub socket: String,
    pub tmux: Rc<Tmux>,
}
impl TmuxServer {
    /// `None` without a usable tmux.
    pub fn new(prefix: &str) -> Option<Self> {
        if !tmux_available() || !tmux_version_ok() {
            eprintln!("skipped: tmux >= 3.2 unavailable");
            return None;
        }
        let root = rt::testing::temp_dir(prefix);
        let socket = root.join("tmux.sock");
        Some(Self { tmux: Rc::new(Tmux::new(socket.clone())), root, socket })
    }
    /// A tmux command on it; its output.
    pub fn run(&self, args: &[&str]) -> String {
        let done = spawn_sync("tmux", &[&["-S", &self.socket], args].concat(), SpawnSyncOptions::default()).unwrap();
        String::from_utf8_lossy(&done.stdout).trim().to_owned()
    }
    /// Close the manager's sessions, and wait for the index writes that causes: they would race the directory's removal.
    pub async fn close(&self, manager: &SessionManager) {
        manager.close_all();
        drain_session_index_writes(None).await;
    }
}
impl Drop for TmuxServer {
    fn drop(&mut self) {
        self.run(&["kill-server"]);
    }
}

fn manager_on(server: &TmuxServer) -> Rc<SessionManager> {
    let idle = Rc::new(OneEntry::sh(&["-c", "sleep 600"]));
    SessionManager::new(idle, server.tmux.clone(), server.root.join("sessions.json"), SessionManagerOptions::default())
}
fn sized(server: &TmuxServer) -> CreateSessionRequest {
    CreateSessionRequest { cols: Some(80), rows: Some(24), ..sh_in(&server.root) }
}
/// Whether the wait is over already, without another look at the backend.
fn settles_at_once(manager: &Rc<SessionManager>, id: &str, signal: Option<AbortSignal>) -> bool {
    let (manager, id) = (manager.clone(), id.to_owned());
    rt::spawn(async move { manager.settle_resize(&id, signal).await }).is_settled()
}

/// "resolves once tmux has applied the size, for a program that prints nothing"
#[rt::test]
async fn resolves_once_tmux_has_applied_the_size() {
    let Some(server) = TmuxServer::new("orq-resize-settle-") else { return };
    let manager = manager_on(&server);
    let session = manager.create(sized(&server)).await.unwrap();
    manager.resize(&session.id, 123, 37);
    manager.settle_resize(&session.id, Some(AbortSignal::timeout(20_000))).await;
    let sizes = server.tmux.client_sizes(&session.id).await;
    assert!(sizes.contains(&TerminalSize { cols: 123, rows: 37 }), "client sizes {sizes:?}");
    let window = server.run(&["display-message", "-p", "-t", &format!("orq-{}", session.id), "#{window_width}x#{client_height}"]);
    assert!(window.starts_with("123x"), "{window}");
    server.close(&manager).await;
}

/// "resolves at once when no resize is outstanding"
#[rt::test]
async fn resolves_at_once_when_no_resize_is_outstanding() {
    let Some(server) = TmuxServer::new("orq-resize-settle-") else { return };
    let manager = manager_on(&server);
    let session = manager.create(sized(&server)).await.unwrap();
    manager.resize(&session.id, 100, 30);
    manager.settle_resize(&session.id, Some(AbortSignal::timeout(20_000))).await;
    // The same size again changes nothing, so there is nothing to wait for.
    manager.resize(&session.id, 100, 30);
    assert!(settles_at_once(&manager, &session.id, None), "an unchanged size resolves without another backend read");
    server.close(&manager).await;
}

/// "resolves on abort and for an unknown session"
#[rt::test]
async fn resolves_on_abort_and_for_an_unknown_session() {
    let Some(server) = TmuxServer::new("orq-resize-settle-") else { return };
    let manager = manager_on(&server);
    manager.settle_resize("nope", None).await;
    let session = manager.create(sized(&server)).await.unwrap();
    let abort = AbortController::new();
    abort.abort();
    manager.resize(&session.id, 90, 20);
    assert!(settles_at_once(&manager, &session.id, Some(abort.signal())), "an already-cancelled wait resolves without backend I/O");
    server.close(&manager).await;
}
