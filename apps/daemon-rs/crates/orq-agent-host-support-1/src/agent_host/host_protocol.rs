//! Port of apps/daemon/src/agent-host/host-protocol.ts
//!
//! The daemon ↔ host protocol (spec §3.1, §6, §8). The host serves a small HTTP-over-unix-socket API at
//! `<appdir>/daemon/agent-host.sock`; the daemon proxies every `/api/sessions/:id/*` chat route onto it, and nothing here is
//! ever reachable from a browser. Both sides import this module, so a route name or a header can only be changed in one place.
//!
//! In Rust: `agentHostRoutes` is the module [`agent_host_routes`], `daemonRoutesForHost` the module [`daemon_routes_for_host`]
//! and `AGENT_HOST_ENV` a struct constant. The host checks request fields itself and names the bad one, so the request bodies
//! read tolerantly: a field of the wrong shape reads as absent, or, where "unreadable" must not pass for "absent" (`profile`,
//! `box`, `resume`), as its `Default`, which the host's own parser refuses.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BOX_WINDOWS_PATH_PREFIX, BoxArch, BoxOs, BoxPathMap, BoxSysInfo};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHomeKind, ForkHandoffSummary, Skill, SlashCommand, ThreadForkStrategy, ThreadForkTarget, ThreadHead, ThreadLineage, parse_thread_lineage,
};
use orq_boxes_1::boxes::contracts::{BoxAgentId, BoxSyncScope, SessionToolingContribution};
use rt::uri::encode_uri_component;
use serde::de::{DeserializeOwned, Deserializer, Error as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Re-exported so the daemon and the host resolve the socket and the token from one import rather than two.
pub use orq_config_3::config_pkg::{agent_host_socket_path, agent_host_token_path};

// Tolerant fields

/// `x?: T | null`: absent and a wrong shape are `None`, `null` is `Some(None)`.
fn nullable<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Null => Some(None),
        value => serde_json::from_value(value).ok().map(Some),
    })
}
/// `x?: T | null` whose wrong shape must not pass for absent: it is `Some(Some(T::default()))`.
fn nullable_or_default<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Ok(Some(present_or_default(d)?))
}
/// `x?: T` whose wrong shape must not pass for absent: it is `Some(T::default())`. `null` is `None`.
fn present_or_default<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(d: D) -> Result<Option<T>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Null => None,
        value => Some(serde_json::from_value(value).unwrap_or_default()),
    })
}
/// `home`: `system` or `account`, any other spelling is none.
fn home_kind<'de, D: Deserializer<'de>>(d: D) -> Result<Option<AccountHomeKind>, D::Error> {
    Ok(Value::deserialize(d)?.as_str().and_then(AccountHomeKind::from_name))
}
fn known_home_kind<'de, D: Deserializer<'de>>(d: D) -> Result<AccountHomeKind, D::Error> {
    home_kind(d)?.ok_or_else(|| D::Error::custom("home must be system or account"))
}
/// `x?: Record<string, string>`: entries that are no string are dropped.
fn string_map<'de, D: Deserializer<'de>>(d: D) -> Result<Option<IndexMap<String, String>>, D::Error> {
    let Value::Object(map) = Value::deserialize(d)? else { return Ok(None) };
    Ok(Some(map.into_iter().filter_map(|(key, value)| if let Value::String(value) = value { Some((key, value)) } else { None }).collect()))
}
/// `x?: T[]`: entries of the wrong shape are dropped, so one of them never empties the list.
fn list<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Vec<T>>, D::Error> {
    let Value::Array(list) = Value::deserialize(d)? else { return Ok(None) };
    Ok(Some(list.into_iter().filter_map(|value| serde_json::from_value(value).ok()).collect()))
}
/// A box's `sys`. [`BoxSysInfo`] reads an odd field as a Linux x64 machine's: an operating system or architecture this build does not
/// know must refuse the box instead, and a missing shell is its system's own.
fn box_sys<'de, D: Deserializer<'de>>(d: D) -> Result<BoxSysInfo, D::Error> {
    let value = Value::deserialize(d)?;
    let known = |key: &str, known: fn(&Value) -> bool| value.get(key).is_some_and(known);
    if !known("os", |os| BoxOs::from_value(os).is_some()) || !known("arch", |arch| BoxArch::from_value(arch).is_some()) {
        return Err(D::Error::custom("not a box this build knows"));
    }
    let has_shell = known("shell", Value::is_string);
    let mut sys: BoxSysInfo = serde_json::from_value(value).map_err(D::Error::custom)?;
    if !has_shell {
        sys.shell = if sys.os == BoxOs::Win32 { "powershell.exe" } else { "/bin/sh" }.to_owned();
    }
    Ok(sys)
}
/// A box's `paths`: a Windows map without its prefix has the usual one; any other kind is not guessed at.
fn box_paths<'de, D: Deserializer<'de>>(d: D) -> Result<BoxPathMap, D::Error> {
    let mut value = Value::deserialize(d)?;
    if value.get("kind").is_some_and(|kind| kind == "windows-prefix") && !value.get("prefix").is_some_and(Value::is_string) {
        value["prefix"] = BOX_WINDOWS_PATH_PREFIX.into();
    }
    serde_json::from_value(value).map_err(D::Error::custom)
}
/// A box's `tooling`, field by field.
fn box_tooling<'de, D: Deserializer<'de>>(d: D) -> Result<SessionToolingContribution, D::Error> {
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Tooling {
        #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
        path_prepend: Vec<String>,
        #[serde(deserialize_with = "string_map")]
        env: Option<IndexMap<String, String>>,
        #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
        node_require: Vec<String>,
    }
    let Tooling { path_prepend, env, node_require } = rt::serde_ext::lenient(d)?;
    Ok(SessionToolingContribution { path_prepend, env: env.unwrap_or_default(), node_require })
}
/// `lineage`, through the parser every reader of one uses.
fn lineage<'de, D: Deserializer<'de>>(d: D) -> Result<Option<ThreadLineage>, D::Error> {
    Ok(parse_thread_lineage(&Value::deserialize(d)?))
}

/// Bumped whenever the daemon ↔ host wire changes. Boot sequence, after `sessions.reattach()` (§3.1):
/// 1. probe the socket with the token;
/// 2. healthy and the same version: adopt;
/// 3. healthy but a version mismatch (after a deploy): adopt, then restart the host as soon as no thread has an active turn;
/// 4. the socket answers but rejects the token: a foreign process. Log an error, **never kill or adopt**;
/// 5. nothing answers: spawn, poll readiness, then adopt.
pub const AGENT_HOST_PROTOCOL_VERSION: i64 = 1;

/// The tmux service session the host runs in, like the other `orqsvc-*` service sessions (§3.1).
pub const AGENT_HOST_SERVICE_SESSION: &str = "orqsvc-agent-host";

