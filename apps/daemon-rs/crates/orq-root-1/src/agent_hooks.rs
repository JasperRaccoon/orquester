//! Port of apps/daemon/src/agent-hooks.ts: the managed status hooks installed into the agents' own configs, and the daemon's atomic file write.
use indexmap::IndexMap;
use rt::console::{Logger, console};
use rt::json::Value;
use rt::{Env, Promise, path};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::rc::Rc;

/// Bump when the script body changes so existing installs get rewritten.
macro_rules! script_version {
    () => {
        "2"
    };
}

/// How long a session launch waits for hook installation at most. The install keeps running (and stays coalesced in the
/// in-flight map); this only stops a wedged filesystem on a config home from blocking session creation.
const INSTALL_LAUNCH_TIMEOUT_MS: i64 = 5000;

/// Whether a hook group is Orquester's: matched by the managed script's file name in its handlers' `command` strings, not as
/// a substring of the JSON. Shell quoting and JSON escaping would break a raw-path match, and a moved appdir must still
/// sweep its stale entries.
pub fn is_managed_group(group: &Value) -> bool {
    todo!()
}

/// POSIX hook transport: no-op without a session id (agent launched outside Orquester), otherwise POSTs the stdin payload to
/// the daemon's unix socket. Always exits 0: a hook failure must never surface inside the agent.
pub fn agent_hook_script() -> &'static str {
    concat!(
        r##"#!/bin/sh
# orquester-managed agent hook v"##,
        script_version!(),
        r##" — do not edit (rewritten by the daemon)
[ -n "$ORQUESTER_SESSION_ID" ] || exit 0
[ -n "$ORQUESTER_DAEMON_SOCK" ] || exit 0
command -v curl >/dev/null 2>&1 || exit 0
source="$1"
event="$2"
payload=$(cat 2>/dev/null || printf '{}')
[ -n "$payload" ] || payload='{}'
printf '{"source":"%s","event":"%s","payload":%s}' "$source" "$event" "$payload" | \
  curl -sS -X POST --unix-socket "$ORQUESTER_DAEMON_SOCK" \
    --connect-timeout 0.5 --max-time 1.5 \
    -H "Content-Type: application/json" \
    --data-binary @- \
    "http://localhost/api/sessions/$ORQUESTER_SESSION_ID/agent-event" >/dev/null 2>&1
exit 0
"##
    )
}

/// The managed hook script every agent's managed hooks run (`<daemonDir>/hooks/agent-hook.sh`).
pub fn agent_hook_script_path(daemon_dir: &str) -> String {
    path::join(&[daemon_dir, "hooks", "agent-hook.sh"])
}

/// Writes (or rewrites) the managed hook script; idempotent.
pub async fn ensure_agent_hook_script(daemon_dir: &str) -> rt::Result<()> {
    write_file_atomic(&agent_hook_script_path(daemon_dir), agent_hook_script(), 0o755, false, Default::default()).await
}

/// One Codex event the managed hooks listen to: its `hooks.json` name, its state-key label, its matcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodexManagedHookEvent {
    pub name: &'static str,
    pub label: &'static str,
    pub matcher: Option<&'static str>,
}

const fn codex_event(name: &'static str, label: &'static str, matcher: Option<&'static str>) -> CodexManagedHookEvent {
    CodexManagedHookEvent { name, label, matcher }
}

/// The Codex events Orquester's managed hooks are installed for.
pub const CODEX_MANAGED_HOOK_EVENTS: &[CodexManagedHookEvent] = &[
    codex_event("SessionStart", "session_start", None),
    codex_event("UserPromptSubmit", "user_prompt_submit", None),
    codex_event("PreToolUse", "pre_tool_use", Some("*")),
    codex_event("PermissionRequest", "permission_request", Some("*")),
    codex_event("PostToolUse", "post_tool_use", Some("*")),
    codex_event("Stop", "stop", None),
];

/// One handler of a [`CodexManagedHookGroup`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexManagedHookHandler {
    /// Always `command`.
    pub r#type: String,
    pub command: String,
    /// Seconds.
    #[serde(with = "rt::serde_ext::int")]
    pub timeout: i64,
}

/// A `hooks.json` group, as [`codex_managed_hook_group`] makes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexManagedHookGroup {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
    /// Always one.
    pub hooks: Vec<CodexManagedHookHandler>,
}

/// The managed `hooks.json` group of one event (what account homes and prepared profile homes carry).
pub fn codex_managed_hook_group(script_path: &str, event: &CodexManagedHookEvent) -> CodexManagedHookGroup {
    todo!()
}

/// The last argument of [`write_file_atomic`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriteFileAtomicOptions {
    /// On disk before the rename, so a power cut leaves the old file or the new one, never an empty one.
    pub durable: bool,
}

/// Temp file and rename, THROUGH symlinks (users link agent configs into dotfiles repos), creating the parent directories.
///
/// TS defaults: `preserve_existing_mode` true, `options` `{}`. An existing target keeps its permission bits (user configs can
/// be 0600 and hold secrets); `default_mode` is for new files, or for every write with `preserve_existing_mode` false.
pub async fn write_file_atomic(path: &str, content: &str, default_mode: u32, preserve_existing_mode: bool, options: WriteFileAtomicOptions) -> rt::Result<()> {
    todo!()
}

/// Installs managed status hooks into agent configs at launch time. Best-effort: any failure logs and the session stays on
/// the bell/quiescence fallback. Never fails the session-create path.
pub struct AgentHooks {
    daemon_dir: String,
    home_dir: String,
    logger: Rc<dyn Logger>,
    /// One in-flight install per entry+target; concurrent launches share it.
    inflight: RefCell<IndexMap<String, Promise<()>>>,
}

