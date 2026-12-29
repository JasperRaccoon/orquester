//! Port of apps/daemon/src/agent-host/orchestration/provider-snapshots.test.ts
use crate::kit::{EPOCH_ISO, immediate, runtime};
use orq_agent_host_1::agent_host::services::{ProviderRefreshInput, ProviderSnapshotRegistry};
use orq_agent_host_2::agent_host::orchestration::testing::{TestClock, create_recording_logger, create_test_clock};
use orq_agent_host_orchestration_3::agent_host::orchestration::provider_snapshots::{
    ManagedProviderSnapshotRegistry, ProviderCacheIdentity, ProviderProbe, ProviderSnapshotRegistryOptions, create_provider_snapshot_registry,
};
use orq_agent_host_support_2::agent_host::support::deadline::DeadlineExceededError;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AgentAdapterId, ProviderAuthStatus, ProviderSnapshot, ProviderSnapshotStatus, RuntimeEvent,
};
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Promise, Result, json, path};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const CLAUDE: AgentAdapterId = AgentAdapterId::Claude;
const CACHE: &str = "provider-snapshots.json";

fn snapshot_json(id: &str, overrides: Value) -> Value {
    let mut snapshot = json!({
        "id": id, "refIds": [id], "installed": true, "version": "1.0.0", "status": "ready", "auth": { "status": "authenticated" }, "checkedAt": EPOCH_ISO,
        "models": [], "slashCommands": [], "skills": [],
        "capabilities": {
            "sessionModelSwitch": "in-session", "showPlanModeToggle": true, "reportsContextWindow": true, "compaction": { "type": "native" }
        }
    });
    json::spread(snapshot.as_object_mut().unwrap(), &overrides);
    snapshot
}

fn snapshot_for(id: &str, overrides: Value) -> ProviderSnapshot {
    json::from_value(snapshot_json(id, overrides)).unwrap()
}

fn identity_for(id: &str, overrides: Value) -> Value {
    let mut identity = json!({ "adapterId": id, "hostProtocolVersion": 1, "binPath": format!("/usr/bin/{id}") });
    json::spread(identity.as_object_mut().unwrap(), &overrides);
    identity
}

async fn write_cache(state_dir: &str, providers: Value) {
    let file = json::stringify(&json!({ "version": 2, "providers": providers }));
    fs::write_file(&path::join(&[state_dir, CACHE]), file).await.unwrap();
}

async fn read_cache(state_dir: &str) -> Value {
    json::parse(&fs::read_file_to_string(&path::join(&[state_dir, CACHE])).await.unwrap()).unwrap()
}

/// A provider the test answers for: how often it was asked, what it answers, and a gate it waits at first.
struct Probe {
    calls: Cell<i64>,
    next: RefCell<ProviderSnapshot>,
    last_cwd: RefCell<Option<String>>,
    gate: RefCell<Option<Promise<()>>>,
}
impl Probe {
    fn new(next: ProviderSnapshot) -> Rc<Self> {
        Rc::new(Self { calls: Cell::new(0), next: RefCell::new(next), last_cwd: RefCell::default(), gate: RefCell::default() })
    }
    fn answers(&self, id: &str, overrides: Value) {
        *self.next.borrow_mut() = snapshot_for(id, overrides);
    }
    /// The next probes wait until the answer is resolved.
    fn hold(&self) -> Deferred<()> {
        let gate = Deferred::new();
        *self.gate.borrow_mut() = Some(gate.promise());
        gate
    }
    fn as_provider(self: &Rc<Self>) -> ProviderProbe {
        let probe = self.clone();
        ProviderProbe::new(CLAUDE, move |input| {
            let probe = probe.clone();
            async move {
                probe.calls.set(probe.calls.get() + 1);
                *probe.last_cwd.borrow_mut() = input.cwd;
                let gate = probe.gate.borrow().clone();
                if let Some(gate) = gate {
                    gate.await;
                }
                Ok(probe.next.borrow().clone())
            }
        })
    }
}

fn registry_on(probes: Vec<ProviderProbe>, state_dir: &str, clock: Rc<TestClock>) -> Rc<ManagedProviderSnapshotRegistry> {
    create_provider_snapshot_registry(ProviderSnapshotRegistryOptions {
        probes,
        state_dir: state_dir.to_owned(),
        logger: create_recording_logger(),
        clock: Some(clock),
    })
}

/// A registry over one probe. Dropping `dir` removes the state directory.
struct Rig {
    registry: Rc<ManagedProviderSnapshotRegistry>,
    probe: Rc<Probe>,
    clock: Rc<TestClock>,
    dir: Rc<TempDir>,
}
impl Rig {
    fn new() -> Self {
        let probe = Probe::new(snapshot_for("claude", json!({})));
        Self::over(probe.clone(), probe.as_provider(), Rc::new(temp_dir("provider-snapshots-")))
    }
    /// One whose probe has a pending seed and a bin.
    fn seeded(dir: &Rc<TempDir>, bin_path: &str) -> Self {
        let probe = Probe::new(snapshot_for("claude", json!({})));
        let provider = with_seed(probe.as_provider(), Rc::new(pending_claude), bin_path);
        Self::over(probe, provider, dir.clone())
    }
    fn over(probe: Rc<Probe>, provider: ProviderProbe, dir: Rc<TempDir>) -> Self {
        let clock = create_test_clock(0);
        Self { registry: registry_on(vec![provider], &dir, clock.clone()), probe, clock, dir }
    }
    async fn refresh(&self) -> Rc<ProviderSnapshot> {
        self.registry.refresh(CLAUDE, ProviderRefreshInput::default()).await.unwrap()
    }
    fn held(&self) -> Rc<ProviderSnapshot> {
        self.registry.get(CLAUDE).expect("a snapshot is held")
    }
    fn version(&self) -> Option<String> {
        self.held().version.clone()
    }
    fn calls(&self) -> i64 {
        self.probe.calls.get()
    }
    async fn finish(self) {
        self.registry.stop();
        self.registry.flush().await;
    }
}