/// Host updates (spec 2026-11-01 P2.2): the tmux service session of host `generation`. Generation 0 is
/// [`AGENT_HOST_SERVICE_SESSION`], so a host started before generations existed stays adoptable.
pub fn agent_host_service_session(generation: i64) -> String {
    if generation == 0 { AGENT_HOST_SERVICE_SESSION.to_owned() } else { format!("{AGENT_HOST_SERVICE_SESSION}-{generation}") }
}

/// The type of [`AGENT_HOST_ENV`]: variable names.
#[derive(Clone, Copy, Debug)]
pub struct AgentHostEnv {
    /// The socket to listen on (already set for every host).
    pub socket: &'static str,
    /// The 0600 token file for this generation (`agent_host_token_path(appdir, generation)`).
    pub token_path: &'static str,
    /// This host's generation, a non-negative integer.
    pub generation: &'static str,
    /// The `{ "threadIds": string[] }` file naming threads other live hosts own (`agent_host_foreign_threads_path`). Set ⇒ the
    /// file must be readable, or the host refuses to boot.
    pub foreign_threads: &'static str,
}

/// Host updates (spec 2026-11-01 P2.3 R15): the environment a host boots with. Without the generation variables a host is
/// generation 0 with no foreign threads, as before generations.
pub const AGENT_HOST_ENV: AgentHostEnv = AgentHostEnv {
    socket: "ORQUESTER_AGENT_HOST_SOCK",
    token_path: "ORQUESTER_AGENT_HOST_TOKEN_PATH",
    generation: "ORQUESTER_AGENT_HOST_GENERATION",
    foreign_threads: "ORQUESTER_AGENT_HOST_FOREIGN_THREADS",
};

/// Phase 1 (spec 2026-11-01 P1.4 R12): the longest a pending update waits for a busy host to drain.
pub const AGENT_HOST_UPDATE_GRACE_MS: i64 = 10 * 60_000;

/// Phase 2 (P2.4 R30): the longest a host may retire before its remaining threads are moved.
pub const AGENT_HOST_RETIRE_MAX_MS: i64 = 12 * 60 * 60_000;

/// Phase 2 (P2.2): at most this many retiring hosts at once besides the primary.
pub const MAX_RETIRING_HOSTS: usize = 3;

/// Bearer token header. The token file is 0600 and regenerated only when no host is alive.
pub const AGENT_HOST_AUTH_HEADER: &str = "authorization";

/// The value of [`AGENT_HOST_AUTH_HEADER`].
pub fn agent_host_auth_value(token: &str) -> String {
    format!("Bearer {token}")
}

/// The `Host:` value used on unix-socket requests (the authority is meaningless).
pub const AGENT_HOST_HTTP_HOST: &str = "agent-host.localhost";

/// 15 s unref'd health interval with bounded backoff (§3.1).
pub const AGENT_HOST_HEALTH_INTERVAL_MS: i64 = 15_000;

/// The daemon holds this deadline on a replacement host reaching readiness; on failure the old host is left running and the
/// deploy is reported as **not switched** rather than silently half-applied (§8).
pub const AGENT_HOST_PREPARED_TIMEOUT_MS: i64 = 120_000;

/// A restarted host is not a reconnect (§8). The instance id changes on every start and is stamped on the `synchronized` stream
/// frame; a client that reconnects to a different one **re-reads the thread** instead of resuming by sequence.
pub fn new_host_instance_id() -> String {
    let random = rt::num::to_string_radix(rt::num::random(), 36);
    let random = random.get(2..).unwrap_or_default();
    format!("host-{}-{}", rt::num::to_string_radix(rt::time::now_ms() as f64, 36), &random[..random.len().min(8)])
}

fn thread(thread_id: &str) -> String {
    format!("/threads/{}", encode_uri_component(thread_id))
}

/// Every route the host serves. The per-thread ones mirror §6.2 and §6.3 one-for-one: the daemon is a proxy, not a translator,
/// so a command body crosses unchanged.
///
/// Where a doc says "additive": a host that predates the route answers its generic route-miss 404 `THREAD_NOT_FOUND`
/// ("No route for …") until its drain-restart, and [`AGENT_HOST_PROTOCOL_VERSION`] did not move for it.
pub mod agent_host_routes {
    use super::{encode_uri_component, thread};

