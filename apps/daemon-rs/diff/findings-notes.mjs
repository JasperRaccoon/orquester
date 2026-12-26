// What `findings.mjs` knows about a difference: one rule per cause. A rule is matched on the scenario,
// the step, the path in the answer and the right value (regular expressions, all optional); a rule with
// `keys` is for a difference in key order only and is matched on the TypeScript side's keys.
// A rule with an `example` is listed even when the given runs do not show it.
// `file` is the TypeScript source (its crate comes from plan/PORTMAP.tsv; `crate` where no single file
// was ported), `fn` the likely function, `why` what was seen and `kind` how much it matters:
//   behaviour  a client, a CLI or a file sees something else
//   timing     the same work in another order or at another moment, seen on a loaded machine
//   text       the wording of an error or a log line
const daemon = (path) => `apps/daemon/src/${path}`;

const HEADER = "HTTP block: a configured header is sent after the default content type";
const HEADER_WHY = "The request carries `connection, x-key, content-type`; Rust sends `connection, content-type, x-key`. Visible to the server and in the block's output text.";

export const NOTES = [
  // -- behaviour ---------------------------------------------------------------------------------
  {
    what: "Claude: an approval, a question or a proposed plan overtakes the tool rows sent before it", kind: "behaviour", crate: "claude-sdk", fn: "the SDK's Query read loop (Rust `src/query.rs`, `take`: `asked` runs at once, a message waits in the queue)",
    why: "The CLI writes the `tool_use` stream events, then `can_use_tool`. In TypeScript the thread has `tool.started`, `tool.updated`, `approval.requested`; in Rust `approval.requested` comes first, so the chat shows the approval above its tool. The control request is handled while earlier messages still wait to be read by the adapter.",
    step: /./, path: /(items|lines)\[\d+\]/, right: /^at \d+$/, scenario: /claude|cross|chat-tools|chat-history|chat-around|chat-family/
  },
  { what: "Claude: an approval, a question or a proposed plan overtakes the tool rows sent before it", kind: "behaviour", crate: "claude-sdk", why: "", scenario: /^chat-claude$/, step: /at the end: the event log|appdir on disk/ },
  {
    what: "Grok: `session/cancel` is sent before the open question is answered", kind: "behaviour", file: daemon("agent-host/adapters/grok/session.ts"), fn: "interrupt (settles open requests, then sends session/cancel)",
    why: "On an interrupt TypeScript first answers the open `_x.ai/ask_user_question` with `{\"outcome\":\"cancelled\"}` and then sends `session/cancel`; Rust sends them the other way round (seen in what the fake CLI received), so the CLI ends the tool call itself.",
    scenario: /^chat-grok$/, step: /./, path: /detail|content|asked/
  },
  {
    what: HEADER, kind: "behaviour", file: daemon("workflows/nodes/http.ts"), fn: "buildRequest: headers.set(\"content-type\") only when absent, after the configured ones",
    why: HEADER_WHY,
    scenario: /^workflows/, step: /./, path: /output|finalOutput/i, right: /content-type/
  },
  {
    what: "Unknown git provider: another message", kind: "text", file: daemon("providers/index.ts"), fn: "getProvider",
    why: "The body is parsed into an enum before the provider is looked up, so serde's message (`unknown variant …`) reaches the client instead of `Unknown git provider: …`. The status is the same.",
    scenario: /^accounts$/, step: /POST \/api\/accounts/
  },
  {
    what: "Reorder without `ids`: another error message", kind: "text", file: daemon("sessions.ts"), fn: "SessionManager.reorder, called from index.ts POST /api/sessions/reorder",
    why: "`{}` leaves `ids` undefined: V8 says \"Cannot read properties of undefined (reading 'forEach')\"; Rust answers \"ids.forEach is not a function\", which is V8's message for an `ids` that is there but no array. Same status 500.",
    scenario: /^terminals/, step: /reorder|log lines/, right: /forEach/
  },
  {
    what: "Request log: the static server's errors carry a `name`", kind: "text", crate: "fastify", fn: "@fastify/send's http-errors as pino's err serializer writes them",
    why: "`err.name` (`ForbiddenError`, `BadRequestError`, …) is in the Rust log line and not in the TypeScript one. Log file only.",
    scenario: /^web$/, step: /log lines/, path: /err\.name/
  },
  {
    what: "Journal: a caught error's own properties are printed another way", kind: "text", file: daemon("push.ts"), fn: "logger.error(\"push send failed\", error) and other console.error(error) calls",
    why: "Node prints an error's properties on lines of their own (`errno: -3001,` `code: 'EAI_AGAIN',` …, `step: 'download'`); Rust adds `[code EAI_AGAIN]` to the first line and leaves the others out. Journal text only.",
    step: /log lines/, path: /journal/
  },
  {
    what: "Git log: a `skip` that is no number answers an empty list", kind: "behaviour", crate: "orq-root-7", fn: "apps/daemon/src/index.ts GET /api/git/log, GitService.log",
    why: "TypeScript passes `--skip=NaN` on and git (2.43) reads it as 0: the answer is the whole first page. Rust answers `[]` since 5af66cc74, on the assumption that git refuses it.",
    scenario: /^git$/, step: /^log&skip/
  },
  // -- timing ------------------------------------------------------------------------------------
  {
    what: "Agent Profiles are prepared before the CLI's version is known, at every start", kind: "timing", file: daemon("session-profiles/lifecycle.ts"), fn: "start / fingerprint (cliVersion comes from registry.ts detectVersions, which runs in the background)",
    why: "The fingerprint holds the CLI version. Rust starts so fast that the version is still unknown (`cli: null`), so a prepared version that is current is made again, and once more later: the profile answers `preparing` after a restart and one more prepared folder stays behind. TypeScript has the same race but in practice the detection wins.",
    scenario: /^(cross|session-profiles)/, step: /./, path: /prepar/
  },
  {
    what: "Turning a plugin on answers with a later job state", kind: "timing", file: daemon("plugins/plugins-service.ts"), fn: "update / setJob",
    why: "TypeScript always answers `job: \"checking\"`: the answer is made in the tick that queued the check. In Rust the job has moved on to `installing` by then.",
    scenario: /^knowledge$/, step: /PUT \/api\/plugins/, path: /job/
  },
  {
    what: "Knowledge events: one status event less", kind: "timing", file: daemon("knowledge/service.ts"), fn: "the coalescing of graph-status events",
    why: "Coalescing: the ends are the same, one intermediate `knowledge.graph-status` or `knowledge.status` is not sent.",
    scenario: /^knowledge$/, step: /^events$/
  },
  {
    what: "A deleted chat's folder is still there 20 seconds later", kind: "timing", file: daemon("agent-host/store/index.ts"), fn: "deleteThread",
    why: "Seen once, on a loaded machine, and not again in 40 runs of the scenario alone: `control_session close` right after a rewind left `agent/threads/<id>` in place. Either the deletion never came to its `rm`, or something wrote to the thread after it (the log, the raw log and a checkpoint all make the folder).",
    scenario: /^mcp$/, step: /./,
    example: { scenario: "mcp", step: "control_session {\"action\":\"close\"}", path: "", why: "timed out", left: "the thread's folder is gone", right: "it is there" }
  },
  {
    what: "Workflow list events: another moment of the workflow", kind: "timing", file: daemon("workflows/service.ts"), fn: "the publishing of workflow.upserted",
    why: "The event holds the workflow as it is when it is published; now and then Rust publishes one edit later. The last event is the same.",
    scenario: /^workflows-editor$/, step: /^events$/
  },
  {
    what: "The first program of a new desktop may open its window before the window manager runs", kind: "timing", file: daemon("desktops/manager.ts"), fn: "startHost, then launchApp; `ready` is written by assets/desktop-host.sh just before it starts Openbox",
    why: "The window is then never listed (`windows: []`) and cannot be focused, though the program runs. The gap is in the script, so TypeScript has it too, but Rust starts the program sooner after `ready`: seen on 3 of 8 Rust desktops and 2 of about 50 TypeScript ones on a loaded machine. The scenario now lets its program wait for the window manager.",
    scenario: /^desktops$/, step: /the scenario did not finish/, right: /window Notes/,
    example: { scenario: "desktops", step: "a running desktop", path: ".json[0].windows", why: "timed out", left: "[{\"title\":\"Notes\",…}]", right: "[]" }
  },
  // -- key order ---------------------------------------------------------------------------------
  ...[
    [/^(nodeId,name,type,)?status,attempt/, "workflows/engine.ts", "the blocks of a run (`WorkflowRunBlock`)", "fields are added as the block goes through its states; also in run.json"],
    [/^(version,)?id,workflowId,workflowName,status/, "workflows/run-context.ts", "a run and its summary", "`summaryOf` and the engine append skipReason, endedAt, durationMs"],
    [/^id,name,enabled,revision/, "workflows/summary.ts", "a workflow's summary", "`errorCount`, `lastRun` and `notify` are appended"],
    [/^agent,model,accountId/, "workflows/agent/executor.ts", "the hops of an agent block", ""],
    [/^gateId,runId/, "workflows/gates/host.ts", "an open gate", "`workflowName` and `projectPath` are spread in last"],
    [/^connection,x-key/, "workflows/nodes/http.ts", HEADER, null],
    [/^usageS(tatus|cope)/, "agent-host/adapters/claude/usage.ts", "a turn's `tokenUsage`", "each adapter's own literal: claude/usage.ts, codex/usage.ts, grok/history.ts, opencode"],
    [/^kind,value$/, "agent-host/adapters/codex/session-tools.ts", "`additionalContext` sent to Codex", "on the wire to the CLI"],
    [/^type,name,url,headers$/, "agent-host/adapters/grok/session-tools.ts", "an MCP server sent to Grok", "on the wire to the CLI"],
    [/^status,(activeTurnId|resumeCursor|providerThreadId)/, "agent-host/orchestration/orchestrator.ts", "a thread's `session`", "in answers, events.ndjson, state.json and meta.json"],
    [/^kind,id,role,text/, "packages/api/src/agent-chat/fold.ts", "a message item", "`messageKind`, `reasoningKind`, `context`, `attachments` and `agentId` are appended"],
    [/^turnId,state,turnCount/, "packages/api/src/agent-chat/fold.ts", "a turn", "`causedBy`"],
    [/^head,items,turns/, "agent-host/orchestration/wire-window.ts", "a thread's window", "`goal` and `history`"],
    [/^eventId,threadId/, "agent-host/orchestration/events.ts", "an event in events.ndjson", "the order in the log lines: type and payload before occurredAt, in the durable record"],
    [/^commandId,threadId/, "agent-host/orchestration/orchestrator.ts", "a receipt in receipts.json", ""],
    [/^id,header,question/, "agent-host/adapters/codex/normalise.ts", "a question's fields", "also grok's and claude's"],
    [/^slug,name/, "agent-host/adapters/claude/models.ts", "a provider's models", "also codex, opencode and grok"],
    [/^id,kind,label,windowDurationMins/, "agent-host/adapters/claude/usage.ts", "a usage window", ""],
    [/^sessionModelSwitch/, "agent-host/adapters/claude/probe.ts", "a provider's capabilities", ""],
    [/^id,kind,refId/, "sessions.ts", "a session", "what is known of the chat is merged in last"],
    [/^workspace,name,path/, "recent-projects.ts", "a recent project", ""],
    [/^path,exists/, "agent-profile/service.ts", "the instruction file's info", ""],
    [/^id,name,enabled,agents/, "session-profiles/service.ts", "an Agent Profile's item", "`kind` comes after the common fields"],
    [/^id,kind,name/, "agent-profile/adapters/claude/index.ts", "an item of the agent's own configuration", "and adapters/grok, codex, opencode"],
    [/^id,label,secret/, "boxes/providers/upcloud.ts", "a box provider's credential fields", "each provider's literal"],
    [/^(graphId|version,id,name,description,globalChats)/, "knowledge/service.ts", "a graph's status and graph.json", ""],
    [/^engine,lastCheckAt/, "plugins/plugins-service.ts", "a plugin's state in plugins.json", ""],
    [/^(supported,found|pid,ppid)/, "system-status.ts", "a process and its detail", ""],
    [/^repoKey/, "secret-files/vault-store.ts", "a repository in the secret files' index", ""],
    [/^actor,kind,summary/, "desktops/action-log.ts", "an entry of a desktop's action log", "`id` and `at` come last; in answers and in `desktop.action`"],
    [/^id,accountId,agent,label,threadId/, "boxes/lends/service.ts", "an account lent to a machine", "`status` and `statusMessage` come before `tokenExpiresAt`"],
    [/^id,enabled,agents,createdAt/, "session-profiles/imports.ts", "an item imported into an Agent Profile", "`kind`, `name` and `description` come last; in profile.json"],
    [/^commandId,seq,at/, "agent-chat/replies.ts", "a posted message in agent-reply-outbox.json", "`messageId` comes last"],
    [/^name,current/, "git.ts", "a branch", ""],
    [/^id,name,kind,bin/, "registry.ts", "a registry entry", "`resolvedBin`, `version`, `chat` and `installError` are patched in"]
  ].map(([keys, file, what, why]) => ({ keys, file: file.startsWith("packages/") ? file : daemon(file), what: why === null ? what : `Key order of ${what}`, why: why ?? HEADER_WHY, kind: why === null ? "behaviour" : "order" }))
];