fn with_seed(provider: ProviderProbe, pending: Rc<dyn Fn(&str) -> ProviderSnapshot>, bin_path: &str) -> ProviderProbe {
    let bin_path = bin_path.to_owned();
    let identity = move || -> Result<ProviderCacheIdentity> { Ok(ProviderCacheIdentity::of_bin(Some(bin_path.clone()))) };
    ProviderProbe { pending: Some(pending), identity: Some(Rc::new(identity)), ..provider }
}

fn pending_json(checked_at: &str) -> Value {
    json!({
        "installed": false, "version": null, "status": "unknown", "message": "Claude provider status has not been checked in this session yet.",
        "auth": { "status": "unknown" }, "checkedAt": checked_at
    })
}

fn pending_claude(checked_at: &str) -> ProviderSnapshot {
    let mut pending = pending_json(checked_at);
    pending["models"] = json!([{ "slug": "opus", "name": "Opus", "isDefault": true, "capabilities": null }]);
    snapshot_for("claude", pending)
}

fn rate_limits(used_percent: i64) -> RuntimeEvent {
    runtime(json!({
        "eventId": "e1", "threadId": "t1", "createdAt": EPOCH_ISO, "type": "account.rate-limits.updated",
        "payload": { "limits": { "windows": [{ "id": "weekly", "kind": "weekly", "label": "Weekly", "usedPercent": used_percent }] } }
    }))
}

// provider snapshot registry

/// "the registry honours a probe's own ceiling"
#[rt::test(paused)]
async fn the_registry_honours_a_probes_own_ceiling() {
    let dir = temp_dir("provider-probe-ceiling-");
    let started = Deferred::new();
    let probing = started.promise();
    let probe = ProviderProbe::new(AgentAdapterId::Opencode, move |_| {
        started.resolve(());
        std::future::pending()
    });
    let registry = create_provider_snapshot_registry(ProviderSnapshotRegistryOptions {
        probes: vec![ProviderProbe { timeout_ms: Some(45_000), ..probe }],
        state_dir: dir.to_string(),
        logger: create_recording_logger(),
        clock: None,
    });
    let refreshing = registry.refresh(AgentAdapterId::Opencode, ProviderRefreshInput::default());
    probing.await;
    rt::time::advance(44_999).await;
    assert!(!refreshing.is_settled(), "a cold probe retains its declared budget");
    rt::time::advance(1).await;
    assert!(refreshing.await.unwrap_err().is::<DeadlineExceededError>());
    registry.stop();
    registry.flush().await;
}

/// "caches, notifies on change and short-circuits an identical configuration"
#[rt::test]
async fn caches_notifies_on_change_and_short_circuits() {
    let rig = Rig::new();
    let changed = Rc::new(RefCell::new(vec![]));
    let seen = changed.clone();
    rig.registry.on_change(Rc::new(move |id| seen.borrow_mut().push(id)));

    rig.refresh().await;
    assert_eq!(*changed.borrow(), [CLAUDE]);
    assert_eq!(rig.version().as_deref(), Some("1.0.0"));

    // Same content, later stamp: no change event.
    rig.probe.answers("claude", json!({ "checkedAt": "1970-01-02T00:00:00.000Z" }));
    rig.refresh().await;
    assert_eq!(*changed.borrow(), [CLAUDE]);

    rig.probe.answers("claude", json!({ "version": "1.1.0" }));
    rig.refresh().await;
    assert_eq!(*changed.borrow(), [CLAUDE, CLAUDE]);
    rig.finish().await;
}

/// "a probe that finishes after stop() persists nothing and never recreates the state directory"
///
/// The host stops with a probe still in flight (the boot refresh, a per-cwd one) and its appdir may be gone the moment its stop resolves (a test's temp
/// root): the late probe's write `mkdir -p`'d it back.
#[rt::test]
async fn a_probe_that_finishes_after_stop_persists_nothing() {
    let rig = Rig::new();
    let release = rig.probe.hold();
    rig.probe.answers("claude", json!({ "version": "2.0.0" }));
    let late = rig.registry.refresh(CLAUDE, ProviderRefreshInput::default());
    immediate().await;
    assert_eq!(rig.calls(), 1, "the probe is in flight");

    rig.registry.stop();
    fs::rm(&rig.dir, RmOptions::RECURSIVE_FORCE).await.unwrap();
    release.resolve(());
    late.await.unwrap();
    rig.registry.flush().await;

    assert!(!fs::exists(&rig.dir).await, "a stopped registry writes nothing, and makes no directory");
}

