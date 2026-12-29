//! Port of apps/daemon/src/agent-host/adapters/opencode/snapshot-budget.test.ts
//!
//! the cold snapshot budget.
//!
//! The defect, measured on a real host: the first `POST /api/agent/providers/opencode/refresh` answered an error after **10 435 ms**, because the
//! host wrapped the whole probe in the 10 s auth window while the probe had to *start* an `opencode serve` (seconds) before it could read a 4.3 MB
//! catalogue (more seconds). The same call warm takes ~474 ms → ~34 ms. So the user's first visit to Settings showed no OpenCode at all and had to
//! retry blind.
//!
//! The fix is two-phase and budgeted as such: wait for readiness, then read the catalogue, with the host's ceiling for this one probe covering both
//! ([`OPENCODE_SNAPSHOT_TIMEOUT_MS`]). These tests drive the real adapter against the scripted mock peer in `testing/peer.rs`, whose `slow` mode
//! binds its port and *then* holds the readiness line, exactly the window the budget used to be spent in, until the test signals it.
//!
//! Peer startup ends when the test signals readiness. The registry's custom timeout contract is owned by the orchestration's snapshot tests.
use super::project_key_test::{context, one_at_a_time};
use super::*;
use orq_adapter_opencode_2::agent_host::adapters::opencode::semver::MINIMUM_OPENCODE_VERSION;
use orq_adapter_opencode_2::agent_host::adapters::opencode::testing::peer::{Peer, make_peer};
use orq_api_agent_chat_13::api_pkg::agent_chat::ProviderAuthStatus;
use rt::Env;
use rt::abort::AbortSignal;
use rt::process::{SIGUSR2, kill};
use std::sync::MutexGuard;

type PeerEnv = Rc<RefCell<Vec<(&'static str, &'static str)>>>;

async fn adapter_of(peer: &Peer, env: &PeerEnv, warn: Rc<dyn Fn(&str, Value)>) -> Rc<dyn AgentAdapter> {
    let (dir, extra) = (peer.dir.clone(), env.clone());
    let env = move || {
        let path = rt::env::get("PATH").unwrap_or_default();
        let own = [("PATH", path.as_str()), ("HOME", dir.as_str()), ("TMPDIR", dir.as_str())];
        own.iter().chain(&*extra.borrow()).map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect::<Env>()
    };
    create_open_code_adapter(context(&peer.dir, &peer.bin, env, warn, AbortSignal::never())).await.unwrap()
}

/// A peer, and an adapter whose children it is with `env`.
struct World {
    peer: Peer,
    env: PeerEnv,
    adapter: Rc<dyn AgentAdapter>,
    _turn: MutexGuard<'static, ()>,
}
impl World {
    async fn new(env: &[(&'static str, &'static str)]) -> Self {
        Self::warning(env, Rc::new(|_, _| {})).await
    }
    async fn warning(env: &[(&'static str, &'static str)], warn: Rc<dyn Fn(&str, Value)>) -> Self {
        let _turn = one_at_a_time();
        let (peer, env) = (make_peer(), Rc::new(RefCell::new(env.to_vec())));
        let adapter = adapter_of(&peer, &env, warn).await;
        Self { peer, env, adapter, _turn }
    }
    /// The machine-level probe.
    async fn refresh(&self) -> ProviderSnapshot {
        self.adapter.refresh_snapshot(RefreshSnapshotInput::default()).await.unwrap()
    }
    fn refresh_in(&self, cwd: String) -> Promise<Result<ProviderSnapshot>> {
        self.adapter.refresh_snapshot(RefreshSnapshotInput { cwd: Some(cwd), ..Default::default() })
    }
    async fn end(self) {
        self.adapter.stop_all().await.unwrap();
        self.peer.cleanup();
    }
}

fn model_slugs(snapshot: &ProviderSnapshot) -> Vec<&str> {
    snapshot.models.iter().map(|model| model.slug.as_str()).collect()
}

fn has_review_skill(snapshot: &ProviderSnapshot) -> bool {
    snapshot.skills.iter().any(|skill| skill.name == "review")
}