    macro_rules! thread_routes {
        ($($(#[$meta:meta])* $name:ident = $path:literal;)+) => {
            $($(#[$meta])* pub fn $name(thread_id: &str) -> String {
                format!(concat!("{}", $path), thread(thread_id))
            })+
        };
    }

    /// Readiness. Answered **only after the command gate opens** (§3.1).
    pub const HEALTH: &str = "/health";
    /// Create the thread after the daemon has written the tab record (§6.1).
    pub const CREATE_THREAD: &str = "/threads";
    pub const PROVIDERS: &str = "/providers";
    /// `GET ?q=&limit=&projectPath=` → `ThreadSearchResponse`.
    pub const SEARCH: &str = "/search";
    /// The intentional stop of §3.3: write every continuation marker (a running turn, and a revival for an idle thread whose
    /// subagents or background commands the stop kills), then drain and stop. If the stop is aborted, every marker written for
    /// it is cleared.
    pub const STOP: &str = "/stop";
    /// Agent goals §5.7: `POST` → [`AgentHostHoldGoalsResponse`](super::AgentHostHoldGoalsResponse). A deploy's drain is
    /// waiting, so hold every continuing goal between its turns: a lease, extended by every request to `GOAL_HOLD_LEASE_MS`,
    /// after which the host resumes what it held. Additive.
    pub const HOLD_GOALS: &str = "/goals/hold";
    /// Agent goals §5.7, a legacy handover's other half: `POST`
    /// [`AgentHostResumeGoalSessionsRequest`](super::AgentHostResumeGoalSessionsRequest) →
    /// [`AgentHostResumeGoalSessionsResponse`](super::AgentHostResumeGoalSessionsResponse). Resumes each Codex session WITHOUT a
    /// turn; Codex continues the goal by itself.
    pub const RESUME_GOAL_SESSIONS: &str = "/goals/resume-sessions";
    /// Agent profile §4.8: `POST` → [`AgentHostRecycleOpenCodeResponse`](super::AgentHostRecycleOpenCodeResponse). Stops every
    /// OpenCode server with nothing running and recycles each busy one once it goes idle, since `opencode serve` caches its
    /// global config for its whole life. Additive.
    pub const RECYCLE_IDLE_OPEN_CODE: &str = "/opencode/recycle-idle";
    /// Agent Profiles (spec 2026-10-18 §6.5): `GET` → [`AgentHostProfileLeasesResponse`](super::AgentHostProfileLeasesResponse),
    /// the prepared directories this host's live provider sessions (and the starts in flight) launched from: never deleted by
    /// the daemon. Additive: on its 404 the daemon treats every lease as unknown.
    pub const PROFILE_LEASES: &str = "/profiles/leases";
    /// Host updates (spec 2026-11-01 P2.3 R18): `POST` (no body) → [`RetireHostResponse`](super::RetireHostResponse). The host
    /// keeps only threads with live work, releases every other one, refuses new threads with 409 `HOST_RETIRING`, and stops
    /// writing shared caches. Repeatable. Capability `retire`.
    pub const RETIRE: &str = "/retire";
    /// Host updates (P2.3 R21): `POST` (no body) → [`RetireHostResponse`](super::RetireHostResponse). Undoes a retire when the
    /// replacement host failed to start; called only before any other host adopted a released thread. Capability `retire`.
    pub const UNRETIRE: &str = "/unretire";

    thread_routes! {
        /// `DELETE`.
        delete_thread = "";
        /// The §6.1 rename; appends `thread.meta-updated`.
        update_thread = "";
        /// §3.4's account switch, not a §6.2 command route: the daemon validates the account and prepares the home first, so the
        /// host is handed a resolved identity.
        set_thread_identity = "/identity";
        /// `POST` [`AppendThreadNoticeRequest`](super::AppendThreadNoticeRequest) → `{seq}`: a `runtime.warning` row on the
        /// thread's timeline. Receipt-tracked by `commandId`. Daemon-only. Additive.
        notice = "/notice";
        /// Thread lineage (spec 2026-10-14 §6): `POST` [`ForkHostThreadRequest`](super::ForkHostThreadRequest) on the PARENT →
        /// [`ForkHostThreadResponse`](super::ForkHostThreadResponse). Additive.
        fork_thread = "/fork";

        // §6.2 commands, one route per command.
        turn = "/turn";
        interrupt = "/interrupt";
        approval = "/approval";
        answer = "/answer";
        dismiss = "/dismiss";
        revert = "/revert";
        compact = "/compact";
        background = "/background";
        /// Stop one live task (`TaskStopCommandBody`). Additive: an older host reports no `supportsTaskStop` either.
        task_stop = "/task/stop";
        mode = "/mode";
        session_stop = "/session/stop";

        // §6.3 reads.
        read = "/thread";
        /// `GET ?replyChars=` → `ThreadHeadResponse`: the thread's head over the in-memory fold. Additive: the daemon then reads
        /// [`read`] and derives the same head itself.
        head = "/head";
        events = "/events";
        /// `POST` `AgentRowsRequest` → `AgentRowsResponse`: write ONE `agent-rows` frame into the open `/events` stream the
        /// body's `streamId` names, in order with its live events. 404 `STREAM_NOT_FOUND` when none is open. Additive.
        agent_rows = "/agent-rows";
        /// `GET ?before=<cursor>&turns=<n>` → `ThreadHistoryPage`, or 503 `INDEX_UNAVAILABLE`.
        history = "/history";
        /// `GET ?before=<cursor>&limit=<n>` → `ThreadPromptsResponse`: the thread's own prompts, newest first; 200 `indexed:
        /// false` when the index cannot list it whole, 503 `INDEX_UNAVAILABLE` when a read failed. Additive.
        prompts = "/prompts";
        /// `GET` → [`HostThreadCatalogResponse`](super::HostThreadCatalogResponse): what the thread's LIVE provider session
        /// loaded. Additive: a 404 reads as "no live report".
        catalog = "/catalog";
        /// Unified MCP design 2026-10-15 §9.3/§9.4: `POST` [`SessionToolsRefreshRequest`](super::SessionToolsRefreshRequest) →
        /// [`SessionToolsRefreshResponse`](super::SessionToolsRefreshResponse), the thread's NEW manifest. Additive: the change
        /// then applies whenever the thread's session next starts.
        session_tools_refresh = "/session-tools/refresh";
        /// Host updates (P2.3 R17): `POST` (no body) → [`AdoptThreadResponse`](super::AdoptThreadResponse). Takes in a thread
        /// another host released (or a dead host owned) exactly as boot does. Idempotent. Capability `retire`.
        adopt = "/adopt";
    }

    pub fn turn_diff(thread_id: &str, turn_count: i64) -> String {
        format!("{}/turns/{turn_count}/diff", thread(thread_id))
    }
    pub fn item(thread_id: &str, item_id: &str) -> String {
        format!("{}/items/{}", thread(thread_id), encode_uri_component(item_id))
    }
    /// `GET` → `ThreadItemOutputResponse`: the streamed output of the tool call the item belongs to; with `?offset=&maxBytes=`,
    /// `ThreadItemOutputWindowResponse`. 404 `ITEM_NOT_FOUND` when the item names no call. Additive: a host that predates
    /// windows ignores the query and answers the whole.
    pub fn item_output(thread_id: &str, item_id: &str) -> String {
        format!("{}/output", item(thread_id, item_id))
    }
    pub fn provider_refresh(adapter_id: &str) -> String {
        format!("/providers/{}/refresh", encode_uri_component(adapter_id))
    }
    /// `GET` → `ThreadPromptTextResponse`, one prompt's whole text; 404 `PROMPT_NOT_FOUND` when the index holds the whole thread
    /// and has no such prompt, 503 `INDEX_UNAVAILABLE` whenever it cannot say.
    pub fn prompt_text(thread_id: &str, message_id: &str) -> String {
        format!("{}/prompts/{}", thread(thread_id), encode_uri_component(message_id))
    }
}

/// Routes the agent host calls on the daemon's own unix socket (`ORQUESTER_DAEMON_SOCK`, else `default_socket_path(appdir)`).
/// Registered ONLY on the daemon's unix-socket app, never on remote HTTP, and each one checks the agent-host bearer
/// ([`agent_host_auth_value`]) besides: a session-tool call acts as a thread, and only the host may say which. Each answers 401
/// without that bearer.
///
/// Additive in both directions: a daemon that predates a route answers 404, which the host turns into an error result for the
/// one call; a host that predates it never calls.
pub mod daemon_routes_for_host {
    /// `POST` [`SessionToolCallRequest`](super::SessionToolCallRequest) → 200 with the tool's MCP `CallToolResult` (a tool's own
    /// failure is an `isError` result, still 200); 404 `THREAD_NOT_FOUND` for a thread with no chat tab; 503 while the daemon
    /// cannot run it. The call is cancelled when the host drops the connection.
    pub const SESSION_TOOL_CALL: &str = "/api/agent-host/session-tools/call";
    /// Unified MCP design 2026-10-15 §9.4: `POST` [`SessionToolsManifestRequest`](super::SessionToolsManifestRequest) → 200
    /// [`SessionToolsManifest`](super::SessionToolsManifest); 404 `THREAD_NOT_FOUND` for a thread with no chat tab. On an older
    /// daemon's 404 the host advertises the frozen legacy definitions.
    pub const SESSION_TOOLS_MANIFEST: &str = "/api/agent-host/session-tools/manifest";
    /// Agent Profiles (spec 2026-10-18 §5.6, §6.5): `POST` [`ThreadLaunchProfileRequest`](super::ThreadLaunchProfileRequest) →
    /// 200 [`ThreadLaunchProfileResponse`](super::ThreadLaunchProfileResponse). Asked before EVERY provider-session start of a
    /// thread that names a profile. A refusal (409 `{code, message}`: `PROFILE_NOT_READY`, `PROFILE_UNSUPPORTED_AGENT`,
    /// `PROFILE_NOT_FOUND`, `LAUNCH_UNAVAILABLE`) fails the start with its message. Unreachable, 5xx, or a generic 404: the host
    /// launches from the persisted profile only if its manifest still validates, else the start fails: never Global.
    pub const THREAD_LAUNCH_PROFILE: &str = "/api/agent-host/threads/launch-profile";
    /// boxes (spec 2026-10-19 §7): `POST` [`BoxTokenRequest`](super::BoxTokenRequest) → 200 `AgentTokenGrant`: a short-lived
    /// ACCESS token for one box launch, never a refresh token.
    pub const BOX_TOKEN: &str = "/api/boxes/internal/token";
    /// boxes: `POST` [`BoxSyncRequest`](super::BoxSyncRequest) → 204 (spec 2026-10-19 §8.3, §8.5). A failure answers
    /// `{code, message}`; a daemon that predates an op answers 400 `INVALID_ARGUMENT`, which the host logs and goes on without.
    pub const BOX_SYNC: &str = "/api/agent-host/boxes/sync";
}

/// boxes: the body of [`daemon_routes_for_host::BOX_TOKEN`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxTokenRequest {
    pub box_id: String,
    pub agent: BoxAgentId,
    pub account_id: String,
    /// The token must stay valid at least this long; the broker refreshes on demand otherwise.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub min_valid_seconds: Option<i64>,
    /// The token the CLI was refused with (a Codex refresh request); renewed when still current.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected_access_token: Option<String>,
}

/// boxes: one transcript to push or mirror (`BoxTranscriptSync`'s request; host paths).
pub use orq_boxes_1::boxes::contracts::BoxTranscriptRequest as BoxTranscriptRef;

/// boxes: the body of [`daemon_routes_for_host::BOX_SYNC`]. Every path is a HOST path.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum BoxSyncRequest {
    EnsureSynced { box_id: String, scope: BoxSyncScope },
    PushForResume { box_id: String, transcript: BoxTranscriptRef },
    PullAfterTurn { box_id: String, transcript: BoxTranscriptRef },
    TurnEnded { box_id: String, thread_id: String },
    /// A live turn of the thread started (`BoxConfigSync::turn_started`).
    TurnStarted { box_id: String, thread_id: String },
}