/// "serialises refreshes so two clients opening Settings run one probe at a time"
#[rt::test]
async fn serialises_refreshes() {
    let rig = Rig::new();
    let release = rig.probe.hold();
    let first = rig.registry.refresh(CLAUDE, ProviderRefreshInput::default());
    let second = rig.registry.refresh(CLAUDE, ProviderRefreshInput::default());
    immediate().await;
    assert_eq!(rig.calls(), 1, "the second refresh waits on the permit");
    release.resolve(());
    *rig.probe.gate.borrow_mut() = None;
    rt::promise::all([first, second]).await.unwrap();
    assert_eq!(rig.calls(), 2);
    rig.finish().await;
}

/// "only runs the background loop while something is watching"
#[rt::test(paused)]
async fn only_runs_the_background_loop_while_watched() {
    let rig = Rig::new();
    rt::time::advance(5 * 60_000).await;
    assert_eq!(rig.calls(), 0, "no watcher, no probe");

    let release = rig.registry.add_watcher();
    immediate().await;
    assert_eq!(rig.calls(), 1, "the first watcher primes the empty registry at once");
    rt::time::advance(5 * 60_000).await;
    immediate().await;
    assert_eq!(rig.calls(), 2, "then the interval keeps it fresh");

    release.off();
    rt::time::advance(15 * 60_000).await;
    immediate().await;
    assert_eq!(rig.calls(), 2, "the loop stops once nothing is watching");
    rig.finish().await;
}

/// "a watcher on a registry warmed from the cache does not re-probe at once"
#[rt::test]
async fn a_watcher_on_a_warmed_registry_does_not_re_probe() {
    let rig = Rig::new();
    rig.refresh().await;
    rig.registry.flush().await;
    assert_eq!(rig.calls(), 1);
    let reloaded = registry_on(vec![rig.probe.as_provider()], &rig.dir, create_test_clock(0));
    reloaded.load().await;
    assert_eq!(reloaded.all().len(), 1, "served from the cache");
    let release = reloaded.add_watcher();
    immediate().await;
    assert_eq!(rig.calls(), 1, "the cache satisfies the first read; the interval refreshes it");
    release.off();
    reloaded.stop();
    reloaded.flush().await;
    rig.finish().await;
}

/// "never re-probes a cwd it already holds and collapses concurrent ones"
#[rt::test]
async fn never_re_probes_a_cwd_it_already_holds() {
    let rig = Rig::new();
    let held = json!([{ "cwd": "/work/p", "checkedAt": EPOCH_ISO, "slashCommands": [], "skills": [] }]);
    rig.probe.answers("claude", json!({ "workspaceSnapshots": held }));
    rig.registry.ensure_workspace_snapshot(CLAUDE, "/work/p");
    rig.registry.ensure_workspace_snapshot(CLAUDE, "/work/p");
    immediate().await;
    assert_eq!(rig.calls(), 1);
    rig.registry.ensure_workspace_snapshot(CLAUDE, "/work/p");
    immediate().await;
    assert_eq!(rig.calls(), 1, "a cwd already present is never re-probed");
    assert_eq!(rig.probe.last_cwd.borrow().as_deref(), Some("/work/p"));
    rig.finish().await;
}

/// "keeps each array independently, including on a machine-level probe"
#[rt::test]
async fn keeps_each_array_independently() {
    let rig = Rig::new();
    let skills = json!([{ "name": "review", "path": "/s", "enabled": true }]);
    rig.probe.answers("claude", json!({ "slashCommands": [{ "name": "compact" }], "skills": skills }));
    rig.refresh().await;

    // A transient skills-dir failure must not erase it or pin a healthy command list.
    rig.probe.answers("claude", json!({ "slashCommands": [{ "name": "compact" }, { "name": "review" }], "skills": [] }));
    rig.refresh().await;
    assert_eq!(json::to_value(&rig.held().skills), skills);
    assert_eq!(json::to_value(&rig.held().slash_commands), json!([{ "name": "compact" }, { "name": "review" }]));
    rig.finish().await;
}

/// "merges a sparse rate-limit update onto the cached snapshot by window id"
#[rt::test]
async fn merges_a_sparse_rate_limit_update_by_window_id() {
    let rig = Rig::new();
    rig.refresh().await;
    let windows = || json::to_value(&rig.held().usage_limits)["windows"].clone();
    rig.registry.apply_usage_limits(CLAUDE, &rate_limits(42));
    assert_eq!(json::int(&windows()[0]["usedPercent"]), Some(42));

    rig.registry.apply_usage_limits(CLAUDE, &rate_limits(91));
    assert_eq!(windows().as_array().unwrap().len(), 1);
    assert_eq!(json::int(&windows()[0]["usedPercent"]), Some(91));
    rig.finish().await;
}