impl AgentHooks {
    /// `logger`: `console` when `None`; only `error` is used.
    pub fn new(daemon_dir: impl Into<String>, home_dir: impl Into<String>, logger: Option<Rc<dyn Logger>>) -> Rc<Self> {
        Rc::new(Self { daemon_dir: daemon_dir.into(), home_dir: home_dir.into(), logger: logger.unwrap_or_else(console), inflight: RefCell::default() })
    }

    /// Install (or revalidate) the managed hooks for one agent + config-dir target. It starts now; the session managers await
    /// it before the agent spawns, so a first launch can't read its config before the hooks are on disk. Runs on every launch,
    /// which also repairs hooks removed or edited meanwhile; concurrent launches of the same target share one install.
    ///
    /// `launch_env` is the session's resolved addon env: account-bound sessions run with `CLAUDE_CONFIG_DIR` / `CODEX_HOME`
    /// pointing at a per-account home, and the hooks must land where THAT agent process reads its config.
    pub fn ensure_for_entry(self: &Rc<Self>, entry_id: &str, launch_env: &Env) -> Promise<()> {
        todo!()
    }
}

/// The managed Grok hooks for a home Orquester builds itself (an Agent Profile's prepared `GROK_HOME`, which no launch
/// installs into): writes the shared hook script and answers the `hooks/orquester.json` content [`AgentHooks`] would install
/// there, for the caller to write into its own staging directory. An error when the script can't be written.
pub async fn prepare_grok_managed_hooks(daemon_dir: &str) -> rt::Result<String> {
    todo!()
}

/// Codex's `command_hook_hash`: sha256 over the canonical JSON of `{ event_name, hooks: [handler], matcher? }`. Codex drops
/// matchers on `user_prompt_submit` and `stop` before hashing, so one there is ignored.
pub fn codex_trust_hash(event_label: &str, command: &str, matcher: Option<&str>) -> String {
    todo!()
}

/// The status plugin's file name in a `plugin/` dir. An Agent Profile's OpenCode config dir carries its own copy: a profile
/// server never reads `$XDG_CONFIG_HOME/opencode` of the real config home.
pub const OPENCODE_STATUS_PLUGIN_FILE: &str = "orquester-status.js";

/// OpenCode status plugin. Runs inside OpenCode's own runtime, so transport is `node:http` over the daemon's unix socket:
///  - no-ops without `ORQUESTER_SESSION_ID`/`ORQUESTER_DAEMON_SOCK` (runs outside Orquester);
///  - opaque ctx, no destructuring: OpenCode may invoke the factory with undefined during startup;
///  - child-session guard: a tool-spawned child session's busy/idle must not flip the pane; the parent lookup fails CLOSED;
///  - no message-part subscription at all (state transitions only).
pub fn open_code_status_plugin_source() -> &'static str {
    concat!(
        r##"// orquester-managed status plugin v"##,
        script_version!(),
        r##" — do not edit (rewritten by the daemon)
import http from "node:http";

const SESSION_ID = process.env.ORQUESTER_SESSION_ID || "";
const SOCK = process.env.ORQUESTER_DAEMON_SOCK || "";

function post(event, payload) {
  if (!SESSION_ID || !SOCK) return;
  try {
    const body = JSON.stringify({ source: "opencode", event, payload: payload || {} });
    const req = http.request(
      {
        socketPath: SOCK,
        path: "/api/sessions/" + SESSION_ID + "/agent-event",
        method: "POST",
        headers: { "Content-Type": "application/json", "Content-Length": Buffer.byteLength(body) },
        timeout: 1500
      },
      (res) => res.resume()
    );
    req.on("error", () => {});
    req.on("timeout", () => req.destroy());
    req.end(body);
  } catch {
    // never let status reporting break the agent
  }
}

export const OrquesterStatusPlugin = async (ctx) => {
  const client = ctx && ctx.client ? ctx.client : null;
  const childCache = new Map();

  async function isChildSession(sessionID) {
    if (!sessionID) return true; // fail closed
    if (childCache.has(sessionID)) return childCache.get(sessionID);
    try {
      if (client && client.session && typeof client.session.get === "function") {
        const info = await client.session.get({ path: { id: sessionID } });
        const data = info && (info.data || info);
        if (data && typeof data === "object") {
          const child = Boolean(data.parentID);
          childCache.set(sessionID, child); // cache SUCCESSFUL lookups only
          return child;
        }
      }
    } catch {
      // fall through: fail closed for this event, but retry on the next one —
      // a cached transient failure would suppress the session's status forever
    }
    return true;
  }

  let lastStatus = "";

  return {
    event: async (input) => {
      const event = input && input.event ? input.event : null;
      if (!event || !event.type) return;
      const props = event.properties || {};
      if (event.type === "permission.asked") {
        post("PermissionRequest", {});
        return;
      }
      if (event.type === "question.asked") {
        post("AskUserQuestion", {});
        return;
      }
      if (event.type === "session.status" || event.type === "session.idle" || event.type === "session.error") {
        const sessionID = props.sessionID || (props.status && props.status.sessionID) || "";
        if (await isChildSession(sessionID)) return;
        const statusType =
          event.type === "session.status" && props.status && props.status.type
            ? props.status.type
            : "idle";
        const busy = statusType === "busy" || statusType === "retry";
        const next = busy ? "SessionBusy" : "SessionIdle";
        if (next === lastStatus) return;
        lastStatus = next;
        post(next, {});
      }
    }
  };
};
"##
    )
}