impl BoxSyncRequest {
    /// `request.op`.
    pub fn op(&self) -> &'static str {
        match self {
            BoxSyncRequest::EnsureSynced { .. } => "ensureSynced",
            BoxSyncRequest::PushForResume { .. } => "pushForResume",
            BoxSyncRequest::PullAfterTurn { .. } => "pullAfterTurn",
            BoxSyncRequest::TurnEnded { .. } => "turnEnded",
            BoxSyncRequest::TurnStarted { .. } => "turnStarted",
        }
    }
    /// `request.boxId`.
    pub fn box_id(&self) -> &str {
        match self {
            BoxSyncRequest::EnsureSynced { box_id, .. }
            | BoxSyncRequest::PushForResume { box_id, .. }
            | BoxSyncRequest::PullAfterTurn { box_id, .. }
            | BoxSyncRequest::TurnEnded { box_id, .. }
            | BoxSyncRequest::TurnStarted { box_id, .. } => box_id,
        }
    }
}

/// Body of [`daemon_routes_for_host::THREAD_LAUNCH_PROFILE`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadLaunchProfileRequest {
    pub thread_id: String,
    /// The profile the thread's launch config (else its head) names.
    pub profile_id: String,
    /// The account the thread's HEAD names (`""` = System). The log is the record: the daemon realigns its tab with this and
    /// launches with this account's credentials. Absent from an older host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

/// `GET /threads/:id/catalog` ([`agent_host_routes::catalog`]). `live: false`: no live session reported one (both lists empty).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HostThreadCatalogResponse {
    pub live: bool,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub slash_commands: Vec<SlashCommand>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub skills: Vec<Skill>,
}

/// Why a chat fell back to Global: its profile was deleted. The host writes `notice` as a `runtime.warning` row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostThreadProfileFallback {
    pub previous_profile_id: String,
    pub notice: String,
}

/// The launch a profile thread's next session start uses: the launch fields REPLACE `launch.json`'s, and `profile` is the
/// prepared version to launch from: `None` when the profile was deleted and the interactive chat falls back to Global, in which
/// case `fallback` names the notice the host appends beside the `thread.meta-updated {profileId: ""}` it writes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadLaunchProfileResponse {
    #[serde(deserialize_with = "rt::serde_ext::required_nullable")]
    pub profile: Option<HostThreadProfile>,
    #[serde(default, deserialize_with = "string_map", skip_serializing_if = "Option::is_none")]
    pub launch_env: Option<IndexMap<String, String>>,
    #[serde(default, deserialize_with = "list", skip_serializing_if = "Option::is_none")]
    pub unset_env: Option<Vec<String>>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub home_path: Option<String>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub server_pool: Option<HostThreadServerPool>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub fallback: Option<HostThreadProfileFallback>,
}

rt::string_enum! {
    /// [`SessionToolsManifestRequest::purpose`].
    pub enum SessionToolsManifestPurpose {
        /// A provider session is starting with it.
        Launch = "launch",
        /// A look only (the daemon's own pushes).
        Check = "check",
    }
}

/// Body of [`daemon_routes_for_host::SESSION_TOOLS_MANIFEST`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionToolsManifestRequest {
    pub thread_id: String,
    /// Absent: `launch`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<SessionToolsManifestPurpose>,
}

/// What one provider session of a thread is given (spec §9.4). Provider-neutral: each adapter turns `deny` into its own denial.
/// `tools`, `instructions` and `deny` are required on the wire.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionToolsManifest {
    /// The chat tools to advertise, by bare name (the host filters its static catalog by them).
    pub tools: Vec<String>,
    /// The "Orquester" instruction block for this thread (spec §10, ≤ 2 048 bytes; ≤ 2 304 with the knowledge line).
    pub instructions: String,
    /// MCP server names, as the thread's CLI config names them, to deny in this chat: every one that points at this daemon's
    /// full-trust `/mcp` (spec §12.1).
    pub deny: Vec<String>,
    /// LEGACY: older daemons sent the thread's resolved toolsets; ignored, and no longer sent.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub toolsets: Option<Vec<String>>,
    /// Strictly increasing within one `epoch`: the host ignores a refresh older than the last manifest it applied or launched
    /// with for the thread (`superseded`). Absent from an older daemon: never superseded.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
    /// The daemon process that stamped `seq` (a random id per boot): a new epoch is accepted and restarts the comparison.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub epoch: Option<String>,
}