/// `{ ...held, ...window }` of TS's `mergeUsageWindows`, in its key order: a reset the held row had not comes last.
#[rt::test]
async fn a_reset_the_held_window_had_not_comes_last() {
    let window = |more: Value| {
        let mut window = json!({ "id": "primary", "kind": "session", "label": "Session", "usedPercent": 1 });
        window.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        window
    };
    let update = |window: Value| {
        let mut event = json::to_value(&rate_limits(1));
        event["payload"]["limits"]["windows"] = json!([window]);
        runtime(event)
    };
    let rig = Rig::new();
    rig.refresh().await;
    rig.registry.apply_usage_limits(CLAUDE, &update(window(json!({ "windowDurationMins": 300 }))));
    rig.registry.apply_usage_limits(CLAUDE, &update(window(json!({ "resetsAt": "2026-01-01T05:00:00.000Z" }))));
    let snapshot = rig.held();
    let held = snapshot.usage_limits.as_ref().unwrap().windows.iter().find(|window| window.id == "primary").unwrap();
    assert_eq!(
        json::stringify(held),
        r#"{"id":"primary","kind":"session","label":"Session","usedPercent":1,"windowDurationMins":300,"resetsAt":"2026-01-01T05:00:00.000Z"}"#
    );
    rig.finish().await;
}

/// "persists the cache keyed by the agent id it was written for, and ignores a mismatch"
#[rt::test]
async fn persists_the_cache_keyed_by_the_agent_id() {
    let rig = Rig::new();
    rig.refresh().await;
    rig.registry.flush().await;
    let raw = read_cache(&rig.dir).await;
    assert_eq!(raw["version"], 2);
    assert_eq!(raw["providers"]["claude"]["snapshot"]["id"], "claude");
    // Identity lives INSIDE the file, next to the payload it stamps.
    assert_eq!(raw["providers"]["claude"]["identity"]["adapterId"], "claude");
    assert_eq!(raw["providers"]["claude"]["identity"]["hostProtocolVersion"], 1);

    let reload = || registry_on(vec![Probe::new(snapshot_for("claude", json!({}))).as_provider()], &rig.dir, create_test_clock(0));
    let valid = reload();
    valid.load().await;
    assert_eq!(valid.get(CLAUDE).unwrap().version.as_deref(), Some("1.0.0"));
    valid.stop();

    // Only the payload identity changes; the provider remains configured.
    let identity = raw["providers"]["claude"]["identity"].clone();
    write_cache(&rig.dir, json!({ "claude": { "identity": identity, "snapshot": snapshot_json("codex", json!({})) } })).await;
    let mismatched = reload();
    mismatched.load().await;
    assert!(mismatched.get(CLAUDE).is_none());
    mismatched.stop();
    rig.finish().await;
}

/// "ignores an unreadable cache rather than failing startup"
#[rt::test]
async fn ignores_an_unreadable_cache() {
    let rig = Rig::new();
    fs::write_file(&rig.dir.join(CACHE), "{not json").await.unwrap();
    rig.registry.load().await;
    assert!(rig.registry.get(CLAUDE).is_none());
    rig.refresh().await;
    assert_eq!(rig.version().as_deref(), Some("1.0.0"));
    rig.finish().await;
}

// an auth.status error is written in the shape the toast reads

fn auth_status(payload: Value) -> RuntimeEvent {
    let event = json!({ "eventId": "auth-1", "threadId": "thread-1", "createdAt": "1970-01-01T00:00:01.000Z", "type": "auth.status", "payload": payload });
    runtime(event)
}

impl Rig {
    fn auth_status(&self, payload: Value) {
        self.registry.apply_auth_status(CLAUDE, &auth_status(payload));
    }
}

fn not_signed_in(status: &str) -> Value {
    json!({ "status": status, "message": "Not signed in.", "auth": { "status": "unauthenticated" } })
}

/// "stores `error`, not `degraded`, so the client actually raises it"
#[rt::test]
async fn stores_error_not_degraded() {
    let rig = Rig::new();
    rig.refresh().await;
    rig.auth_status(json!({ "error": "Session expired, run /login" }));

    let after = rig.held();
    // The probes set `degraded` for reasons that have nothing to do with auth, so the client deliberately ignores it.
    assert_eq!(after.status, ProviderSnapshotStatus::Error);
    assert_eq!(after.auth.status, ProviderAuthStatus::Unknown);
    assert_eq!(after.message.as_deref(), Some("Session expired, run /login"));
    rig.finish().await;
}

/// "a clean auth.status leaves a probe's `degraded` verdict alone", "a clean auth.status leaves a probe's `error` verdict alone"
#[rt::test]
async fn a_clean_auth_status_leaves_a_probes_verdict_alone() {
    for status in ["degraded", "error"] {
        let rig = Rig::new();
        rig.probe.answers("claude", not_signed_in(status));
        rig.refresh().await;
        rig.auth_status(json!({}));
        assert_eq!(*rig.held(), *rig.probe.next.borrow());

        rig.auth_status(json!({ "error": "Session expired" }));
        rig.auth_status(json!({ "error": "Session expired again" }));
        assert_eq!(rig.held().message.as_deref(), Some("Session expired again"));
        rig.auth_status(json!({}));
        assert_eq!(*rig.held(), *rig.probe.next.borrow(), "a turn's error gives way to the verdict it replaced");
        rig.finish().await;
    }
}

/// "clears back to ready on a clean auth.status, once the sign-in is over"
#[rt::test]
async fn clears_back_to_ready_once_the_sign_in_is_over() {
    let rig = Rig::new();
    rig.refresh().await;
    rig.auth_status(json!({ "error": "Session expired" }));
    rig.auth_status(json!({ "isAuthenticating": true }));
    assert_eq!(rig.held().status, ProviderSnapshotStatus::Error);

    rig.auth_status(json!({ "isAuthenticating": false }));
    assert_eq!(json::to_value(&*rig.held()), json::to_value(&*rig.probe.next.borrow()));
    rig.finish().await;
}

