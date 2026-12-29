//! Port of apps/daemon/src/tmux.test.ts
use super::*;

/// "tmux version floor accepts numeric, letter-suffixed and development versions"
#[test]
fn version_floor_accepts_numeric_letter_suffixed_and_development_versions() {
    for version in ["tmux 3.2", "tmux 3.2a", "tmux next-3.4", "tmux 4.0"] {
        assert!(tmux_version_output_ok(version), "{version}");
    }
    for version in ["tmux 2.9a", "tmux 3.1c", "tmux next", ""] {
        assert!(!tmux_version_output_ok(version), "{version}");
    }
}

/// "sessionEnvBase replaces nologin shell for child PTYs"
#[test]
fn session_env_base_replaces_nologin_shell() {
    rt::env::set("SHELL", "/usr/sbin/nologin");
    let env = session_env_base();
    let shell = env.get("SHELL").expect("a shell");
    assert_ne!(shell, "/usr/sbin/nologin");
    assert!(!shell.is_empty());
    assert!(!re!(r"\/(?:nologin|false)$").test(shell));
}

/// "sessionEnvBase preserves an executable interactive shell"
#[test]
fn session_env_base_preserves_an_executable_interactive_shell() {
    let Some(candidate) = ["/bin/sh", "/usr/bin/sh"].into_iter().find(|path| sync::access(path, constants::X_OK).is_ok()) else {
        return eprintln!("skipped: no executable shell available");
    };
    rt::env::set("SHELL", candidate);
    assert_eq!(session_env_base().get("SHELL").map(String::as_str), Some(candidate));
}

/// "hasSession and listSessions throw when tmux cannot tell, instead of reading as an ended session"
#[rt::test]
async fn has_session_and_list_sessions_are_an_error_when_tmux_cannot_tell() {
    // No tmux client gets to a socket path this long.
    let tmux = Tmux::new(format!("/tmp/{}", "x".repeat(200)));
    assert!(tmux.has_session("any").await.is_err());
    assert!(tmux.list_sessions().await.is_err());
}

/// A tmux on a socket of its own in a temp dir (never the daemon's); its server is killed when dropped. `None` without a usable tmux.
pub(super) struct TestTmux {
    pub tmux: Tmux,
    pub dir: rt::testing::TempDir,
    pub socket: String,
}
impl TestTmux {
    pub fn new(prefix: &str) -> Option<Self> {
        if !tmux_available() || !tmux_version_ok() {
            eprintln!("skipped: no tmux");
            return None;
        }
        let dir = rt::testing::temp_dir(prefix);
        let socket = dir.join("tmux.sock");
        Some(Self { tmux: Tmux::new(socket.clone()), dir, socket })
    }
}
impl Drop for TestTmux {
    fn drop(&mut self) {
        let _ = rt::process::spawn_sync("tmux", &["-S", &self.socket, "kill-server"], SpawnSyncOptions::default());
    }
}
