//! Port of apps/daemon/src/knowledge/linking/runner.test.ts
use super::super::inbox::{InboxBroker, InboxBrokerOptions};
use super::super::mykg_config::{MykgConfigOptions, write_mykg_config};
use super::super::testing::{FAKE_RUNTIME, default_answer, fake_spawn};
use super::*;
use orq_api_5::api_pkg::{KnowledgeWorkerDoneReason, KnowledgeWorkerNextResponse, KnowledgeWorkerSubmitResponse};
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::FakeClock;
use rt::process::{ExecFileOptions, ExecOutput, exec_file};
use rt::testing::{TempDir, temp_dir};
use serde_json::{Value, json};

struct Setup {
    /// Removed at the end of the test.
    _root: TempDir,
    mykg_dir: String,
    home_dir: String,
    input_dir: String,
}
impl Setup {
    /// `{ runtime: RUNTIME, ...dirs, mode: "full", session: null }`.
    fn full(&self) -> MykgRunSpec {
        MykgRunSpec {
            runtime: FAKE_RUNTIME.clone(),
            mykg_dir: self.mykg_dir.clone(),
            home_dir: self.home_dir.clone(),
            input_dir: self.input_dir.clone(),
            mode: KnowledgeRunMode::Full,
            session: None,
        }
    }
    fn start(&self, clock: &Rc<FakeClock>) -> Rc<MykgRun> {
        MykgRun::new(self.full(), MykgRunDeps { spawn: Some(fake_spawn()), ..MykgRunDeps::new(clock.clone()) }).unwrap()
    }
}

async fn setup(entries: &[(&str, &str)]) -> Setup {
    let root = temp_dir("orq-runner-");
    let (mykg_dir, home_dir, input_dir) = (root.join("mykg"), root.join("home"), root.join("mykg/input"));
    fs::mkdir(&input_dir, fs::MkdirOptions::RECURSIVE).await.unwrap();
    fs::mkdir(&home_dir, fs::MkdirOptions::RECURSIVE).await.unwrap();
    write_mykg_config(&mykg_dir, &MykgConfigOptions { concurrency: 2, model: None }).await.unwrap();
    for (id, body) in entries {
        root.write(&format!("mykg/input/{id}.md"), body);
    }
    Setup { _root: root, mykg_dir, home_dir, input_dir }
}

/// Answers every task of a session's inbox until the run ends (a stand-in for the worker chats).
async fn answer_all(broker: Rc<InboxBroker>) -> i64 {
    let mut answered = 0;
    let mut reply = broker.next("worker", None).await.unwrap();
    while let KnowledgeWorkerNextResponse::Task { task } = reply {
        match broker.submit("worker", &task.task_id, &default_answer(&task), None).await.unwrap() {
            KnowledgeWorkerSubmitResponse::Accepted { next } => reply = next,
            KnowledgeWorkerSubmitResponse::Refused { error } => panic!("{error}"),
        }
        answered += 1;
    }
    answered
}

/// refuses a recorded session name that could become a flag or a path
#[test]
fn args_refuse_an_unsafe_session_name() {
    for session in ["--help", "../x", "a/b"] {
        for mode in [KnowledgeRunMode::Update, KnowledgeRunMode::Rebuild] {
            let error = mykg_args("/in", mode, Some(session)).unwrap_err();
            assert!(error.message().contains("Not a myKG session name"), "{session}: {error}");
        }
    }
}

/// builds the four invocations
#[test]
fn args_of_the_four_invocations() {
    let args = |mode, session| mykg_args("/in", mode, session).unwrap();
    assert_eq!(args(KnowledgeRunMode::Full, None), ["extract-graph", "/in"]);
    assert_eq!(args(KnowledgeRunMode::Rebuild, Some("s2")), ["extract-graph", "/in", "--session", "s2"]);
    assert_eq!(args(KnowledgeRunMode::Update, Some("s1")), ["extract-graph", "/in", "--session", "s1", "--update"]);
    assert_eq!(
        args(KnowledgeRunMode::GrowSchema, Some("s1")),
        ["extract-graph", "/in", "--session", "s1", "--update", "--append-with-grow-schema"]
    );
    assert!(mykg_args("/in", KnowledgeRunMode::Update, None).is_err());
}

