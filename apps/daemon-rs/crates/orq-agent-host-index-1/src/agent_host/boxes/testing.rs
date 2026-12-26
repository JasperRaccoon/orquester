//! Port of apps/daemon/src/agent-host/boxes/testing.ts
//!
//! Agent host: test doubles for agent CLIs in boxes.
//!
//! - [`reattachable_box_connection`]: `local_box_connection()` plus what it does not model, a detached process surviving a dropped link and
//!   a reattach from a byte offset (the protocol's own semantics).
//! - [`redirected_box_connection`]: every box file write lands under a temp root, recorded, so a test of "copied into the box at its mapped
//!   path" never touches the real path.
//! - [`rooted_reads_box_connection`]: the box's file reads see a temp root: the box's own files, apart from this machine's same paths (a box
//!   project's host directory is an empty stub).
//! - [`recording_tokens`] / [`recording_sync`]: the broker and the sync seams, recording.
//! - [`write_replay_peer`]: a stdio peer that answers each request with the frames a recorded provider fixture shows after that request
//!   (`apps/daemon/test/fixtures/<provider>/`), so a box launch test is tied to observed frames.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_host_boxes_1::agent_host::boxes::daemon_client::{BoxSyncClient, BoxTokenSource};
use orq_agent_host_support_1::agent_host::host_protocol::BoxTokenRequest;
use orq_api_5::api_pkg::{BoxAgentCapability, BoxChannelSpec, BoxDetachedProcInfo, BoxNic, BoxPathMap, BoxSysInfo};
use orq_boxes_1::boxes::contracts::{
    AgentTokenGrant, BoxConnection, BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcess, BoxReadFileOptions,
    BoxReadTarOptions, BoxRequestOptions, BoxSyncScope, BoxTranscriptRequest, BoxWriteFileOptions, BoxWriteTarOptions,
};
use orq_boxes_client_1::boxes::testing::{LocalBoxConnection, LocalBoxConnectionOptions};
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::stream::{Duplex, Readable};
use rt::{Promise, Result};
use serde::Serialize;
use serde_json::Value;
use std::cell::RefCell;
use std::ops::Deref;
use std::rc::Rc;

/// TS's `Object.assign(Object.create(base), { … })`: a [`BoxConnection`] that is `self.base` but for the four methods given.
macro_rules! box_connection_over_base {
    ($name:ty { $($methods:tt)* }) => {
        #[async_trait(?Send)]
        impl BoxConnection for $name {
            fn box_id(&self) -> &str {
                self.base.box_id()
            }
            fn sys(&self) -> Rc<BoxSysInfo> {
                self.base.sys()
            }
            fn paths(&self) -> BoxPathMap {
                self.base.paths()
            }
            fn connected(&self) -> bool {
                self.base.connected()
            }
            fn agent_version(&self) -> String {
                self.base.agent_version()
            }
            fn capabilities(&self) -> Vec<BoxAgentCapability> {
                self.base.capabilities()
            }
            fn ssh_host_key(&self) -> Option<String> {
                self.base.ssh_host_key()
            }
            fn nics(&self) -> Option<Vec<BoxNic>> {
                self.base.nics()
            }
            fn detached_procs(&self) -> Vec<BoxDetachedProcInfo> {
                BoxConnection::detached_procs(&*self.base)
            }
            async fn request_raw(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
                self.base.request_raw(method, params, options).await
            }
            fn exec(&self, options: BoxExecOptions) -> Result<Rc<dyn BoxProcess>> {
                self.base.exec(options)
            }
            fn attach(&self, proc_id: &str, from_offset: i64) -> Result<Rc<dyn BoxProcess>> {
                self.base.attach(proc_id, from_offset)
            }
            async fn open_tcp(&self, port: u16, host: Option<&str>) -> Result<Duplex> {
                self.base.open_tcp(port, host).await
            }
            async fn forward_to_host(&self, box_port: u16, options: BoxForwardToHostOptions) -> Result<Rc<dyn BoxHostForward>> {
                self.base.forward_to_host(box_port, options).await
            }
            async fn open_channel(&self, spec: BoxChannelSpec) -> Result<Duplex> {
                self.base.open_channel(spec).await
            }
            async fn read_tar(&self, path: &str, options: BoxReadTarOptions) -> Result<Readable> {
                self.base.read_tar(path, options).await
            }
            async fn write_tar(&self, path: &str, tar: Readable, options: BoxWriteTarOptions) -> Result<()> {
                self.base.write_tar(path, tar, options).await
            }
            fn on_event(&self, name: &str, listener: Rc<dyn Fn(&Value)>) -> Subscription {
                self.base.on_event(name, listener)
            }
            fn on_status(&self, listener: Rc<dyn Fn(bool)>) -> Subscription {
                self.base.on_status(listener)
            }
            $($methods)*
        }
    };
}