/// "a full probe's own error outlives the turn's error before it"
#[rt::test]
async fn a_full_probes_own_error_outlives_the_turns_error_before_it() {
    let rig = Rig::new();
    rig.refresh().await;
    rig.auth_status(json!({ "error": "Session expired" }));
    rig.probe.answers("claude", not_signed_in("error"));
    rig.refresh().await;
    rig.auth_status(json!({}));
    assert_eq!(*rig.held(), *rig.probe.next.borrow());
    rig.finish().await;
}

/// "a turn's auth error is not cached: a restarted host serves the probe's verdict"
#[rt::test]
async fn a_turns_auth_error_is_not_cached() {
    let rig = Rig::new();
    rig.refresh().await;
    rig.auth_status(json!({ "error": "Session expired" }));
    rig.registry.flush().await;
    let cached = read_cache(&rig.dir).await["providers"]["claude"]["snapshot"].clone();
    assert_eq!(cached, json::to_value(&*rig.probe.next.borrow()));
    rig.finish().await;
}

// a fresh host never answers `GET /providers` with `[]`
//
// The three layers, each pinned where it can fail on its own.
//
// *T3: `makeManagedServerProvider.ts:69-73` (the pending seed), `:280-284` (the forced boot probe), `Layers/ProviderRegistry.ts:292-352` + `:743-751` (the
// correlated cache hydrated over the seed).*

fn pending_dir() -> Rc<TempDir> {
    Rc::new(temp_dir("provider-pending-"))
}

/// "layer 1: seeds a pending snapshot at construction, before load() and before any probe"
#[rt::test]
async fn layer_1_seeds_a_pending_snapshot_at_construction() {
    let rig = Rig::seeded(&pending_dir(), "/usr/bin/claude");
    // Nothing was awaited between construction and this line.
    let seeded = rig.registry.get(CLAUDE).expect("GET /providers must never answer []");
    assert_eq!(rig.calls(), 0, "the seed costs no probe");
    assert_eq!(seeded.status, ProviderSnapshotStatus::Unknown);
    assert_eq!(seeded.auth.status, ProviderAuthStatus::Unknown);
    assert!(!seeded.installed);

    // The whole point: a pending row is still LAUNCHABLE.
    assert_eq!(seeded.models.len(), 1);
    assert_eq!(rig.registry.all().iter().map(|row| row.id).collect::<Vec<_>>(), [CLAUDE]);
    rig.finish().await;
}

/// "a cache write for a probed provider excludes another provider's pending seed"
#[rt::test]
async fn a_cache_write_excludes_another_providers_seed() {
    let dir = pending_dir();
    let claude = ProviderProbe::new(CLAUDE, |_| async { Ok(snapshot_for("claude", json!({}))) });
    let codex = ProviderProbe::new(AgentAdapterId::Codex, |_| async { Ok(snapshot_for("codex", json!({}))) });
    let claude = ProviderProbe { pending: Some(Rc::new(pending_claude)), ..claude };
    let registry = registry_on(vec![claude, codex], &dir, create_test_clock(0));

    registry.refresh(AgentAdapterId::Codex, ProviderRefreshInput::default()).await.unwrap();
    registry.flush().await;

    assert_eq!(registry.get(CLAUDE).unwrap().status, ProviderSnapshotStatus::Unknown);
    let cached = read_cache(&dir).await;
    assert_eq!(json::keys(cached["providers"].as_object().unwrap()), ["codex"]);
    registry.stop();
    registry.flush().await;
}

/// "layer 2: an uncorrelated cached snapshot is discarded and the pending seed stands"
#[rt::test]
async fn layer_2_an_uncorrelated_cached_snapshot_is_discarded() {
    let dir = pending_dir();
    // The binary moved under us: an `npm install -g` into a different prefix.
    let identity = identity_for("claude", json!({ "binPath": "/old/prefix/bin/claude" }));
    write_cache(&dir, json!({ "claude": { "identity": identity, "snapshot": snapshot_json("claude", json!({ "version": "1.0.0" })) } })).await;
    let rig = Rig::seeded(&dir, "/new/prefix/bin/claude");
    rig.registry.load().await;
    assert_eq!(rig.held().status, ProviderSnapshotStatus::Unknown, "the stale payload never reaches a client");
    assert_eq!(rig.version(), None);
    rig.finish().await;
}

/// "layer 2: a v1 identity-less payload is discarded"
#[rt::test]
async fn layer_2_a_v1_payload_is_discarded() {
    let dir = pending_dir();
    let v1 = json::stringify(&json!({ "version": 1, "providers": { "claude": snapshot_json("claude", json!({})) } }));
    fs::write_file(&dir.join(CACHE), v1).await.unwrap();
    let rig = Rig::seeded(&dir, "/usr/bin/claude");
    rig.registry.load().await;
    assert_eq!(rig.held().status, ProviderSnapshotStatus::Unknown);
    rig.finish().await;
}

/// "layer 2: a payload from another protocol version is discarded"
#[rt::test]
async fn layer_2_a_payload_of_another_protocol_version_is_discarded() {
    let dir = pending_dir();
    let identity = identity_for("claude", json!({ "hostProtocolVersion": 99 }));
    write_cache(&dir, json!({ "claude": { "identity": identity, "snapshot": snapshot_json("claude", json!({})) } })).await;
    let rig = Rig::seeded(&dir, "/usr/bin/claude");
    rig.registry.load().await;
    assert_eq!(rig.held().status, ProviderSnapshotStatus::Unknown);
    rig.finish().await;
}

