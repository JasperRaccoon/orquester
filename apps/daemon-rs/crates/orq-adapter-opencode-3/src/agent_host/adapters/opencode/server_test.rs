//! Port of apps/daemon/src/agent-host/adapters/opencode/server.test.ts
//!
//! Server-pool tests against the **scripted mock peer** of `testing/peer.rs`, launched through the *same* `spawn_provider_child`
//! path the real `opencode serve` uses. That means the spawn, the stdout scrape, the handshake deadline, the auth header, the version gate
//! and the refcounted lifecycle are all exercised without an account, a network call or the real CLI. What the peer does and does not model is
//! documented there.
//!
//! Nothing here waits on a timer: every assertion waits on a readiness line, a health response or a child exit.
use super::*;
use orq_adapter_opencode_2::agent_host::adapters::opencode::testing::peer::{Peer, make_peer};
use orq_agent_host_boxes_1::agent_host::adapter_testing::Warnings;
use rt::abort::AbortController;
use rt::process::{SIGKILL, SIGUSR2, kill};
use rt::time::advance;

/// A peer, and a pool of its servers.
struct World {
    peer: Peer,
    controller: AbortController,
    logger: Rc<Warnings>,
    /// What `build_env` was asked for.
    seen: Rc<RefCell<Vec<OpenCodeServerRef>>>,
    pool: Rc<OpenCodeServerPool>,
}

impl World {
    /// The servers start with `extra_env`.
    fn new(extra_env: &[(&str, &str)]) -> Self {
        Self::with(extra_env, |_| {})
    }

    fn with(extra_env: &[(&str, &str)], change: impl FnOnce(&mut OpenCodeServerPoolOptions)) -> Self {
        let (peer, controller, logger) = (make_peer(), AbortController::new(), Rc::new(Warnings::default()));
        let (bin, env) = (peer.bin.clone(), launcher_env(&peer.dir, extra_env));
        let seen = Rc::new(RefCell::new(vec![]));
        let asked = seen.clone();
        let build_env = move |input| {
            asked.borrow_mut().push(input);
            Ok(env.clone())
        };
        let mut options =
            OpenCodeServerPoolOptions::new(logger.clone(), resolves_to(bin), Rc::new(build_env), controller.signal());
        change(&mut options);
        Self { peer, controller, logger, seen, pool: OpenCodeServerPool::new(options) }
    }

    /// Servers that report the env a pool spec changes.
    fn keyed() -> Self {
        let reported = "XDG_CONFIG_HOME,OPENCODE_CONFIG_DIR,SHARED_VAR,DROP_ME";
        Self::new(&[("MOCK_MODE", "ok"), ("MOCK_REPORT_ENV", reported), ("SHARED_VAR", "launcher"), ("DROP_ME", "launcher")])
    }

    async fn acquire(&self) -> Rc<OpenCodeServerHandle> {
        self.pool.acquire(&self.peer.dir, None, None).await.unwrap()
    }

    async fn acquire_keyed(&self, spec: &OpenCodeServerPoolSpec) -> Rc<OpenCodeServerHandle> {
        self.pool.acquire(&self.peer.dir, Some(spec), None).await.unwrap()
    }

    /// The message a start fails with.
    async fn refusal(&self, spec: Option<&OpenCodeServerPoolSpec>) -> String {
        self.pool.acquire(&self.peer.dir, spec, None).await.err().expect("the acquire must fail").message().to_owned()
    }

    /// The environment `handle`'s server says it has.
    async fn env_of(&self, handle: &OpenCodeServerHandle) -> Value {
        handle.client(&self.peer.dir, None).get("/__peer/env", OpenCodeRequestOptions::new(30_000)).await.unwrap()
    }

    fn listed_keys(&self) -> Vec<String> {
        let mut keys: Vec<_> = self.pool.list().into_iter().map(|server| server.pool_key).collect();
        keys.sort();
        keys
    }

    async fn end(self) {
        self.pool.stop_all().await.unwrap();
        self.controller.abort();
        self.peer.cleanup();
    }
}