/// The longest the host takes to answer a refresh: a launch's manifest read it waits for (10 s) plus Claude's bounded re-list
/// wait (5 s).
pub const SESSION_TOOLS_REFRESH_HOST_MAX_MS: i64 = 15_000;

/// The daemon's bound on a refresh push: above the host's, so an answer is never lost to a timeout.
pub const SESSION_TOOLS_REFRESH_TIMEOUT_MS: i64 = SESSION_TOOLS_REFRESH_HOST_MAX_MS + 5_000;

/// Body of `POST /threads/:id/session-tools/refresh`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionToolsRefreshRequest {
    pub manifest: SessionToolsManifest,
}

rt::string_enum! {
    /// [`SessionToolsRefreshResponse::applied`]: what a refresh did.
    pub enum SessionToolsRefreshApplied {
        /// The running session's list was replaced and the provider told (`list_changed`).
        Live = "live",
        /// The live session restarts with resume at its next idle point.
        NextIdle = "next-idle",
        /// No live session: its next start fetches the manifest.
        NextStart = "next-start",
        /// The session already advertises it.
        Unchanged = "unchanged",
        /// An older manifest than one already applied for the thread: ignored.
        Superseded = "superseded",
    }
}

/// `POST /threads/:id/session-tools/refresh`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionToolsRefreshResponse {
    pub applied: SessionToolsRefreshApplied,
}

/// Body of [`daemon_routes_for_host::SESSION_TOOL_CALL`] (design 2026-10-14 §1.1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionToolCallRequest {
    /// The calling thread, as the HOST resolved it. Never taken from the tool's arguments.
    pub thread_id: String,
    /// Unique per call (the provider's tool-call id where it sends one).
    pub call_id: String,
    /// Bare tool name.
    pub name: String,
    /// The tool's arguments as the provider sent them; the daemon validates them. `None`: `undefined`.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Value>,
}

/// `GET /profiles/leases` (Agent Profiles).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHostProfileLeasesResponse {
    /// Absolute prepared directories ([`HostThreadProfile::prepared_dir`]) in use, deduplicated.
    pub prepared_dirs: Vec<String>,
}

/// Body of `POST /opencode/recycle-idle` (agent profile §4.8). Empty recycles every OpenCode server; `pool_key` only the servers
/// of that [`HostThreadServerPool`] key. An older host ignores the body and recycles every server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentHostRecycleOpenCodeRequest {
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub pool_key: Option<String>,
}

/// `POST /opencode/recycle-idle` (agent profile §4.8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentHostRecycleOpenCodeResponse {
    /// OpenCode servers stopped by this request.
    pub recycled: i64,
    /// Servers with work running, marked to be recycled once when they go idle.
    pub deferred: i64,
}

/// `POST /goals/hold` (agent goals §5.7).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentHostHoldGoalsResponse {
    /// Every thread the host holds after this request, the ones held before it included.
    pub held_thread_ids: Vec<String>,
}

/// `POST /goals/resume-sessions` (agent goals §5.7).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHostResumeGoalSessionsRequest {
    pub thread_ids: Vec<String>,
}

/// `POST /goals/resume-sessions` (agent goals §5.7).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentHostResumeGoalSessionsResponse {
    /// The threads this host took: known, not deleted. Their resume runs after the answer.
    pub thread_ids: Vec<String>,
}

/// One entry of [`AgentHostHealthResponse::pending_wakes`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHostPendingWake {
    pub thread_id: String,
    /// When the first un-consumed completion landed (ISO).
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub since: String,
}

rt::string_enum! {
    /// [`AgentHostBackgroundTask::kind`].
    pub enum AgentHostBackgroundTaskKind {
        /// A subagent.
        Agent = "agent",
        /// A background shell or watch loop.
        Background = "background",
    }
}

/// One entry of [`AgentHostHealthResponse::background_tasks`]: a live background task, for the daemon's view of what a pending
/// drain-restart waits on (Settings → System).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHostBackgroundTask {
    pub thread_id: String,
    pub task_id: String,
    pub kind: AgentHostBackgroundTaskKind,
    /// When the host first saw it running (ISO).
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub since: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub task_type: Option<String>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A shell's command line, when its launching call named one.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The `task/stop` command can stop it alone (the adapter supports it and the roster allows it).
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub stoppable: bool,
}

/// `GET /health` on the host socket. Read from hosts of other builds too: a missing or odd field reads as absent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentHostHealthResponse {
    /// Always true.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub ok: bool,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub protocol_version: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub host_instance_id: String,
    /// Threads the host currently holds a live session for.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub live_thread_ids: Vec<String>,
    /// Threads with an active turn: the drain-restart of §3.1 waits on this.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub active_turn_thread_ids: Vec<String>,
    /// Threads with live BACKGROUND work: a subagent fleet or a background shell that keeps running after the turn that launched
    /// it settled. The drain-restart waits on these exactly as on `active_turn_thread_ids`. An older host omits it.
    #[serde(deserialize_with = "list", skip_serializing_if = "Option::is_none")]
    pub background_work_thread_ids: Option<Vec<String>>,
    /// Threads with a pending WAKE (`ThreadHead.pendingWake`): the provider is about to start a turn by itself. The drain waits
    /// on these too, but only for so long (`since`, `SupervisorOptions.pendingWakeCapMs`). An older host omits it.
    #[serde(deserialize_with = "list", skip_serializing_if = "Option::is_none")]
    pub pending_wakes: Option<Vec<AgentHostPendingWake>>,
    /// Every live background task behind `background_work_thread_ids`. An older host omits it.
    #[serde(deserialize_with = "list", skip_serializing_if = "Option::is_none")]
    pub background_tasks: Option<Vec<AgentHostBackgroundTask>>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub pid: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub started_at: String,
    /// The identity of the code the host runs (`support/code_stamp`), so a code-only deploy is a §3.1 case-3 drain-restart.
    /// An older host omits it, and `null` means "could not read".
    #[serde(deserialize_with = "nullable", skip_serializing_if = "Option::is_none")]
    pub code_stamp: Option<Option<String>>,
    /// Monotonic counter the host bumps whenever a provider snapshot actually changes (§4.6.4): a moving number raises
    /// `agent.providers.changed`. An older host omits it.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub providers_revision: Option<i64>,
    /// What this host build can do beyond [`AGENT_HOST_PROTOCOL_VERSION`]. An older host omits it. Read it through
    /// [`agent_host_supports`].
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<AgentHostCapabilities>,
    /// Host updates (P2.3 R20): this host's generation. An older host omits it (= 0).
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub generation: Option<i64>,
    /// Host updates (P2.3 R20): true once `/retire` was accepted (and not undone).
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub retiring: Option<bool>,
    /// Host updates (P2.3 R20): while `retiring`, the threads this host still owns. A thread missing from it was released and
    /// must be adopted by the primary (P2.4 R26).
    #[serde(deserialize_with = "list", skip_serializing_if = "Option::is_none")]
    pub owned_thread_ids: Option<Vec<String>>,
}