/// "layer 3: startBootRefresh probes every provider, returns synchronously, and is idempotent"
#[rt::test]
async fn layer_3_the_boot_refresh_probes_every_provider() {
    let rig = Rig::seeded(&pending_dir(), "/usr/bin/claude");
    let gate = rig.probe.hold();

    rig.registry.start_boot_refresh();
    // Fire-and-forget: it returned without awaiting the (still-blocked) probe.
    assert_eq!(rig.held().status, ProviderSnapshotStatus::Unknown, "the seed serves meanwhile");

    // A second call while the first pass runs does nothing.
    rig.registry.start_boot_refresh();

    rig.probe.answers("claude", json!({ "version": "2.1.210" }));
    gate.resolve(());
    *rig.probe.gate.borrow_mut() = None;
    rig.refresh().await;
    rig.registry.flush().await;

    assert_eq!(rig.held().status, ProviderSnapshotStatus::Ready);
    assert_eq!(rig.version().as_deref(), Some("2.1.210"));
    assert_eq!(rig.calls(), 2, "one boot pass plus the explicit one above");
    rig.finish().await;
}

/// "layer 3: a correlated cache makes boot refresh a no-op"
#[rt::test]
async fn layer_3_a_correlated_cache_makes_the_boot_refresh_a_no_op() {
    let dir = pending_dir();
    let identity = identity_for("claude", json!({ "binPath": "/usr/bin/claude" }));
    write_cache(&dir, json!({ "claude": { "identity": identity, "snapshot": snapshot_json("claude", json!({ "version": "2.1.210" })) } })).await;
    let rig = Rig::seeded(&dir, "/usr/bin/claude");
    rig.registry.load().await;
    rig.registry.start_boot_refresh();
    immediate().await;

    assert_eq!(rig.calls(), 0, "boot must serve the correlated cache without a live probe");
    rig.refresh().await;
    assert_eq!(rig.calls(), 1, "an explicit refresh still probes the provider");
    rig.finish().await;
}

/// "a cached 'not installed' row stamped with a resolved binary is re-probed at boot"
#[rt::test]
async fn a_cached_not_installed_row_with_a_resolved_binary_is_re_probed() {
    let dir = pending_dir();
    // Written by a host whose adapter held a stale null bin: the probe said "not found" while the registry's PATH walk had already found the CLI.
    let identity = identity_for("claude", json!({ "binPath": "/usr/bin/claude" }));
    let snapshot = snapshot_json("claude", json!({ "installed": false, "status": "error", "models": [] }));
    write_cache(&dir, json!({ "claude": { "identity": identity, "snapshot": snapshot } })).await;
    let rig = Rig::seeded(&dir, "/usr/bin/claude");
    rig.registry.load().await;
    assert_ne!(rig.registry.get(CLAUDE).map(|held| held.status), Some(ProviderSnapshotStatus::Error), "the contradictory row is not served");
    rig.registry.start_boot_refresh();
    // Queued behind the boot pass on the one-permit chain, so once this settles the boot pass has run too.
    rig.registry.refresh_detailed(CLAUDE, ProviderRefreshInput::default()).await.unwrap();
    assert_eq!(rig.calls(), 2, "boot probed the installed CLI, then the explicit refresh did");
    rig.finish().await;
}

/// "a per-cwd probe over the pending seed leaves the provider to the boot refresh"
#[rt::test]
async fn a_per_cwd_probe_over_the_seed_leaves_the_provider_to_the_boot_refresh() {
    let rig = Rig::seeded(&pending_dir(), "/usr/bin/claude");
    rig.registry.ensure_workspace_snapshot(CLAUDE, "/work/p");
    immediate().await;
    immediate().await;
    rig.registry.start_boot_refresh();
    immediate().await;
    immediate().await;
    assert_eq!(rig.calls(), 2, "the cwd probe, then the boot pass");
    let held = rig.held();
    assert_eq!(held.status, ProviderSnapshotStatus::Ready);
    assert_eq!(held.workspace_snapshots.as_ref().unwrap()[0].cwd, "/work/p", "the overlay stays");
    rig.finish().await;
}

/// "the first watcher's priming is a no-op once the boot probe has run"
#[rt::test]
async fn the_first_watchers_priming_is_a_no_op_after_the_boot_probe() {
    let rig = Rig::seeded(&pending_dir(), "/usr/bin/claude");
    rig.registry.start_boot_refresh();
    rig.refresh().await;
    let after = rig.calls();
    let release = rig.registry.add_watcher();
    rig.refresh().await;
    // The watcher itself added no extra pass; only the explicit one above.
    assert_eq!(rig.calls(), after + 1);
    release.off();
    rig.finish().await;
}

// a MOVED binary re-probes itself on the next read
//
// The installer's bin is a symlink: an update moves its target, never `bin_path`, so the identity must carry the stat.