/// is a minimal environment: HOME in the plugin, the venv first on PATH, nothing of the daemon's
#[test]
fn a_minimal_environment() {
    let env = mykg_env(&FAKE_RUNTIME, "/plugin/mykg-home");
    assert_eq!(env["HOME"], "/plugin/mykg-home");
    assert_eq!(env["PATH"].split(':').next(), Some("/plugin/runtime/versions/0.4.10/venv/bin"));
    assert_eq!(env["VIRTUAL_ENV"], "/plugin/runtime/versions/0.4.10/venv");
    assert_eq!(env["TIKTOKEN_CACHE_DIR"], FAKE_RUNTIME.tiktoken_cache_dir, "the runtime's prefetched encodings");
    for key in env.keys() {
        assert!(!re!("API_KEY|_TOKEN$|ANTHROPIC|OPENAI|CLAUDE|CODEX|ACCOUNT|SECRET").test(key), "{key}");
    }
    let mut keys: Vec<&str> = env.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "HOME",
            "LANG",
            "LC_ALL",
            "NO_COLOR",
            "PATH",
            "PYTHONDONTWRITEBYTECODE",
            "PYTHONIOENCODING",
            "PYTHONPATH",
            "PYTHONUNBUFFERED",
            "TERM",
            "TIKTOKEN_CACHE_DIR",
            "TMPDIR",
            "VIRTUAL_ENV",
            "XDG_CACHE_HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
        ]
    );
}

/// a first run creates and names its session, and its tasks are answered through the inbox
#[rt::test]
async fn a_first_run_creates_its_session_and_its_tasks_are_answered() {
    let dirs = setup(&[("ke_aaaaaaaaaaaa", "Author: A\nalpha"), ("ke_bbbbbbbbbbbb", "Author: B\nbeta")]).await;
    let clock = FakeClock::new();
    let run = dirs.start(&clock);
    let broker = InboxBroker::new(InboxBrokerOptions::new(clock.clone()));
    let sessions: Rc<RefCell<Vec<String>>> = Rc::default();
    let answering: Rc<RefCell<Option<Promise<i64>>>> = Rc::default();
    run.on_session({
        let (broker, sessions, answering, mykg_dir) = (broker.clone(), sessions.clone(), answering.clone(), dirs.mykg_dir.clone());
        Rc::new(move |session| {
            sessions.borrow_mut().push(session.to_owned());
            let (attached, intermediate) = (broker.clone(), mykg_session_paths(&mykg_dir, session).intermediate);
            rt::spawn(async move { attached.attach(&intermediate).await }).detach();
            answering.replace(Some(rt::spawn(answer_all(broker.clone()))));
        })
    });
    let result = run.done.clone().await;
    broker.finish(KnowledgeWorkerDoneReason::RunFinished);
    let sessions = sessions.borrow().clone();
    assert_eq!(sessions.len(), 1);
    assert_eq!(result, MykgRunResult::Ok { session: sessions[0].clone() });
    let answering = answering.take().unwrap();
    assert_eq!(answering.await, 3, "one Pass 1 task and one Pass 2 task per entry");
    let nodes = fs::read_file_to_string(&mykg_session_paths(&dirs.mykg_dir, &sessions[0]).nodes).await.unwrap();
    assert_eq!(nodes.trim().split('\n').count(), 2);
    broker.dispose();
    let log = fs::read_file_to_string(&format!("{}/fake-mykg.log", dirs.mykg_dir)).await.unwrap();
    let first = json::parse(log.trim().split('\n').next().unwrap()).unwrap();
    assert_eq!(first["argv"], json!(["extract-graph", dirs.input_dir]));
    assert_eq!(first["env"]["HOME"], dirs.home_dir.as_str());
    assert_eq!(first["env"].get("CLAUDE_CONFIG_DIR"), None);
    assert_eq!(first["env"].get("ANTHROPIC_API_KEY"), None);
}