/// Host updates (P2.3 R18, R21): the owned set after `/retire` or `/unretire`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RetireHostResponse {
    pub owned_thread_ids: Vec<String>,
}

/// Host updates (P2.3 R17).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AdoptThreadResponse {
    /// False when the thread was not foreign (already owned): nothing was done.
    pub adopted: bool,
}

/// [`AgentHostHealthResponse::capabilities`]. Each entry is the level the host implements, a positive integer, so a feature can
/// grow a second level without a new name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentHostCapabilities {
    /// Agent Profiles (spec 2026-10-18): `1` = the host persists `profile` in the thread's `launch.json`, records `profileId`,
    /// hands `StartSessionInput.profile` to every session start and takes a profile switch on `set_thread_identity`. A host
    /// without it would run a profile thread as Global: the daemon must not send it one.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub session_profiles: Option<i64>,
    /// "Continue in another agent": `1` = the fork route takes [`ForkHostThreadRequest::continuation`]. A host without it would
    /// fork a same-agent, other-account child natively into the wrong home, so the daemon must not send it one.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub cross_agent_fork: Option<i64>,
    /// Host updates Phase 1 (spec 2026-11-01 P1.2, P1.4 R13): `1` = `/stop` writes the continuation markers of R2 and R5, and
    /// the next host sends the revival prompt. Only such a host may be restarted while busy.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub continuation_revival: Option<i64>,
    /// Host updates Phase 2 (spec 2026-11-01 P2.3): `1` = the host serves `/retire`, `/unretire`, `/threads/:id/adopt`, honours
    /// [`AGENT_HOST_ENV`] generation and foreign threads, and reports `generation`/`retiring`/`ownedThreadIds` on `/health`.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub retire: Option<i64>,
    /// boxes: Ephemeral AI VMs (spec 2026-10-19 §8.5): `1` = the host runs a thread whose launch names `box`
    /// ([`HostThreadBox`]) with its CLI IN that box. A host without it would run the CLI on this machine, so the daemon must not
    /// send it a box thread.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub boxes: Option<i64>,
}

rt::string_enum! {
    /// `keyof AgentHostCapabilities`.
    pub enum AgentHostCapability {
        SessionProfiles = "sessionProfiles",
        CrossAgentFork = "crossAgentFork",
        ContinuationRevival = "continuationRevival",
        Retire = "retire",
        Boxes = "boxes",
    }
}

impl AgentHostCapabilities {
    /// `capabilities[capability]`.
    pub fn get(&self, capability: AgentHostCapability) -> Option<i64> {
        match capability {
            AgentHostCapability::SessionProfiles => self.session_profiles,
            AgentHostCapability::CrossAgentFork => self.cross_agent_fork,
            AgentHostCapability::ContinuationRevival => self.continuation_revival,
            AgentHostCapability::Retire => self.retire,
            AgentHostCapability::Boxes => self.boxes,
        }
    }
}

/// The capabilities this host build advertises on `/health`.
pub const AGENT_HOST_CAPABILITIES: AgentHostCapabilities =
    AgentHostCapabilities { session_profiles: Some(1), cross_agent_fork: Some(1), continuation_revival: Some(1), retire: Some(1), boxes: Some(1) };

/// True when a host's `/health` advertises `capability` at `level` (TS default: 1) or above. `None` (no host adopted) and a host
/// that predates capabilities both answer false.
pub fn agent_host_supports(health: Option<&AgentHostHealthResponse>, capability: AgentHostCapability, level: i64) -> bool {
    health.and_then(|health| health.capabilities.as_ref()?.get(capability)).is_some_and(|value| value >= level)
}

/// Which long-lived provider server a thread runs on, for an adapter that shares one server between threads (OpenCode, spec
/// §3.2). Without it the thread uses the project's GLOBAL server, started with the launcher env alone.
///
/// Applied to the SERVER, not to `launch_env`: the global server's env is composed from a project's threads' `launch_env`, so
/// anything placed there would leak into it. Persisted in the thread's `launch.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostThreadServerPool {
    /// Opaque, non-empty, never `"global"` (reserved). Threads of one project naming the same key share one server, so a key must
    /// always stand for the same `env` / `unset_env`.
    pub key: String,
    /// Layered over that server's launcher env, after `unset_env` is removed from it. Never `PATH`, `HOME`, `TMPDIR` or
    /// `OPENCODE_SERVER_PASSWORD`. Absolute values.
    #[serde(default, deserialize_with = "string_map", skip_serializing_if = "Option::is_none")]
    pub env: Option<IndexMap<String, String>>,
    #[serde(default, deserialize_with = "list", skip_serializing_if = "Option::is_none")]
    pub unset_env: Option<Vec<String>>,
}

/// [`HostThreadCreateFields::resume`]: the conversation a new thread continues.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostThreadResume {
    #[serde(deserialize_with = "known_home_kind")]
    pub home: AccountHomeKind,
    pub conversation_id: String,
}
impl Default for HostThreadResume {
    /// What an unreadable `resume` reads as: its empty conversation id is refused with `RESUME_UNAVAILABLE`.
    fn default() -> Self {
        HostThreadResume { home: AccountHomeKind::System, conversation_id: String::new() }
    }
}

/// TS `Omit<CreateHostThreadRequest, "profileId" | "profile">`: what a create and a fork both carry.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HostThreadCreateFields {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub thread_id: String,
    /// The PROJECT ROOT, never a subdirectory. Any per-project pooling must key on **this**, not on `cwd`.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub project_path: String,
    /// Working directory for the provider child. Usually equals `project_path`.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub cwd: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub title: String,
    /// Registry id; the host maps it to an adapter via the catalog's `chat`.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub ref_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub account_id: String,
    /// Always sent; `None` is one the host refuses ("home must be system or account.").
    #[serde(deserialize_with = "home_kind", skip_serializing_if = "Option::is_none")]
    pub home: Option<AccountHomeKind>,
    /// Validated by the host. A fork that leaves it out takes the parent's.
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<Value>,
    /// Validated by the host. Left out: the agent's default, or the parent's for a fork.
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub runtime_mode: Option<Value>,
    /// §6.1: refused with `RESUME_UNAVAILABLE` when the adapter cannot use it. Ignored on a fork.
    #[serde(deserialize_with = "present_or_default", skip_serializing_if = "Option::is_none")]
    pub resume: Option<HostThreadResume>,
    /// The launcher-specific environment §3.1 requires a chat thread to get: **exactly** what a terminal launch of the same
    /// registry entry gets. Composed by the daemon; the host layers it **over** what `build_provider_env()` produces. Values
    /// are already absolute.
    #[serde(deserialize_with = "string_map", skip_serializing_if = "Option::is_none")]
    pub launch_env: Option<IndexMap<String, String>>,
    /// Ambient vars to remove for this launch: the ambient-credential denylist (the `unset` half of §3.1).
    #[serde(deserialize_with = "list", skip_serializing_if = "Option::is_none")]
    pub unset_env: Option<Vec<String>>,
    /// Absolute home dir for `home`, resolved daemon-side. Never on a client wire.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub home_path: Option<String>,
    /// The thread's keyed provider server; omitted for the global one.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub server_pool: Option<HostThreadServerPool>,
    /// The thread's parent (spec 2026-10-14 §6), recorded on `thread.created`. Ignored on a fork: the host builds it.
    #[serde(deserialize_with = "lineage", skip_serializing_if = "Option::is_none")]
    pub lineage: Option<ThreadLineage>,
    /// boxes: the project lives in a box (spec 2026-10-19 §8.5): the thread's CLI runs there. Persisted in `launch.json`. The
    /// daemon checks [`AgentHostCapabilities::boxes`] first. An unreadable one is `HostThreadBox::default()`, never `None`.
    #[serde(rename = "box", deserialize_with = "present_or_default", skip_serializing_if = "Option::is_none")]
    pub box_: Option<HostThreadBox>,
}