fn launcher_env(dir: &str, extra: &[(&str, &str)]) -> Env {
    let path = rt::env::get("PATH").unwrap_or_default();
    let own = [("PATH", path.as_str()), ("HOME", dir), ("TMPDIR", dir)];
    own.iter().chain(extra).map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
}

fn resolves_to(bin: String) -> Rc<dyn Fn() -> LocalBoxFuture<'static, Result<String>>> {
    Rc::new(move || {
        let bin = bin.clone();
        Box::pin(async move { Ok(bin) })
    })
}

fn spec(key: &str, env: &[(&str, &str)], unset_env: &[&str]) -> OpenCodeServerPoolSpec {
    OpenCodeServerPoolSpec {
        key: key.to_owned(),
        env: Some(env.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()),
        unset_env: Some(unset_env.iter().map(|name| (*name).to_owned()).collect()),
    }
}

fn profile_spec() -> OpenCodeServerPoolSpec {
    let env = [("XDG_CONFIG_HOME", "/profiles/a/xdg"), ("OPENCODE_CONFIG_DIR", "/profiles/a/opencode"), ("SHARED_VAR", "profile")];
    spec("profile-a", &env, &["DROP_ME"])
}

/// Notes in `beside_old`, at every server start, whether the server in `old` still ran.
fn note_start_beside(options: &mut OpenCodeServerPoolOptions, old: &Rc<RefCell<Option<Rc<OpenCodeServerHandle>>>>, beside_old: &Rc<Cell<bool>>) {
    let (resolve_bin, old, beside_old) = (options.resolve_bin.clone(), old.clone(), beside_old.clone());
    options.resolve_bin = Rc::new(move || {
        beside_old.set(old.borrow().as_ref().is_some_and(|old| !old.has_exited()));
        resolve_bin()
    });
}

/// recycle stops only an unheld server, and the next start waits for the old child to be gone
#[rt::test]
async fn recycle_stops_only_an_unheld_server() {
    let old: Rc<RefCell<Option<Rc<OpenCodeServerHandle>>>> = Rc::default();
    let beside_old = Rc::new(Cell::new(false));
    let w = World::with(&[("MOCK_MODE", "ok")], |options| note_start_beside(options, &old, &beside_old));
    let (pool, dir) = (&w.pool, &w.peer.dir);
    let first = w.acquire().await;
    old.replace(Some(first.clone()));
    assert!(pool.recycle(dir, None).is_none(), "a held server is never recycled");
    assert!(!first.has_exited());
    first.release();

    let stopped = pool.recycle(dir, None).expect("an unheld server is stopped now, idle timer or not");
    assert!(!pool.is_warm(dir, None), "and is never handed out again");
    let second = w.acquire().await;
    assert!(!beside_old.get(), "the fresh server's start began only once the old one was gone");
    assert_ne!(second.pid, first.pid);
    stopped.await;
    assert!(pool.recycle("/no/such/project", None).is_none(), "nothing runs there");
    second.release();
    w.end().await;
}

/// `/global/health` is reached WITH the credential, as the real server demands
#[rt::test]
async fn global_health_is_reached_with_the_credential() {
    // The peer 401s anything whose Authorization is not the exact Basic form.
    let w = World::new(&[("MOCK_MODE", "noisy"), ("MOCK_VERSION", "1.18.5")]);
    let handle = w.acquire().await;
    assert!(rt::re!(r"^http:\/\/127\.0\.0\.1:\d+$").test(&handle.url));
    assert_eq!(handle.version, "1.18.5");
    assert!(handle.pid.is_some());
    let unauthenticated = rt::fetch(format!("{}/global/health", handle.url), rt::fetch::RequestInit::default()).await.unwrap();
    assert_eq!(unauthenticated.status(), 401);
    unauthenticated.text().await.unwrap();
    let client = handle.client(&w.peer.dir, None);
    let health: Value = client.get("/global/health", OpenCodeRequestOptions::new(30_000)).await.unwrap();
    assert_eq!(health["healthy"], true);
    let authorization = client.headers(&[])["authorization"].clone();
    let credential = String::from_utf8(base64::decode(authorization.strip_prefix("Basic ").unwrap())).unwrap();
    let (user, password) = credential.split_once(':').unwrap();
    assert_eq!(user, "opencode");
    assert!(!password.is_empty());
    handle.release();
    w.end().await;
}

