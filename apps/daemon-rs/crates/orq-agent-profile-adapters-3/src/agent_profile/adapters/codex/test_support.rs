//! What this folder's tests share: `mock.timers` around a real child process, and the fake app-server of
//! `apps/daemon/src/agent-profile/adapters/codex/testing/`.
use super::codex_config_client::CodexAppServerClientOptions;
use indexmap::IndexMap;
use rt::testing::fixture_path;
use std::cell::RefCell;
use std::sync::mpsc::{Sender, channel};

/// `mock.timers`: a deadline fires only when the test ticks it, never because the fake app-server (a Node script) started slowly on a loaded
/// host. A paused clock jumps to the next timer whenever the runtime waits on something else; it holds still while blocking work runs.
pub struct MockTimers(RefCell<Option<Sender<()>>>);
impl MockTimers {
    pub fn enable() -> Self {
        let timers = Self(RefCell::default());
        timers.hold();
        timers
    }
    fn hold(&self) {
        let (release, held) = channel::<()>();
        rt::spawn(rt::blocking(move || {
            let _ = held.recv();
            Ok(())
        }))
        .detach();
        self.0.replace(Some(release));
    }
    pub async fn tick(&self, ms: u64) {
        self.0.replace(None);
        rt::time::advance(ms).await;
        self.hold();
    }
}

/// The fake app-server, which logs every request to `log`.
pub fn fake_app_server(codex_home: &str, home: &str, log: &str) -> CodexAppServerClientOptions {
    CodexAppServerClientOptions {
        bin: rt::process::node_path(),
        args: Some(vec![fixture_path("agent-profile/adapters/codex/testing/fake-app-server.mjs"), "app-server".to_owned()]),
        codex_home: codex_home.to_owned(),
        home: home.to_owned(),
        kill_grace_ms: Some(200),
        extra_env: Some(IndexMap::from([("FAKE_CODEX_LOG".to_owned(), log.to_owned())])),
        ..Default::default()
    }
}