/// Body of `POST /threads`. Derefs to its [`HostThreadCreateFields`], and is one flat JSON object.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateHostThreadRequest {
    #[serde(flatten)]
    pub fields: HostThreadCreateFields,
    /// A mirror of `profile.profileId`: `profile` is what the host reads. A `profileId` without a `profile`, or one naming
    /// another profile, is refused (`INVALID_COMMAND`): the thread would otherwise launch as Global.
    #[serde(deserialize_with = "nullable_or_default", skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<Option<String>>,
    /// The Agent Profile the thread launches with, as prepared for its agent and account. `None` = Global; `Some(None)` (JSON
    /// `null`) is refused on a create. The daemon must check [`AgentHostCapabilities::session_profiles`] before it sends one.
    #[serde(deserialize_with = "nullable_or_default", skip_serializing_if = "Option::is_none")]
    pub profile: Option<Option<HostThreadProfile>>,
}
impl std::ops::Deref for CreateHostThreadRequest {
    type Target = HostThreadCreateFields;
    fn deref(&self) -> &HostThreadCreateFields {
        &self.fields
    }
}
impl std::ops::DerefMut for CreateHostThreadRequest {
    fn deref_mut(&mut self) -> &mut HostThreadCreateFields {
        &mut self.fields
    }
}

/// boxes: where a box thread's CLI runs (spec 2026-10-19 §8.5), resolved daemon-side from the project's box record. Never carries
/// a secret.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostThreadBox {
    pub box_id: String,
    /// The box's local relay socket (`box_socket_path`), which the host opens with `connect_box_relay`.
    pub socket_path: String,
    /// What `orq-agent` reported, like `paths` (the live connection's own values win when they differ).
    #[serde(deserialize_with = "box_sys")]
    pub sys: BoxSysInfo,
    #[serde(deserialize_with = "box_paths")]
    pub paths: BoxPathMap,
    /// The per-session env the box's tooling plugins contribute, in the box's path syntax.
    #[serde(default, deserialize_with = "box_tooling")]
    pub tooling: SessionToolingContribution,
    /// Orquester may install system packages in the box: a rented one, not the owner's own machine.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub system_packages: Option<bool>,
}
impl Default for HostThreadBox {
    /// What an unreadable `box` reads as: its empty id is never a box's, so the launch is refused rather than run on this
    /// machine.
    fn default() -> Self {
        HostThreadBox {
            box_id: String::new(),
            socket_path: String::new(),
            sys: BoxSysInfo::default(),
            paths: BoxPathMap::Identity,
            tooling: SessionToolingContribution::default(),
            system_packages: None,
        }
    }
}

/// A profile thread's prepared directory, resolved daemon-side (never on a client wire). The host's adapters read
/// `<preparedDir>/manifest.json` and launch from it; `profile_id` and `revision` must match the manifest's, else the launch
/// fails: never falls back to Global (spec §2 anti-goals).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostThreadProfile {
    pub profile_id: String,
    pub revision: String,
    pub prepared_dir: String,
}

/// Body of `POST /threads/:parentId/fork` (spec 2026-10-14 §6). The create fields are the child's; `model_selection` /
/// `runtime_mode` left out are the parent's, and `project_path`, `cwd`, the account and the launch environment are the parent's as
/// the daemon resolved them. Derefs to its [`HostThreadCreateFields`], and is one flat JSON object.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ForkHostThreadRequest {
    #[serde(flatten)]
    pub fields: HostThreadCreateFields,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub fork: ThreadForkTarget,
    /// The child's Agent Profile. Absent: the PARENT's, as its `launch.json` holds it. `Some(None)`: Global.
    #[serde(deserialize_with = "nullable_or_default", skip_serializing_if = "Option::is_none")]
    pub profile: Option<Option<HostThreadProfile>>,
    /// A mirror of `profile`'s id (`null` for Global), checked like create's.
    #[serde(deserialize_with = "nullable_or_default", skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<Option<String>>,
    /// With `profile: null` only: the child is Global because the parent's profile was deleted (spec §5.6).
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub profile_fallback: Option<HostThreadProfileFallback>,
    /// The daemon's reconcile of a fork whose answer it lost: answer the child `thread_id` names if this host holds it, and never
    /// create one: 404 `THREAD_NOT_FOUND` when there is none. A host from before it forks as asked, so the daemon always sends
    /// the lost fork's WHOLE request with it.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub confirm_only: Option<bool>,
    /// "Continue in another agent": the child runs on ANOTHER agent or under another account, so it is never forked natively: the
    /// parent's conversation waits in `fork-handoff.json` as a BUDGETED transcript. With it, the child's `home`, launch fields and
    /// profile are the request's own, and `model_selection` is required when the adapter differs. Sent only to a host advertising
    /// [`AgentHostCapabilities::cross_agent_fork`].
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub continuation: Option<ForkContinuation>,
}
impl std::ops::Deref for ForkHostThreadRequest {
    type Target = HostThreadCreateFields;
    fn deref(&self) -> &HostThreadCreateFields {
        &self.fields
    }
}
impl std::ops::DerefMut for ForkHostThreadRequest {
    fn deref_mut(&mut self) -> &mut HostThreadCreateFields {
        &mut self.fields
    }
}

/// [`ForkHostThreadRequest::continuation`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ForkContinuation {
    /// The project's `git status --short` at the fork, read daemon-side; absent when unknown.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub git_status: Option<String>,
}

/// `POST /threads/:parentId/fork`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkHostThreadResponse {
    pub head: ThreadHead,
    pub strategy: ThreadForkStrategy,
    pub lineage: ThreadLineage,
    /// A continuation's handoff: what its transcript carries. Absent otherwise and on a repeat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<ForkHandoffSummary>,
}