/// a server below the minimum is REFUSED with the required version in the message
#[rt::test]
async fn a_server_below_the_minimum_is_refused() {
    let w = World::new(&[("MOCK_MODE", "old")]);
    let message = w.refusal(None).await;
    assert!(message.contains("1.10.0 is too old"), "{message}");
    assert!(message.contains("1.14.19"), "{message}");
    w.end().await;
}

/// an unhealthy server is refused rather than adopted
#[rt::test]
async fn an_unhealthy_server_is_refused() {
    let w = World::new(&[("MOCK_MODE", "unhealthy")]);
    let message = w.refusal(None).await;
    assert!(message.contains("invalid health response"), "{message}");
    w.end().await;
}

/// a peer that dies before printing a ready line fails with its stderr excerpt
#[rt::test]
async fn a_peer_that_dies_fails_with_its_stderr_excerpt() {
    let w = World::new(&[("MOCK_MODE", "die")]);
    let message = w.refusal(None).await;
    assert!(message.contains("exited with code 3"), "{message}");
    assert!(message.contains("mock peer: fatal error"), "{message}");
    w.end().await;
}

/// a server whose port was taken before it bound it is started on another one
#[rt::test]
async fn a_server_whose_port_was_taken_is_started_on_another_one() {
    // What OpenCode 1.19.5 prints on a port in use.
    let env = [("MOCK_MODE", "late"), ("MOCK_BIND_ERROR", "Error: Unexpected error\n\nServeError")];
    // The first server's port, bound here before that server binds it.
    let taken: Rc<RefCell<Option<net::Server>>> = Rc::default();
    let first = taken.clone();
    let w = World::with(&env, |options| {
        options.on_stderr = Some(Rc::new(move |_, line, _| {
            let Some(found) = rt::re!(r"will bind port (\d+) \(pid (\d+)\)").exec(&line.text) else { return };
            let (port, pid) = (found.str(1).parse::<u16>().unwrap(), found.str(2).parse().unwrap());
            if first.borrow().is_some() {
                return kill(pid, SIGUSR2).unwrap();
            }
            let server = net::create_server(net::ServerOptions::default(), |_| {});
            first.replace(Some(server.clone()));
            rt::spawn(async move {
                server.listen((port, "127.0.0.1")).await.unwrap();
                kill(pid, SIGUSR2).unwrap();
            })
            .detach();
        }));
    });
    let handle = w.acquire().await;
    let taken = taken.take().expect("the first server's port was taken");
    assert_ne!(Url::parse(&handle.url).unwrap().port(), taken.port().to_string());
    handle.release();
    taken.close().await.unwrap();
    w.end().await;
}

/// a bad binary fails the acquire instead of hanging
#[rt::test]
async fn a_bad_binary_fails_the_acquire() {
    let w = World::with(&[("PATH", "")], |options| options.resolve_bin = resolves_to("/no/such/dir/definitely-not-here".into()));
    let message = w.refusal(None).await;
    assert!(message.contains("failed to spawn") || message.contains("ENOENT"), "{message}");
    w.end().await;
}