/// a failed run reports the failed step and the stderr tail
#[rt::test]
async fn a_failed_run_reports_the_failed_step() {
    let dirs = setup(&[("ke_aaaaaaaaaaaa", "alpha")]).await;
    fs::write_file(&format!("{}/fake-mykg.json", dirs.mykg_dir), r#"{"fail":"names did not normalize"}"#).await.unwrap();
    let clock = FakeClock::new();
    let run = dirs.start(&clock);
    let broker = InboxBroker::new(InboxBrokerOptions::new(clock.clone()));
    run.on_session({
        let (broker, mykg_dir) = (broker.clone(), dirs.mykg_dir.clone());
        Rc::new(move |session| {
            let (broker, intermediate) = (broker.clone(), mykg_session_paths(&mykg_dir, session).intermediate);
            rt::spawn(async move {
                broker.attach(&intermediate).await.unwrap();
                answer_all(broker).await
            })
            .detach();
        })
    });
    let result = run.done.clone().await;
    broker.dispose();
    let MykgRunResult::Failed { error, .. } = result else { panic!("{result:?}") };
    assert!(error.starts_with("myKG exited with code 1."), "{error}");
    assert!(error.contains("normalize_names: names did not normalize"), "{error}");
    assert!(error.contains("PipelineHaltError"), "{error}");
}

/// cancel stops the child and reports cancelled
#[rt::test]
async fn cancel_stops_the_child() {
    let dirs = setup(&[("ke_aaaaaaaaaaaa", "alpha")]).await;
    let run = dirs.start(&FakeClock::new());
    run.on_session({
        let run = Rc::downgrade(&run);
        Rc::new(move |_| run.upgrade().unwrap().cancel())
    });
    let result = run.done.clone().await;
    assert!(matches!(result, MykgRunResult::Cancelled { .. }), "{result:?}");
}

const MYKG_CMDLINE: &str = "/venv/bin/python /venv/bin/mykg extract-graph /plugin/input --session s --update";

/// A process table of one pid the test steers: what it is, and how it answers signals.
struct FakeProcess {
    cmdline: &'static str,
    start_time: i64,
    exits_on: Vec<Signal>,
    signals: RefCell<Vec<(Signal, i64)>>,
    gone: Cell<bool>,
    clock: Rc<FakeClock>,
}
impl FakeProcess {
    fn new(clock: &Rc<FakeClock>, options: impl FnOnce(&mut Self)) -> Rc<Self> {
        let mut process = Self {
            cmdline: MYKG_CMDLINE,
            start_time: 777,
            exits_on: vec![process::SIGTERM],
            signals: RefCell::default(),
            gone: Cell::new(false),
            clock: clock.clone(),
        };
        options(&mut process);
        Rc::new(process)
    }
    fn signalled(&self) -> Vec<Signal> {
        self.signals.borrow().iter().map(|(signal, _)| *signal).collect()
    }
    fn options(self: &Rc<Self>) -> StopStaleMykgOptions {
        StopStaleMykgOptions { probe: Some(self.clone()), ..StopStaleMykgOptions::new(self.clock.clone()) }
    }
}
#[async_trait(?Send)]
impl MykgProcessProbe for FakeProcess {
    async fn cmdline(&self, _pid: i64) -> Option<String> {
        (!self.gone.get()).then(|| self.cmdline.to_owned())
    }
    async fn start_time(&self, _pid: i64) -> Option<i64> {
        (!self.gone.get()).then_some(self.start_time)
    }
    fn signal(&self, _pid: i64, signal: Signal) -> bool {
        if self.gone.get() {
            return false;
        }
        self.signals.borrow_mut().push((signal, self.clock.now().get_time() as i64));
        if self.exits_on.contains(&signal) {
            self.gone.set(true);
        }
        true
    }
}

fn stale(start_time: Option<i64>, input_dir: Option<&str>) -> StaleMykgChild {
    StaleMykgChild { pid: Some(1234), start_time, input_dir: input_dir.map(str::to_owned) }
}
/// `stopStaleMykg(child, options)`, for `clock.drive` or `rt::spawn`.
async fn stopping(child: StaleMykgChild, options: StopStaleMykgOptions) -> StaleMykgOutcome {
    stop_stale_mykg(&child, options).await
}

/// leaves alone a pid that is not the recorded myKG child (another command, a reused pid, no process)
#[rt::test]
async fn stale_leaves_alone_a_pid_that_is_not_the_child() {
    let clock = FakeClock::new();
    let other = FakeProcess::new(&clock, |p| p.cmdline = "/usr/bin/python3 -m http.server");
    assert_eq!(stopping(StaleMykgChild::default(), other.options()).await, StaleMykgOutcome::None);
    assert_eq!(stopping(stale(None, None), other.options()).await, StaleMykgOutcome::None);
    let reused = FakeProcess::new(&clock, |p| p.start_time = 999);
    assert_eq!(stopping(stale(Some(777), None), reused.options()).await, StaleMykgOutcome::None, "same command line, another start time");
    let elsewhere = FakeProcess::new(&clock, |_| {});
    assert_eq!(stopping(stale(Some(777), Some("/other/input")), elsewhere.options()).await, StaleMykgOutcome::None, "another appdir's myKG");
    for process in [other, reused, elsewhere] {
        assert!(process.signalled().is_empty());
    }
}

/// waits for the child to exit after SIGTERM
#[rt::test]
async fn stale_waits_for_the_exit_after_sigterm() {
    let clock = FakeClock::new();
    let process = FakeProcess::new(&clock, |_| {});
    let result = clock.drive(stopping(stale(Some(777), Some("/plugin/input")), process.options())).await;
    assert_eq!(result, StaleMykgOutcome::Stopped);
    assert_eq!(process.signalled(), [process::SIGTERM]);
}

/// escalates to SIGKILL after the grace, and resolves only once the child is gone
#[rt::test]
async fn stale_escalates_to_sigkill_after_the_grace() {
    let clock = FakeClock::new();
    let start = clock.now().get_time() as i64;
    let process = FakeProcess::new(&clock, |p| p.exits_on = vec![process::SIGKILL]);
    let options = StopStaleMykgOptions { term_grace_ms: Some(10_000), ..process.options() };
    let stopping = rt::spawn(stopping(stale(Some(777), None), options));
    clock.advance(9_000).await;
    assert!(!stopping.is_settled(), "still waiting for the SIGTERM to take");
    assert_eq!(process.signalled(), [process::SIGTERM]);
    assert_eq!(clock.drive(stopping).await, StaleMykgOutcome::Stopped);
    assert_eq!(*process.signals.borrow(), [(process::SIGTERM, start), (process::SIGKILL, start + 10_000)]);
}

/// answers alive when even SIGKILL does not end it within the bound
#[rt::test]
async fn stale_answers_alive_when_sigkill_does_not_end_it() {
    let clock = FakeClock::new();
    let process = FakeProcess::new(&clock, |p| p.exits_on.clear());
    let options = StopStaleMykgOptions { term_grace_ms: Some(1_000), kill_wait_ms: Some(1_000), ..process.options() };
    assert_eq!(clock.drive(stopping(stale(Some(777), None), options)).await, StaleMykgOutcome::Alive);
    assert_eq!(process.signalled(), [process::SIGTERM, process::SIGKILL]);
}

/// stops a real process through /proc (command line and start time)
#[cfg(target_os = "linux")]
#[rt::test]
async fn stale_stops_a_real_process() {
    let clock = FakeClock::new();
    let args = ["-e", "setInterval(() => {}, 1000)", "mykg", "extract-graph", "/plugin/input"];
    let child = process::spawn(&process::node_path(), &args, SpawnOptions { stdio: Stdio::Ignore.into(), ..SpawnOptions::default() }).unwrap();
    let exited = Deferred::new();
    child.on_exit({
        let exited = exited.clone();
        move |_, signal| {
            exited.resolve(signal);
        }
    });
    let start_time = ProcMykgProbe.start_time(child.pid.unwrap()).await.unwrap();
    let recorded = |start_time| StaleMykgChild { pid: child.pid, start_time: Some(start_time), input_dir: Some("/plugin/input".to_owned()) };
    let options = StopStaleMykgOptions::new(clock.clone());
    assert_eq!(stopping(recorded(start_time + 1), options.clone()).await, StaleMykgOutcome::None, "a pid reused by another process");
    let stopping = rt::spawn(stopping(recorded(start_time), options));
    assert_eq!(exited.promise().await, Some(process::SIGTERM));
    // The child is gone: the next liveness check on the (fake) clock sees it.
    while !stopping.is_settled() {
        clock.advance(100).await;
    }
    assert_eq!(stopping.await, StaleMykgOutcome::Stopped);
}

/// signals only this knowledge base's myKG extract, never another appdir's on a recycled pid
#[rt::test]
async fn stale_signals_only_this_knowledge_bases_mykg() {
    let clock = FakeClock::new();
    for other in [
        "/venv/bin/python /venv/bin/mykg extract-graph /other/in --session s --update",
        "/venv/bin/mykg extract-graph /in/sub",
        "grep mykg extract-graph",
    ] {
        let process = FakeProcess::new(&clock, |p| p.cmdline = other);
        assert_eq!(stopping(stale(None, Some("/in")), process.options()).await, StaleMykgOutcome::None, "{other}");
        assert!(process.signalled().is_empty(), "{other}");
    }
    let ours = FakeProcess::new(&clock, |p| p.cmdline = "/venv/bin/python /venv/bin/mykg extract-graph /in --session s --update");
    assert_eq!(clock.drive(stopping(stale(None, Some("/in")), ours.options())).await, StaleMykgOutcome::Stopped);
    // TS also passes 1.5, which an i64 pid cannot be.
    let running = FakeProcess::new(&clock, |p| p.cmdline = "/venv/bin/mykg extract-graph /in");
    let init = StaleMykgChild { pid: Some(1), ..stale(None, Some("/in")) };
    assert_eq!(stopping(init, running.options()).await, StaleMykgOutcome::None);
    assert!(running.signalled().is_empty());
}

/// A stand-in `mykg` package at `version`: its own normalization refuses to run, its LLM call answers only once three are in flight.
fn fake_mykg(version: &str) -> TempDir {
    let site = temp_dir("orq-mykg-site-");
    site.write(&format!("mykg-{version}.dist-info/METADATA"), format!("Metadata-Version: 2.1\nName: mykg\nVersion: {version}\n"));
    site.write("mykg/__init__.py", "");
    site.write(
        "mykg/name_normalizer.py",
        r#"import json, threading
class _cfg:
    NORMALIZE_NAMES_MAX_PER_TYPE = 100
    NORMALIZE_NAMES_BATCH_TOKEN_TARGET = 1
    PASS2_MAX_WORKERS = 8
NORMALIZE_SYSTEM_PROMPT = 'SYSTEM'
calls = []
three_at_once = threading.Barrier(3, timeout=30)
def _estimate_tokens(obj): return len(json.dumps(obj)) // 4
def llm_complete_with_retry(adapter, system, user, context_label):
    calls.append(context_label)
    three_at_once.wait()
    t = next(iter(json.loads(user)))
    return json.dumps({t: {t.lower() + '-alias': t.lower()}})
def validate_normalization_output(out, inventory): return out, []
def run_name_normalization(inventory, adapter): raise RuntimeError('the sequential loop ran')
"#,
    );
    site
}

/// `python3 -s -c <script> <args>` with Orquester's patch and `site` on its path.
async fn python(site: &TempDir, script: &str, args: &[String]) -> Result<ExecOutput> {
    let env = Env::from_iter([
        ("PATH".to_owned(), rt::env::get("PATH").unwrap_or_else(|| "/usr/bin:/bin".to_owned())),
        ("PYTHONPATH".to_owned(), format!("{}:{}", *MYKG_SITE_DIR, site.path())),
        ("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned()),
    ]);
    let mut argv = vec!["-s", "-c", script];
    argv.extend(args.iter().map(String::as_str));
    exec_file("python3", &argv, ExecFileOptions { env: Some(env), ..ExecFileOptions::default() }).promise().await
}
fn output_of(output: Result<ExecOutput>) -> Value {
    json::parse(&output.unwrap().stdout).unwrap()
}
/// TS skips the patch's tests on a host without python3.
async fn has_python() -> bool {
    let has = exec_file("python3", &["-c", "pass"], ExecFileOptions::default()).promise().await.is_ok();
    if !has {
        eprintln!("skipped: python3 is not available here");
    }
    has
}

/// resolves each document's edges through that document's own nodes, not the last document's local ids
#[rt::test]
async fn patch_resolves_edges_through_the_documents_own_nodes() {
    if !has_python().await {
        return;
    }
    let site = fake_mykg("0.4.10");
    // myKG 0.4.10's assign_stable_ids, as it is (one id map for every document).
    site.write(
        "mykg/assembler.py",
        r#"import logging
from copy import deepcopy
log = logging.getLogger('assembler')
def _coerce_attr(val): return val if isinstance(val, dict) else {'value': val}
def _stable_id(node_type, name_value): return node_type.lower() + '-' + name_value.lower().replace(' ', '-')
def assign_stable_ids(raw):
    updated = deepcopy(raw)
    global_id_map = {}
    for file_data in updated.values():
        for node in file_data['nodes']:
            new_id = _stable_id(node['type'], node['attributes']['name']['value'])
            global_id_map[node['id']] = new_id
            node['id'] = new_id
    for file_data in updated.values():
        for edge in file_data['edges']:
            edge['from'] = global_id_map.get(edge['from'], edge['from'])
            edge['to'] = global_id_map.get(edge['to'], edge['to'])
    return updated
"#,
    );
    let doc = |agreement: &str, party: &str| {
        json!({
            "nodes": [
                { "id": "agreement-nda", "type": "NDA", "attributes": { "name": { "value": agreement } } },
                { "id": "org-1", "type": "Org", "attributes": { "name": { "value": party } } },
            ],
            "edges": [{ "from": "org-1", "to": "agreement-nda", "type": "party_to" }],
        })
    };
    let raw = json!({ "a.md": doc("NDA KPMG", "KPMG"), "b.md": doc("NDA HashtagFox", "HashtagFox") });
    let script = r#"import json, sys, mykg.assembler as a; out = a.assign_stable_ids(json.loads(sys.argv[1])); print(json.dumps({k: v["edges"] for k, v in out.items()}))"#;
    assert_eq!(
        output_of(python(&site, script, &[json::stringify(&raw)]).await),
        json!({
            "a.md": [{ "from": "org-kpmg", "to": "nda-nda-kpmg", "type": "party_to" }],
            "b.md": [{ "from": "org-hashtagfox", "to": "nda-nda-hashtagfox", "type": "party_to" }],
        })
    );
}

/// unifies a concept across types the schema relates, made-up types, accents and spacing, when the assemble step runs
#[rt::test]
async fn patch_unifies_a_concept_across_related_types() {
    if !has_python().await {
        return;
    }
    let site = fake_mykg("0.4.10");
    site.write(
        "mykg/assembler.py",
        r#"import logging
log = logging.getLogger('assembler')
def _coerce_attr(val): return val if isinstance(val, dict) else {'value': val}
def _stable_id(node_type, name_value): return node_type.lower() + '-' + '-'.join(name_value.lower().split())
def assign_stable_ids(raw): raise RuntimeError('myKG assigned the ids itself')
"#,
    );
    site.write("mykg/steps/__init__.py", "");
    site.write(
        "mykg/steps/step_assemble.py",
        "from mykg.assembler import assign_stable_ids\ndef run_assemble(ctx): return assign_stable_ids(ctx.raw)\n",
    );
    let schema = json!({ "concepts": [
        { "type": "Organization", "parent": null },
        { "type": "Company", "parent": "Organization" },
        { "type": "Person", "parent": null },
        { "type": "Agreement", "parent": null },
        { "type": "ServicesAgreement", "parent": "Agreement" },
    ] });
    let node = |id: &str, r#type: &str, name: &str| json!({ "id": id, "type": r#type, "attributes": { "name": { "value": name } } });
    let raw = json!({
        "a.md": {
            "nodes": [
                node("org-1", "Organization", "Newry Global Media"),
                node("p-1", "Person", "Isabel García"),
                node("ag-1", "ServiceAgreement", "Contrato X"),
            ],
            "edges": [],
        },
        "b.md": {
            "nodes": [node("c-1", "Company", "Newry Global Media"), node("p-1", "Person", "IsabelGarcia"), node("p-2", "Person", "Isabel Garcia")],
            "edges": [],
        },
    });
    let script = "import json, sys, tempfile, pathlib, types
import mykg.steps.step_assemble as step
d = pathlib.Path(tempfile.mkdtemp()); (d / 'schema.json').write_text(sys.argv[2])
out = step.run_assemble(types.SimpleNamespace(intermediate_dir=d, raw=json.loads(sys.argv[1])))
print(json.dumps({k: [[n['id'], n['type']] for n in v['nodes']] for k, v in out.items()}))";
    assert_eq!(
        output_of(python(&site, script, &[json::stringify(&raw), json::stringify(&schema)]).await),
        json!({
            "a.md": [
                ["company-newry-global-media", "Company"],
                ["person-isabel-garcia", "Person"],
                ["servicesagreement-contrato-x", "ServicesAgreement"],
            ],
            "b.md": [["company-newry-global-media", "Company"], ["person-isabel-garcia", "Person"], ["person-isabel-garcia", "Person"]],
        })
    );
}

/// keeps concepts apart that differ only in letters outside a-z or in the sign a name ends with
#[rt::test]
async fn patch_keeps_concepts_of_other_scripts_apart() {
    if !has_python().await {
        return;
    }
    let site = fake_mykg("0.4.10");
    // myKG 0.4.10's ids: a name's letters outside a-z are dropped.
    site.write(
        "mykg/ids.py",
        r#"import re
def stable_id(node_type, name):
    cleaned = re.sub(r'[^a-z0-9\s]', '', re.sub(r'\s+', ' ', name.strip().lower()))
    return re.sub(r'[^a-z0-9]', '', node_type.lower()) + '-' + re.sub(r'\s+', '-', cleaned.strip())
"#,
    );
    site.write(
        "mykg/assembler.py",
        r#"import logging
from mykg.ids import stable_id as _ids_stable_id
log = logging.getLogger('assembler')
def _coerce_attr(val): return val if isinstance(val, dict) else {'value': val}
def _stable_id(node_type, name_value): return _ids_stable_id(node_type, name_value)
def assign_stable_ids(raw): raise RuntimeError('myKG assigned the ids itself')
"#,
    );
    let doc = |nodes: &[(&str, &str)]| {
        let node = |(i, (r#type, name)): (usize, &(&str, &str))| json!({ "id": format!("n-{i}"), "type": r#type, "attributes": { "name": { "value": name } } });
        json!({ "nodes": nodes.iter().enumerate().map(node).collect::<Vec<_>>(), "edges": [] })
    };
    let raw = json!({
        "a.md": doc(&[("Person", "王伟"), ("Person", "Иван Петров"), ("Tool", "C"), ("Tool", "Isabel García")]),
        "b.md": doc(&[("Person", "李娜"), ("Person", "王伟"), ("Tool", "C++"), ("Tool", "C#"), ("Tool", "ガス"), ("Tool", "カス")]),
    });
    let script = r#"import json, sys, mykg.assembler as a; out = a.assign_stable_ids(json.loads(sys.argv[1])); print(json.dumps([[n["id"], n["attributes"]["name"]["value"]] for v in out.values() for n in v["nodes"]]))"#;
    let nodes = output_of(python(&site, script, &[json::stringify(&raw)]).await);
    let column = |at: usize| -> Vec<&str> { nodes.as_array().unwrap().iter().map(|node| node[at].as_str().unwrap()).collect() };
    let (ids, names) = (column(0), column(1));
    assert_eq!(names, ["王伟", "Иван Петров", "C", "Isabel García", "李娜", "王伟", "C++", "C#", "ガス", "カス"], "no name is another's");
    assert_eq!(ids.iter().collect::<std::collections::BTreeSet<_>>().len(), 9);
    assert_eq!(ids[0], ids[5], "one concept in two documents keeps one id");
    assert_eq!([ids[2], ids[3]], ["tool-c", "tool-isabel-garcia"], "a Latin name keeps myKG's id");
}

/// asks name normalization's batches at once on myKG 0.4.10, with its labels, and merges them as its loop did; another version is left alone
#[rt::test]
async fn patch_asks_the_normalization_batches_at_once() {
    if !has_python().await {
        return;
    }
    let normalize = "import json, mykg.name_normalizer as n; m, e = n.run_name_normalization({'A': ['a', 'b'], 'B': ['c', 'd'], 'C': ['e', 'f'], 'D': ['g']}, None); print(json.dumps({'map': m, 'errors': e, 'calls': sorted(n.calls)}))";
    assert_eq!(
        output_of(python(&fake_mykg("0.4.10"), normalize, &[]).await),
        json!({
            "map": { "A": { "a-alias": "a" }, "B": { "b-alias": "b" }, "C": { "c-alias": "c" } },
            "errors": [],
            "calls": ["normalize_names batch 1/3", "normalize_names batch 2/3", "normalize_names batch 3/3"],
        })
    );
    let other = python(&fake_mykg("0.4.11"), normalize, &[]).await.unwrap_err();
    assert!(other.message().contains("the sequential loop ran"), "{other}");
}