/// The slow peers a test's adapter starts, as they say on stderr (which the pool logs as a warning) that they are bound and not ready: `bound(n)`
/// settles with the n-th one's pid, which `ready` signals to announce.
#[derive(Default)]
struct SlowPeers {
    pids: RefCell<Vec<i64>>,
    waiters: RefCell<Vec<(usize, Deferred<i64>)>>,
}
impl SlowPeers {
    fn on_warn(&self, detail: &Value) {
        let line = detail["line"].as_str().unwrap_or_default();
        let Some(found) = rt::re!(r"bound, not ready \(pid (\d+)\)").exec(line) else { return };
        self.pids.borrow_mut().push(found.str(1).parse().unwrap());
        let pids = self.pids.borrow().clone();
        self.waiters.borrow_mut().retain(|(index, waiter)| match pids.get(*index) {
            Some(pid) => {
                waiter.resolve(*pid);
                false
            }
            None => true,
        });
    }
    fn bound(&self, index: usize) -> Promise<i64> {
        if let Some(pid) = self.pids.borrow().get(index) {
            return Promise::resolved(*pid);
        }
        let waiter = Deferred::new();
        let bound = waiter.promise();
        self.waiters.borrow_mut().push((index, waiter));
        bound
    }
}

fn ready(pid: i64) {
    kill(pid, SIGUSR2).unwrap();
}

/// a cold probe waits for readiness and reads the catalogue; the next probe reuses its project server
#[rt::test]
async fn a_cold_probe_waits_for_readiness_and_the_next_reuses_its_server() {
    let peers = Rc::new(SlowPeers::default());
    let told = peers.clone();
    let world = World::warning(&[("MOCK_MODE", "slow")], Rc::new(move |_, detail| told.on_warn(&detail))).await;
    let dir = world.peer.dir.clone();

    let probe = world.refresh_in(dir.clone());
    // The server is up, its port bound, and it has not said it is ready.
    let pid = peers.bound(0).await;
    promise::tick().await;
    // It waits for the readiness line instead of giving up on the start...
    let settled_before_ready = probe.is_settled();
    ready(pid);
    assert!(!settled_before_ready, "the probe returned before the peer was ready");
    let snapshot = probe.await.unwrap();
    // ...and then actually reads the catalogue off the server it started.
    assert_eq!(snapshot.status, ProviderSnapshotStatus::Ready);
    assert_eq!(model_slugs(&snapshot), ["openrouter/google/gemini-3.1-flash-lite"]);
    assert_eq!(snapshot.auth.status, ProviderAuthStatus::Authenticated);
    assert!(has_review_skill(&snapshot));

    // A different spelling of the same project: it must ride the warm server, not start a second one (the probe keys the pool like a session),
    // which would wait on a readiness line nobody signals.
    let warm = world.refresh_in(format!("{dir}/./"));
    let (first, second) = (warm.clone(), peers.bound(1));
    let first = rt::spawn(async move {
        first.await.unwrap();
        "warm"
    });
    let another_start = rt::spawn(async move {
        ready(second.await);
        "started another server"
    });
    assert_eq!(promise::race([first, another_start]).await, "warm");
    assert_eq!(peers.pids.borrow().len(), 1, "one server for the project");
    assert_eq!(warm.await.unwrap().status, ProviderSnapshotStatus::Ready);
    world.end().await;
}

/// the cwd-less refresh reads the CLI catalogue without creating a session
#[rt::test]
async fn the_cwd_less_refresh_reads_the_cli_catalogue() {
    // "Catalogue fallbacks". The host's background refresh never carries a cwd, so without this the OpenCode card sat with no models and unknown
    // auth until a thread opened. The CLI and `opencode serve` share one SQLite file, so this path must also not start a server: asserted, not assumed.
    let world = World::new(&[("MOCK_MODE", "ok")]).await;
    let snapshot = world.refresh().await;
    assert!(snapshot.installed);
    assert_eq!(model_slugs(&snapshot), ["openrouter/google/gemini-3.1-flash-lite"]);
    // `connected` is inferred from the models the CLI printed: there is no `opencode auth list` to ask.
    assert_eq!(snapshot.auth.status, ProviderAuthStatus::Authenticated);
    assert!(has_review_skill(&snapshot));
    assert_eq!(world.adapter.list_sessions(), []);
    world.end().await;
}

/// a catalogue failure degrades the snapshot while retaining available skills
#[rt::test]
async fn a_catalogue_failure_degrades_the_snapshot() {
    // Phase two failing is not phase one failing: the server is up, so the probe answers promptly with what it could read rather than burning the
    // ceiling.
    let world = World::new(&[("MOCK_MODE", "ok"), ("MOCK_PROVIDER_STATUS", "500")]).await;
    let snapshot = world.refresh_in(world.peer.dir.clone()).await.unwrap();
    // a failed `/provider` costs the models, never the whole snapshot.
    assert!(snapshot.installed);
    assert!(snapshot.models.is_empty());
    assert_eq!(snapshot.status, ProviderSnapshotStatus::Degraded);
    assert!(has_review_skill(&snapshot));
    world.end().await;
}