/// a host abort cancels acquisition of a silent peer
#[rt::test]
async fn a_host_abort_cancels_acquisition_of_a_silent_peer() {
    // The real window is 30 s (`AGENT_HOST_DEADLINES.handshake_ms`); the test asserts the mechanism, not the number, so the pool is given a
    // signal it can abort instead, once the peer says it is up: the pool is then waiting on its readiness line, never on a clock.
    let controller = AbortController::new();
    let (signal, abort) = (controller.signal(), controller.clone());
    let w = World::with(&[("MOCK_MODE", "silent")], |options| {
        options.signal = signal;
        options.on_stderr = Some(Rc::new(move |_, line, _| {
            if line.text.contains("never ready") {
                abort.abort();
            }
        }));
    });
    let error = w.pool.acquire(&w.peer.dir, None, None).await.err().unwrap();
    assert!(controller.signal().aborted(), "the peer came up and was waited on, never ready");
    assert!(error.same(&controller.signal().reason().unwrap()));
    w.end().await;
}

/// threads of one project share one server, ref-counted, closed after the last release
#[rt::test]
async fn threads_of_one_project_share_one_server() {
    let w = World::new(&[("MOCK_MODE", "ok")]);
    let (first, second) = (w.acquire().await, w.acquire().await);
    assert_eq!(first.pid, second.pid, "one `opencode serve` per project");
    let listed = || w.pool.list().into_iter().map(|server| server.pid).collect::<Vec<_>>();
    assert_eq!(listed().len(), 1);

    tokio::time::pause();
    first.release();
    advance(30_000).await;
    assert!(!second.has_exited(), "another thread still owns the server");
    assert_eq!(listed(), [second.pid]);

    second.release();
    advance(29_999).await;
    assert_eq!(listed(), [second.pid]);
    advance(1).await;
    second.exited.clone().await;
    assert!(listed().is_empty());
    w.end().await;
}

/// a re-acquire inside the idle window cancels the close
#[rt::test]
async fn a_reacquire_inside_the_idle_window_cancels_the_close() {
    let w = World::new(&[("MOCK_MODE", "ok")]);
    let first = w.acquire().await;
    tokio::time::pause();
    first.release();
    advance(29_999).await;
    let second = w.acquire().await;
    advance(1).await;
    assert_eq!(second.pid, first.pid, "the parked server was reused");
    let listed: Vec<_> = w.pool.list().into_iter().map(|server| server.pid).collect();
    assert_eq!(listed, [second.pid], "the original idle close was cancelled");
    // The request's own deadline runs on the real clock.
    tokio::time::resume();
    let health: Value = second.client(&w.peer.dir, None).get("/global/health", OpenCodeRequestOptions::new(30_000)).await.unwrap();
    assert_eq!(health["healthy"], true);
    tokio::time::pause();
    second.release();
    advance(30_000).await;
    second.exited.clone().await;
    w.end().await;
}

/// an idle close in flight is waited for, by the key's next start and by stopAll
#[rt::test]
async fn an_idle_close_in_flight_is_waited_for() {
    let old: Rc<RefCell<Option<Rc<OpenCodeServerHandle>>>> = Rc::default();
    let beside_old = Rc::new(Cell::new(false));
    let w = World::with(&[("MOCK_MODE", "ok")], |options| note_start_beside(options, &old, &beside_old));
    let close_idle = async |handle: &OpenCodeServerHandle| {
        tokio::time::pause();
        handle.release();
        advance(30_000).await;
        tokio::time::resume();
        assert!(w.pool.list().is_empty(), "its stop has begun");
    };
    let first = w.acquire().await;
    old.replace(Some(first.clone()));
    close_idle(&first).await;
    let second = w.acquire().await;
    assert!(!beside_old.get(), "the fresh server's start began only once the old one was gone");
    close_idle(&second).await;
    w.pool.stop_all().await.unwrap();
    assert!(second.has_exited(), "the host may exit only once the server is gone");
    w.end().await;
}

/// two projects get two servers
#[rt::test]
async fn two_projects_get_two_servers() {
    let other = make_peer();
    let w = World::with(&[], |options| {
        options.build_env = Rc::new(|input| Ok(launcher_env(&input.project_dir, &[("MOCK_MODE", "ok")])));
    });
    let a = w.acquire().await;
    let b = w.pool.acquire(&other.dir, None, None).await.unwrap();
    assert_ne!(a.pid, b.pid);
    assert_ne!(a.url, b.url);
    assert_eq!(w.pool.list().len(), 2);
    a.release();
    b.release();
    w.end().await;
    other.cleanup();
}