/// Body of `POST /threads/:id/identity`: §3.4's account switch, applied on the thread's next message.
///
/// The launch fields are the SAME shapes [`HostThreadCreateFields`] carries, because they replace exactly what create wrote: the
/// host rewrites `launch.json` from them **before** it records the new identity on the head, so a host that dies in between
/// relaunches under the environment the head still names.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SetThreadIdentityRequest {
    /// The client-minted idempotency key, exactly as a §6.2 command's.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub command_id: String,
    /// The managed account id, or `""` for the system identity. Always sent; `None` is refused ("accountId is required.").
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// `account` for a managed account, else `system`. Always sent; `None` is refused ("home must be system or account.").
    #[serde(deserialize_with = "home_kind", skip_serializing_if = "Option::is_none")]
    pub home: Option<AccountHomeKind>,
    #[serde(deserialize_with = "string_map", skip_serializing_if = "Option::is_none")]
    pub launch_env: Option<IndexMap<String, String>>,
    #[serde(deserialize_with = "list", skip_serializing_if = "Option::is_none")]
    pub unset_env: Option<Vec<String>>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub home_path: Option<String>,
    /// The thread's keyed provider server from now on. It REPLACES what `launch.json` held, so absent = the global server.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub server_pool: Option<HostThreadServerPool>,
    /// boxes: the thread's box, a launch field like the four above. A project never moves between the host and a box, so the
    /// daemon sends the same box again; absent = a host project. An unreadable one is `HostThreadBox::default()`, never `None`.
    #[serde(rename = "box", deserialize_with = "present_or_default", skip_serializing_if = "Option::is_none")]
    pub box_: Option<HostThreadBox>,
    /// The Agent Profile switch (spec 2026-10-18 §5.3): absent, the thread keeps the profile it has; `Some(None)`, it switches to
    /// Global; else it switches to that profile. A profile-only switch keeps the account's resume identity. An account-only switch
    /// of a thread whose profile is prepared per account (Codex) must still send the profile prepared for the NEW account. The
    /// daemon must check [`AgentHostCapabilities::session_profiles`] before it sends one.
    #[serde(deserialize_with = "nullable_or_default", skip_serializing_if = "Option::is_none")]
    pub profile: Option<Option<HostThreadProfile>>,
    /// A mirror of `profile`'s id (`null` for Global); refused when it disagrees with `profile`.
    #[serde(deserialize_with = "nullable_or_default", skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<Option<String>>,
    /// Daemon-only, never taken from a client: the switch is the `switching` step of a busy account switch (spec 2026-11-14
    /// §3–§4), so the host skips ONLY its two goal refusals (continuing, held). On the wire `true` or absent.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "rt::serde_ext::is_false")]
    pub busy_switch: bool,
}

/// `POST /threads/:id/notice` ([`agent_host_routes::notice`]): one `runtime.warning` row on the thread's timeline.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppendThreadNoticeRequest {
    /// The idempotency key: a repeat answers the first receipt and appends nothing.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub command_id: String,
    /// The row's label.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub summary: String,
    /// The row's body.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// The answer of `POST /threads/:id/identity`. `profile_id` (an older host omits it) is the Agent Profile the thread names AFTER
/// the command (`null` = Global), for a replayed receipt too, so the daemon never records a profile the host did not apply.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SetThreadIdentityResponse {
    pub seq: i64,
    #[serde(deserialize_with = "nullable", skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<Option<String>>,
}

/// The continuation prompt's core sentence, and the whole prompt hosts sent before spec 2026-11-01 (§3.3 step 3): old logs and
/// provider transcripts hold it. Every continue prompt is built by `orchestration/continuation_prompt` around it.
pub const CONTINUATION_PROMPT: &str = "Continue where you left off.";

/// Host updates (spec 2026-11-01 P1.2 R4): a thread the hosts continued on their own this many times in a row, within
/// [`AUTO_CONTINUE_LOOP_WINDOW_MS`] and with no message of the user's in between, is not continued again
/// ([`AUTO_CONTINUE_LOOP_MESSAGE`]).
pub const AUTO_CONTINUE_LOOP_MAX: i64 = 3;

/// The window [`AUTO_CONTINUE_LOOP_MAX`] counts in.
pub const AUTO_CONTINUE_LOOP_WINDOW_MS: i64 = 10 * 60_000;

/// The settle of a thread the loop cap stopped continuing (R4).
pub const AUTO_CONTINUE_LOOP_MESSAGE: &str =
    "The agent host restarted several times in a row while this chat was working, so it was not resumed again. Send a message to continue.";

/// §3.3, the ORPHAN settle: a running thread the restart found with nothing behind it and no way to continue it.
///
/// *T3: `serverRuntimeStartup.ts:345-346`, `ORPHANED_PROVIDER_SESSION_ERROR`.*
pub const CONTINUATION_FAILED_MESSAGE: &str = "The agent did not survive a restart. Send a new message to continue.";

/// §3.3 step 4: a continuation that WAS attempted and failed. Distinct from [`CONTINUATION_FAILED_MESSAGE`] on purpose.
///
/// *T3: `serverRuntimeStartup.ts:723-725`.*
pub const CONTINUATION_SEND_FAILED_MESSAGE: &str =
    "Could not continue this thread after the server restart. Send a new message to continue.";

/// Crash-safe resume (§3.3): the `runtime.warning` row a host writes before it resumes, on its own, a turn the previous host was
/// running when it stopped unexpectedly, never for a deploy's handover.
pub const CRASH_RESUME_SUMMARY: &str = "Resumed after the agent host stopped unexpectedly";

/// The detail of [`CRASH_RESUME_SUMMARY`]'s row.
pub fn crash_resume_detail(attempt: i64, max_attempts: i64) -> String {
    format!(
        "The agent host stopped unexpectedly while this turn was running. It was resumed automatically (attempt {attempt} of {max_attempts})."
    )
}

/// Host updates (spec 2026-11-01 R3): the detail of [`CRASH_RESUME_SUMMARY`]'s row when no turn was running: the host died while
/// subagents or background commands still ran.
pub fn crash_revival_detail(attempt: i64, max_attempts: i64) -> String {
    format!(
        "The agent host stopped unexpectedly while subagents or background commands were still running in this chat. The agent was continued automatically to relaunch the ones it still needs (attempt {attempt} of {max_attempts})."
    )
}

/// Crash-safe resume (§3.3): the settle of a turn whose automatic resumes after unexpected host stops ran out.
pub const CRASH_RESUME_LIMIT_MESSAGE: &str =
    "The agent host stopped unexpectedly again while resuming this turn, so it was not resumed again. Send a new message to continue.";

/// §3.4: a queued message whose compaction failed is never silently dropped.
pub const COMPACTION_FAILED_MESSAGE: &str = "Context compaction failed. Send this message again to continue.";

#[cfg(test)]
#[path = "host_protocol_test.rs"]
mod host_protocol_test;