// Detach and reattach

/// One `attach` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxAttachCall {
    pub proc_id: String,
    pub from_offset: i64,
}

/// How [`ReattachableBoxConnection::restart_agent`] leaves its detached processes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartAgentMode {
    /// As an `orq-agent` that records them (`procstate.go`): listed as ended and `lost` with the reason, an attach refused with `LOST`.
    Lose,
    /// As one that does not: no trace of them.
    Forget,
    /// Listed as ended with neither an exit code nor a signal (an `orq-agent` that could not tell how it ended), and an attach replays that.
    Unrecorded,
}

/// A [`LocalBoxConnection`] (reached by deref) whose `exec`, `attach` and `request` model detached processes. They are replaced on the
/// double itself, so a test can still replace any method: `connection.exec.replace(..)`.
pub struct ReattachableBoxConnection {
    base: Rc<LocalBoxConnection>,
    attaches: Rc<RefCell<Vec<BoxAttachCall>>>,
    releases: Rc<RefCell<Vec<String>>>,
}
impl Deref for ReattachableBoxConnection {
    type Target = LocalBoxConnection;
    fn deref(&self) -> &LocalBoxConnection {
        &self.base
    }
}
impl ReattachableBoxConnection {
    /// The link drops: every attached detached process emits `detached`; the processes run on.
    pub fn drop_link(&self) {
        todo!()
    }
    /// The link is back.
    pub fn restore_link(&self) {
        todo!()
    }
    /// `attach` calls made, for assertions.
    pub fn attaches(&self) -> Vec<BoxAttachCall> {
        self.attaches.borrow().clone()
    }
    /// Detached processes released (`proc.release` of an ended one), in order.
    pub fn releases(&self) -> Vec<String> {
        self.releases.borrow().clone()
    }
    /// Resolves once a detached process's whole output so far satisfies `predicate` (attached or not). Listens from the call on.
    pub fn output_seen(&self, proc_id: &str, predicate: impl Fn(&str) -> bool + 'static) -> Promise<()> {
        todo!()
    }
    /// SIGKILL every process this double started (a test's cleanup).
    pub async fn kill_all(&self) {
        todo!()
    }
    /// `orq-agent` restarts in the box while the link is down; its detached processes end. `reason`: of [`RestartAgentMode::Lose`]; `None`:
    /// `orq-agent restarted in the box; it was stopped`.
    pub async fn restart_agent(&self, mode: RestartAgentMode, reason: Option<&str>) {
        todo!()
    }
}
box_connection_over_base!(ReattachableBoxConnection {
    async fn request_value(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        self.base.request_value(method, params, options).await
    }
    async fn read_file(&self, path: &str, options: BoxReadFileOptions) -> Result<Readable> {
        self.base.read_file(path, options).await
    }
    async fn write_file(&self, path: &str, data: BoxFileData, options: BoxWriteFileOptions) -> Result<()> {
        self.base.write_file(path, data, options).await
    }
});

/// A connection to this machine whose detached processes outlive a dropped link.
pub fn reattachable_box_connection(options: LocalBoxConnectionOptions) -> Rc<ReattachableBoxConnection> {
    todo!()
}

// File writes into the "box", redirected