/// concurrent acquires for one project collapse onto a single start
#[rt::test]
async fn concurrent_acquires_collapse_onto_a_single_start() {
    let w = World::new(&[("MOCK_MODE", "ok")]);
    let acquires = [(); 3].map(|()| w.pool.acquire(&w.peer.dir, None, None));
    let handles = rt::promise::all(acquires).await.unwrap();
    assert!(handles.iter().all(|handle| handle.pid == handles[0].pid));
    assert_eq!(w.seen.borrow().len(), 1);
    handles.iter().for_each(|handle| handle.release());
    w.end().await;
}

/// a dead server is not reported as live by pool.list()
#[rt::test]
async fn a_dead_server_is_not_listed() {
    let w = World::new(&[("MOCK_MODE", "ok")]);
    let handle = w.acquire().await;
    assert_eq!(w.pool.list().len(), 1);
    // Kill it out from under the pool, as a crash would. The whole group, because the shim's `sh` is the direct child.
    kill(-handle.pid.unwrap(), SIGKILL).unwrap();
    handle.exited.clone().await;
    assert_eq!(w.pool.list(), [], "a dead child must not be listed as live");
    handle.release();
    w.end().await;
}

/// a second stopAll waits for the first's kills: the host's two teardown calls both return only once the servers are gone
#[rt::test]
async fn a_second_stop_all_waits_for_the_firsts_kills() {
    let w = World::new(&[("MOCK_MODE", "ok")]);
    let handle = w.acquire().await;
    let first = w.pool.stop_all();
    w.pool.stop_all().await.unwrap();
    assert!(handle.has_exited(), "the second call resolved only once the server was gone");
    first.await.unwrap();
    w.end().await;
}

// Keyed servers: one `opencode serve` per (project, pool key)

/// two keys of one project are two servers, one key is shared, and a key's env reaches only its own server
#[rt::test]
async fn two_keys_of_one_project_are_two_servers() {
    let w = World::keyed();
    let global = w.acquire().await;
    let (keyed, keyed_again) = (w.acquire_keyed(&profile_spec()).await, w.acquire_keyed(&profile_spec()).await);

    assert_eq!(global.pool_key, OPENCODE_GLOBAL_POOL_KEY);
    assert_eq!(keyed.pool_key, "profile-a");
    assert_ne!(global.pid, keyed.pid, "another key is another `opencode serve`");
    assert_ne!(global.url, keyed.url);
    assert_eq!(keyed.pid, keyed_again.pid, "the same key is shared");
    assert_eq!(w.listed_keys(), [OPENCODE_GLOBAL_POOL_KEY, "profile-a"]);
    let seen: Vec<_> = w.seen.borrow().iter().map(|input| input.pool_key.clone()).collect();
    assert_eq!(seen, [OPENCODE_GLOBAL_POOL_KEY, "profile-a"]);
    assert_eq!(w.pool.ref_count(&w.peer.dir, None), 1);
    assert_eq!(w.pool.ref_count(&w.peer.dir, Some("profile-a")), 2);

    // The global server's env is the launcher env, untouched.
    let launcher = json!({ "XDG_CONFIG_HOME": null, "OPENCODE_CONFIG_DIR": null, "SHARED_VAR": "launcher", "DROP_ME": "launcher" });
    assert_eq!(w.env_of(&global).await, launcher);
    // The keyed one: unsets removed, overrides layered over the launcher env.
    let profile =
        json!({ "XDG_CONFIG_HOME": "/profiles/a/xdg", "OPENCODE_CONFIG_DIR": "/profiles/a/opencode", "SHARED_VAR": "profile", "DROP_ME": null });
    assert_eq!(w.env_of(&keyed).await, profile);

    keyed.release();
    keyed_again.release();
    global.release();
    w.end().await;
}