/// A [`Rig`] whose bin is a symlink, as on the real host.
struct MovableBin {
    rig: Rig,
    /// The stable path the probe resolves.
    bin_path: String,
}
impl MovableBin {
    async fn new() -> Self {
        let dir = Rc::new(temp_dir("provider-moved-bin-"));
        let bin_path = dir.join("bin/claude");
        fs::mkdir(&dir.join("bin"), MkdirOptions::RECURSIVE).await.unwrap();
        install_version(&dir, &bin_path, "2.1.278").await;
        let rig = Rig::seeded(&dir, &bin_path);
        rig.probe.answers("claude", json!({ "version": "2.1.278" }));
        Self { rig, bin_path }
    }
    /// Point the symlink at another installed version; answers the target.
    async fn install(&self, version: &str) -> String {
        install_version(&self.rig.dir, &self.bin_path, version).await
    }
}

async fn install_version(dir: &TempDir, bin_path: &str, version: &str) -> String {
    let home = dir.join(&format!("versions/{version}"));
    fs::mkdir(&home, MkdirOptions::RECURSIVE).await.unwrap();
    let target = path::join(&[&home, "claude"]);
    // The size differs per version, so a filesystem with a coarse mtime still sees a different binary.
    fs::write_file(&target, format!("#!/bin/sh\necho {version}{}\n", "x".repeat(version.len()))).await.unwrap();
    fs::rm(bin_path, RmOptions { force: true, ..Default::default() }).await.unwrap();
    fs::symlink(&target, bin_path).await.unwrap();
    target
}

/// Resolves on the next snapshot change, never on elapsed time.
fn next_change(registry: &Rc<ManagedProviderSnapshotRegistry>) -> Promise<()> {
    let changed = Deferred::new();
    let answer = changed.promise();
    // Later changes find it resolved: TS's `off()`.
    registry.on_change(Rc::new(move |_| {
        changed.resolve(());
    }));
    answer
}

/// "a read schedules exactly ONE background refresh, and the rate limit holds the next off"
#[rt::test]
async fn a_read_schedules_exactly_one_background_refresh() {
    let bin = MovableBin::new().await;
    let rig = &bin.rig;
    rig.refresh().await;
    assert_eq!(rig.calls(), 1);

    // A read with the binary untouched must cost nothing.
    rig.registry.all();
    rig.registry.all();
    assert_eq!(rig.calls(), 1, "an unchanged binary never schedules a refresh");

    // The update: the symlink now points at a different install.
    bin.install("2.1.280").await;
    rig.probe.answers("claude", json!({ "version": "2.1.280" }));

    // Still inside the rate-limit window opened by the reads above: a busy client polling `/providers` cannot turn every poll into a stat.
    rig.registry.all();
    immediate().await;
    assert_eq!(rig.calls(), 1, "a read within the window is not even stat'ed");

    rig.clock.advance(5_000);
    let changed = next_change(&rig.registry);
    let served = rig.registry.all();
    assert_eq!(served[0].version.as_deref(), Some("2.1.278"), "the current snapshot is served meanwhile; a read never awaits the refresh");
    // Idempotent: a busy client polling `/providers` gets one refresh, not one per request.
    rig.registry.all();
    rig.registry.all();
    changed.await;
    assert_eq!(rig.calls(), 2, "exactly one background refresh");
    assert_eq!(rig.version().as_deref(), Some("2.1.280"));

    // A THIRD install inside the rate-limit window is not even stat'ed.
    bin.install("2.1.281").await;
    rig.probe.answers("claude", json!({ "version": "2.1.281" }));
    rig.registry.all();
    immediate().await;
    assert_eq!(rig.calls(), 2, "a second read within the window schedules none");

    // Past the window it is picked up.
    rig.clock.advance(5_000);
    let again = next_change(&rig.registry);
    rig.registry.all();
    again.await;
    assert_eq!(rig.calls(), 3);
    assert_eq!(rig.version().as_deref(), Some("2.1.281"));
    bin.rig.finish().await;
}

/// "the refreshed snapshot is cached under the NEW bin identity"
#[rt::test]
async fn the_refreshed_snapshot_is_cached_under_the_new_identity() {
    let bin = MovableBin::new().await;
    let rig = &bin.rig;
    rig.refresh().await;
    rig.registry.flush().await;
    let before = read_cache(&rig.dir).await["providers"]["claude"]["identity"].clone();
    assert_eq!(before["binPath"], json!(bin.bin_path));
    let first_real = before["binRealPath"].clone();
    assert!(json::truthy(&first_real), "the stat identity is written beside the snapshot");

    let target = bin.install("2.1.280").await;
    rig.probe.answers("claude", json!({ "version": "2.1.280" }));
    let changed = next_change(&rig.registry);
    rig.registry.all();
    changed.await;
    rig.registry.flush().await;

    let after = read_cache(&rig.dir).await["providers"]["claude"].clone();
    assert_eq!(after["identity"]["binPath"], json!(bin.bin_path), "the symlink never moved");
    assert_eq!(after["identity"]["binRealPath"], json!(target), "what it points at did");
    assert_ne!(after["identity"]["binRealPath"], first_real);
    assert_eq!(after["snapshot"]["version"], "2.1.280");
    bin.rig.finish().await;
}