/// What [`redirected_box_connection`] makes.
pub struct RedirectedBoxConnection {
    base: Rc<dyn BoxConnection>,
    root: String,
    writes: RefCell<Vec<String>>,
}
impl RedirectedBoxConnection {
    /// Every box path written, in order.
    pub fn writes(&self) -> Vec<String> {
        self.writes.borrow().clone()
    }
    /// Where a box path's bytes landed.
    pub fn local_path_of(&self, box_path: &str) -> String {
        todo!()
    }
}
box_connection_over_base!(RedirectedBoxConnection {
    async fn request_value(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        self.base.request_value(method, params, options).await
    }
    async fn read_file(&self, path: &str, options: BoxReadFileOptions) -> Result<Readable> {
        self.base.read_file(path, options).await
    }
    async fn write_file(&self, path: &str, data: BoxFileData, options: BoxWriteFileOptions) -> Result<()> {
        todo!()
    }
});

/// A connection whose file writes land under `root` (box path → `root` + the path, separators normalised).
pub fn redirected_box_connection(base: Rc<dyn BoxConnection>, root: &str) -> Rc<RedirectedBoxConnection> {
    Rc::new(RedirectedBoxConnection {
        base,
        root: root.to_owned(),
        writes: RefCell::default(),
    })
}

struct RootedReadsBoxConnection {
    base: Rc<dyn BoxConnection>,
    root: String,
}
box_connection_over_base!(RootedReadsBoxConnection {
    async fn request_value(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        todo!()
    }
    async fn read_file(&self, path: &str, options: BoxReadFileOptions) -> Result<Readable> {
        todo!()
    }
    async fn write_file(&self, path: &str, data: BoxFileData, options: BoxWriteFileOptions) -> Result<()> {
        self.base.write_file(path, data, options).await
    }
});

/// A connection whose file reads (`fs.stat`, `fs.readdir`, `read_file`) see `root` + the box path.
pub fn rooted_reads_box_connection(base: Rc<dyn BoxConnection>, root: &str) -> Rc<dyn BoxConnection> {
    Rc::new(RootedReadsBoxConnection { base, root: root.to_owned() })
}

// The broker and the sync seams

/// A token broker that records what it is asked.
pub struct RecordingTokens {
    pub requests: RefCell<Vec<BoxTokenRequest>>,
    /// The grant the next requests answer.
    pub grant: RefCell<AgentTokenGrant>,
}
#[async_trait(?Send)]
impl BoxTokenSource for RecordingTokens {
    async fn get_token(&self, request: &BoxTokenRequest, _signal: Option<&AbortSignal>) -> Result<AgentTokenGrant> {
        self.requests.borrow_mut().push(request.clone());
        Ok(self.grant.borrow().clone())
    }
}

/// A broker that answers `grant`.
pub fn recording_tokens(grant: AgentTokenGrant) -> Rc<RecordingTokens> {
    Rc::new(RecordingTokens {
        requests: RefCell::default(),
        grant: RefCell::new(grant),
    })
}

/// One call on [`RecordingSync`].
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedSyncCall {
    /// TS's method name: `ensureSynced`, `pushForResume`, `pullAfterTurn`, `turnEnded`, `turnStarted`.
    pub op: &'static str,
    pub box_id: String,
    /// The scope or request as JSON, or the thread id.
    pub detail: Value,
}

/// The sync seams, recording.
#[derive(Default)]
pub struct RecordingSync {
    pub calls: RefCell<Vec<RecordedSyncCall>>,
}
impl RecordingSync {
    fn record(&self, op: &'static str, box_id: &str, detail: Value) -> Result<()> {
        self.calls.borrow_mut().push(RecordedSyncCall {
            op,
            box_id: box_id.to_owned(),
            detail,
        });
        Ok(())
    }
}
#[async_trait(?Send)]
impl BoxSyncClient for RecordingSync {
    async fn ensure_synced(&self, box_id: &str, scope: &BoxSyncScope, _signal: Option<&AbortSignal>) -> Result<()> {
        self.record("ensureSynced", box_id, rt::json::to_value(scope))
    }
    async fn push_for_resume(&self, box_id: &str, request: &BoxTranscriptRequest, _signal: Option<&AbortSignal>) -> Result<()> {
        self.record("pushForResume", box_id, rt::json::to_value(request))
    }
    async fn pull_after_turn(&self, box_id: &str, request: &BoxTranscriptRequest, _signal: Option<&AbortSignal>) -> Result<()> {
        self.record("pullAfterTurn", box_id, rt::json::to_value(request))
    }
    async fn turn_ended(&self, box_id: &str, thread_id: &str, _signal: Option<&AbortSignal>) -> Result<()> {
        self.record("turnEnded", box_id, thread_id.into())
    }
    async fn turn_started(&self, box_id: &str, thread_id: &str, _signal: Option<&AbortSignal>) -> Result<()> {
        self.record("turnStarted", box_id, thread_id.into())
    }
}