/// recycle and the idle close act per (project, key): the project's other server is untouched
#[rt::test]
async fn recycle_and_the_idle_close_act_per_key() {
    let w = World::keyed();
    let (pool, dir) = (&w.pool, &w.peer.dir);
    let global = w.acquire().await;
    let keyed = w.acquire_keyed(&profile_spec()).await;
    assert!(pool.recycle(dir, Some("profile-a")).is_none(), "a held keyed server is never recycled");
    keyed.release();

    pool.recycle(dir, Some("profile-a")).unwrap().await;
    assert!(keyed.has_exited());
    assert!(!global.has_exited(), "the global server kept running");
    assert!(pool.is_warm(dir, None));
    assert!(!pool.is_warm(dir, Some("profile-a")));
    assert_eq!(pool.servers(), [OpenCodeServerRef { project_dir: dir.clone(), pool_key: OPENCODE_GLOBAL_POOL_KEY.into() }]);

    let fresh = w.acquire_keyed(&profile_spec()).await;
    assert_ne!(fresh.pid, keyed.pid, "the key's next acquire starts a fresh server");
    assert_eq!(w.env_of(&fresh).await["XDG_CONFIG_HOME"], "/profiles/a/xdg", "with the same env");

    // The idle close too: the released keyed server goes, the held global one stays.
    tokio::time::pause();
    fresh.release();
    advance(30_000).await;
    fresh.exited.clone().await;
    assert!(!global.has_exited());
    assert_eq!(w.listed_keys(), [OPENCODE_GLOBAL_POOL_KEY]);
    global.release();
    w.end().await;
}

/// a keyed server whose child crashed is restarted on the next acquire of that key only
#[rt::test]
async fn a_crashed_keyed_server_is_restarted_on_its_next_acquire() {
    let w = World::keyed();
    let global = w.acquire().await;
    let keyed = w.acquire_keyed(&profile_spec()).await;
    kill(-keyed.pid.unwrap(), SIGKILL).unwrap();
    keyed.exited.clone().await;
    assert!(!w.pool.is_warm(&w.peer.dir, Some("profile-a")));
    let again = w.acquire_keyed(&profile_spec()).await;
    assert_ne!(again.pid, keyed.pid);
    assert!(!global.has_exited());
    assert_eq!(w.env_of(&again).await["SHARED_VAR"], "profile");
    keyed.release();
    again.release();
    global.release();
    w.end().await;
}

/// a spec the pool cannot apply as written is refused, and leaves no server behind
#[rt::test]
async fn a_spec_the_pool_cannot_apply_is_refused() {
    let w = World::keyed();
    assert!(w.refusal(Some(&spec(OPENCODE_GLOBAL_POOL_KEY, &[], &[]))).await.contains("reserved"));
    assert!(w.refusal(Some(&spec("", &[], &[]))).await.contains("non-empty"));
    for name in ["PATH", "HOME", "TMPDIR", "OPENCODE_SERVER_PASSWORD"] {
        assert!(w.refusal(Some(&spec("p", &[(name, "/x")], &[]))).await.contains(name));
        assert!(w.refusal(Some(&spec("p", &[], &[name]))).await.contains(name));
    }
    assert_eq!(w.pool.servers(), []);
    assert_eq!(w.pool.ref_count(&w.peer.dir, Some("p")), 0);
    w.end().await;
}

/// a key reused with a different env keeps the running server and warns
#[rt::test]
async fn a_key_reused_with_a_different_env_warns() {
    let w = World::keyed();
    let first = w.acquire_keyed(&profile_spec()).await;
    let second = w.acquire_keyed(&spec("profile-a", &[("SHARED_VAR", "other")], &[])).await;
    assert_eq!(second.pid, first.pid);
    assert_eq!(w.env_of(&second).await["SHARED_VAR"], "profile");
    assert_eq!(*w.logger.0.borrow(), ["opencode server pool key reused with a different env"]);
    first.release();
    second.release();
    w.end().await;
}