/// "a per-cwd probe keeps the held catalogue's own bin identity, so the next read re-probes"
#[rt::test]
async fn a_per_cwd_probe_keeps_the_held_catalogues_identity() {
    let bin = MovableBin::new().await;
    let rig = &bin.rig;
    rig.refresh().await;
    bin.install("2.1.280").await;
    rig.probe.answers("claude", json!({ "version": "2.1.280" }));
    rig.registry.ensure_workspace_snapshot(CLAUDE, "/work/p");
    immediate().await;
    immediate().await;
    assert_eq!(rig.calls(), 2, "the cwd probe ran under the new binary");

    assert_eq!(rig.registry.all()[0].version.as_deref(), Some("2.1.278"), "the machine catalogue is still the old one");
    immediate().await;
    immediate().await;
    assert_eq!(rig.calls(), 3);
    assert_eq!(rig.version().as_deref(), Some("2.1.280"));
    bin.rig.finish().await;
}

/// "the disk cache refuses to hydrate a row whose bin identity moved"
#[rt::test]
async fn the_disk_cache_refuses_a_row_whose_identity_moved() {
    let bin = MovableBin::new().await;
    let rig = &bin.rig;
    // A cache written while the symlink still pointed at the old install …
    let identity = json!({
        "adapterId": "claude", "hostProtocolVersion": 1, "binPath": bin.bin_path, "binRealPath": rig.dir.join("versions/2.1.278/claude"),
        "binMtimeMs": 1, "binSizeBytes": 1
    });
    write_cache(&rig.dir, json!({ "claude": { "identity": identity, "snapshot": snapshot_json("claude", json!({ "version": "2.1.278" })) } })).await;
    // … and an update that moved it since.
    bin.install("2.1.280").await;

    rig.registry.load().await;
    assert_eq!(rig.held().status, ProviderSnapshotStatus::Unknown, "the stale payload never reaches a client");
    assert_eq!(rig.version(), None);
    bin.rig.finish().await;
}

// goals: every served row carries the adapter's CURRENT capabilities
//
// A cached row is written by whichever host probed it last, so after a deploy that adds a capability (`goals`) the correlated cache, which layer two serves
// WITHOUT a probe, still describes the old adapter. Capabilities are the adapter's, not the probe's: every row is served with today's.

fn capabilities_with(goals: Value) -> Value {
    json!({
        "sessionModelSwitch": "in-session", "showPlanModeToggle": true, "reportsContextWindow": true, "compaction": { "type": "native" }, "goals": goals
    })
}

fn with_goals() -> Value {
    capabilities_with(json!({ "command": "provider", "actions": ["continue", "clear"], "continuesAcrossTurns": false }))
}

fn capabilities(value: Value) -> AdapterCapabilities {
    json::from_value(value).unwrap()
}

/// A registry whose adapter has `goals` today, on a state directory of its own.
fn current_adapter() -> Rig {
    let probe = Probe::new(snapshot_for("claude", json!({ "capabilities": with_goals() })));
    let pending = |checked_at: &str| {
        let mut pending = pending_json(checked_at);
        pending["capabilities"] = with_goals();
        snapshot_for("claude", pending)
    };
    let provider = with_seed(probe.as_provider(), Rc::new(pending), "/usr/bin/claude");
    Rig::over(probe, provider, Rc::new(temp_dir("provider-capabilities-")))
}

/// A good, correlated row the previous host wrote, minus `goals`.
async fn write_row_without_goals(dir: &TempDir) {
    let identity = identity_for("claude", json!({ "binPath": "/usr/bin/claude" }));
    write_cache(dir, json!({ "claude": { "identity": identity, "snapshot": snapshot_json("claude", json!({ "version": "2.1.280" })) } })).await;
}

/// "a correlated cached row from before `goals` existed is served with today's capabilities"
#[rt::test]
async fn a_cached_row_is_served_with_todays_capabilities() {
    let rig = current_adapter();
    write_row_without_goals(&rig.dir).await;
    rig.registry.load().await;
    let served = rig.held();
    assert_eq!(served.version.as_deref(), Some("2.1.280"), "the cached row is still the one served");
    assert_eq!(served.status, ProviderSnapshotStatus::Ready);
    assert_eq!(served.capabilities, capabilities(with_goals()), "…with the adapter's capabilities");
    assert!(served.capabilities.goals.is_some());
    assert_eq!(rig.registry.all()[0].capabilities, capabilities(with_goals()));
    assert_eq!(rig.calls(), 0, "no probe was needed to get there");

    // Everything derived from the row keeps them: a turn-time rate-limit update rebuilds the snapshot from the stored one.
    rig.registry.apply_usage_limits(CLAUDE, &rate_limits(5));
    assert_eq!(rig.held().capabilities, capabilities(with_goals()));
    rig.finish().await;
}

/// "the freshest live statement wins: a probe's capabilities replace the seed's"
///
/// The probe asks the running adapter itself, so what it reports is the adapter's current word, and a cached row hydrated after it gets that.
#[rt::test]
async fn a_probes_capabilities_replace_the_seeds() {
    let probed = capabilities_with(json!({ "command": "host", "actions": ["pause"], "continuesAcrossTurns": true }));
    let rig = current_adapter();
    rig.probe.answers("claude", json!({ "version": "2.1.281", "capabilities": probed }));
    rig.refresh().await;
    assert_eq!(rig.held().capabilities, capabilities(probed.clone()));

    write_row_without_goals(&rig.dir).await;
    rig.registry.load().await;
    assert_eq!(rig.held().capabilities, capabilities(probed));
    rig.finish().await;
}