/// an unread version is not served from the cache: the next refresh reads it again
#[rt::test]
async fn an_unread_version_is_not_served_from_the_cache() {
    // `opencode --version` is a cold Bun start; on a loaded host it outran the probe window, and the "Could not read an OpenCode version" snapshot was
    // then served for the whole TTL: a good install looked broken for five minutes.
    let world = World::new(&[("MOCK_MODE", "ok"), ("MOCK_VERSION", "not a version")]).await;
    let unread = world.refresh().await;
    assert!(unread.message.unwrap_or_default().contains("Could not read an OpenCode version"));
    world.env.borrow_mut()[1].1 = "1.19.3";
    let read = world.refresh().await;
    assert_eq!(read.version.as_deref(), Some("1.19.3"));
    assert!(read.installed);
    assert!(!read.message.unwrap_or_default().contains("Could not read"));
    world.end().await;
}

/// an update that rewrites the binary is re-probed, not answered from the TTL cache
#[rt::test]
async fn an_update_that_rewrites_the_binary_is_re_probed() {
    // `npm update -g opencode-ai` rewrites the binary in place, and the daemon then asks the host to refresh, which must see the new CLI.
    let world = World::new(&[("MOCK_MODE", "ok")]).await;
    let before = world.refresh().await;
    assert_eq!(before.version.as_deref(), Some(MINIMUM_OPENCODE_VERSION));
    let shim = fs::sync::read_file_to_string(&world.peer.bin).unwrap();
    let updated = shim.replacen(&format!("MOCK_VERSION:-{MINIMUM_OPENCODE_VERSION}"), "MOCK_VERSION:-1.19.3", 1);
    // Another process writes it: a child forked by a parallel test would briefly hold our own write descriptor (ETXTBSY).
    let input = rt::process::SpawnSyncOptions { input: Some(format!("{updated}# updated\n").into_bytes()), ..Default::default() };
    rt::process::exec_file_sync("/bin/sh", &["-c", r#"cat > "$1""#, "sh", &world.peer.bin], input).unwrap();
    let after = world.refresh().await;
    assert_eq!(after.version.as_deref(), Some("1.19.3"));
    world.end().await;
}

/// a binary that was removed, and one installed elsewhere, is noticed by the next refresh
#[rt::test]
async fn a_removed_or_moved_binary_is_noticed() {
    // Uninstalled from one PATH directory and installed again into another one.
    let _turn = one_at_a_time();
    let (peer, other) = (make_peer(), make_peer());
    let bin = Rc::new(RefCell::new(Some(peer.bin.clone())));
    let (dir, on_path) = (peer.dir.clone(), bin.clone());
    let env = move || {
        let path = rt::env::get("PATH").unwrap_or_default();
        [("PATH", path.as_str()), ("HOME", dir.as_str()), ("TMPDIR", dir.as_str()), ("MOCK_MODE", "ok")].map(|(name, value)| (name.to_owned(), value.to_owned())).into_iter().collect::<Env>()
    };
    let context = AdapterContext {
        resolve_bin: Rc::new(move |_| {
            let bin = on_path.borrow().clone();
            Box::pin(async move { Ok(bin) })
        }),
        ..context(&peer.dir, &peer.bin, env, Rc::new(|_, _| {}), AbortSignal::never())
    };
    let adapter = create_open_code_adapter(context).await.unwrap();
    let refresh = |cwd: Option<String>| adapter.refresh_snapshot(RefreshSnapshotInput { cwd, ..Default::default() });
    assert!(refresh(None).await.unwrap().installed);
    fs::sync::unlink(&peer.bin).unwrap();
    bin.replace(None);
    assert!(!refresh(None).await.unwrap().installed);
    bin.replace(Some(other.bin.clone()));
    let moved = refresh(Some(other.dir.clone())).await.unwrap();
    assert_eq!(moved.version.as_deref(), Some(MINIMUM_OPENCODE_VERSION));
    assert_eq!(moved.status, ProviderSnapshotStatus::Ready, "the project's server runs the new binary");
    adapter.stop_all().await.unwrap();
    peer.cleanup();
    other.cleanup();
}