/// Sync seams that do nothing but record.
pub fn recording_sync() -> Rc<RecordingSync> {
    Rc::new(RecordingSync::default())
}

// A fixture replay peer

/// What a replay peer does beyond its fixture.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayPeerExtras {
    /// Answers for methods the fixture never shows (`account/login/start` …), by method.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub results: Option<IndexMap<String, Value>>,
    /// Frames to send right after answering `method` (server requests or notifications).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<IndexMap<String, Vec<Value>>>,
    /// What `<peer> --version` prints (a launch's version probe).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// What `<peer> inspect --json` prints (Grok's own inventory).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspect: Option<Value>,
}

/// [`write_replay_peer`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayPeer {
    /// The executable (any argv: it reads the config beside itself).
    pub bin: String,
    /// Every frame it received, one JSON per line.
    pub log_path: String,
    pub dir: String,
}

const REPLAY_PEER_SOURCE: &str = r#"#!/usr/bin/env node
// Generated by agent-host/boxes/testing.ts: answers each request with the frames a recorded
// fixture shows after the same request; logs everything it receives.
import { appendFileSync, readFileSync } from "node:fs";
const config = JSON.parse(readFileSync(new URL("./config.json", import.meta.url), "utf8"));
if (process.argv.includes("--version")) {
  process.stdout.write((config.version ?? "replay-peer 0.0.0") + "\n");
  process.exit(0);
}
if (process.argv[2] === "inspect") {
  process.stdout.write(JSON.stringify(config.inspect ?? {}) + "\n");
  process.exit(0);
}
const frames = readFileSync(config.fixture, "utf8").split("\n").filter((l) => l.trim().length > 0).map((l) => JSON.parse(l));
const log = (record) => { try { appendFileSync(config.logPath, JSON.stringify(record) + "\n"); } catch {} };
const send = (frame) => process.stdout.write(JSON.stringify(frame) + "\n");
let cursor = 0;
let serverId = 1000;
const answer = (frame) => {
  for (let i = cursor; i < frames.length; i += 1) {
    const f = frames[i];
    if (f.dir !== "send" || f.frame.method !== frame.method) continue;
    cursor = i + 1;
    for (let j = cursor; j < frames.length && frames[j].dir !== "send"; j += 1) {
      if (frames[j].dir !== "recv") continue;
      const out = { ...frames[j].frame };
      if (out.id !== undefined && out.method === undefined && out.id === f.frame.id) out.id = frame.id;
      send(out);
    }
    return true;
  }
  return false;
};
let buffer = "";
process.stdin.on("data", (chunk) => {
  buffer += chunk.toString("utf8");
  let index;
  while ((index = buffer.indexOf("\n")) !== -1) {
    const line = buffer.slice(0, index).trim();
    buffer = buffer.slice(index + 1);
    if (line.length === 0) continue;
    const frame = JSON.parse(line);
    log(frame);
    if (frame.method === undefined) continue;
    if (!answer(frame) && frame.id !== undefined) {
      if (config.results && Object.prototype.hasOwnProperty.call(config.results, frame.method)) {
        send({ id: frame.id, result: config.results[frame.method] });
      } else {
        send({ id: frame.id, error: { code: -32601, message: "Method not found: " + frame.method } });
      }
    }
    for (const extra of (config.after && config.after[frame.method]) || []) {
      send(extra.method !== undefined && extra.id === "next" ? { ...extra, id: serverId++ } : extra);
    }
  }
});
process.stdin.on("end", () => process.exit(0));
"#;

/// Write the replay peer for the fixture file `fixture` as an executable, in a temp dir of its own.
pub fn write_replay_peer(fixture: &str, extras: ReplayPeerExtras) -> Result<ReplayPeer> {
    todo!()
}
