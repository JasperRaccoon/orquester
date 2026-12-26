# Differences between the TypeScript and the Rust daemon

Written by `node findings.mjs` from one run of every scenario, `ts` (expected) against `rs` (got). Of 46 scenarios 34 are the same, 0 differ in nothing but the order of JSON keys, 12 in more.
Rust binary of 2026-12-26T15:44:22.785Z, built from the working tree at 113280650. A finding is one likely cause and lists the steps it shows in; reproduce it with `node run.mjs --only <scenario>`. The causes are in `findings-notes.mjs`.

| crate | behaviour | timing | wording | key order |
| --- | ---: | ---: | ---: | ---: |
| claude-sdk | 1 |  |  |  |
| orq-adapter-grok-3 | 1 |  |  |  |
| orq-root-3 | 1 |  |  |  |
| orq-root-7 | 1 |  |  |  |
| orq-html-preview-1 |  | 1 |  | 1 |
| orq-knowledge-1 |  | 1 |  | 1 |
| orq-agent-host-store-1 |  | 1 |  |  |
| orq-session-profiles-3 |  | 1 |  |  |
| fastify |  |  | 1 |  |
| orq-root-5 |  |  | 1 |  |
| orq-root-6 |  |  | 1 |  |
| orq-workflows-3 |  |  |  | 1 |
| **all** | 4 | 4 | 3 | 3 |

## claude-sdk

### Claude: an approval, a question or a proposed plan overtakes the tool rows sent before it

- Kind: behaviour
- TypeScript: the SDK's Query read loop (Rust `src/query.rs`, `take`: `asked` runs at once, a message waits in the queue)
- The CLI writes the `tool_use` stream events, then `can_use_tool`. In TypeScript the thread has `tool.started`, `tool.updated`, `approval.requested`; in Rust `approval.requested` comes first, so the chat shows the approval above its tool. The control request is handled while earlier messages still wait to be read by the adapter.
- Scenario `chat-claude`, step `think Let me see; bash echo approved > one.txt; say Done, answered: the thread`, at `.json.thread.items[5]` (row order)
- Expected `activity approval.requested at 5`
- Got `at 3`
- Also in 18 more: `chat-claude: bash touch refused.txt, answered: the thread`, `chat-claude: write two.txt second; write two.txt third, answered: the thread`, `chat-claude: ask, answered: the thread`, `chat-claude: todo; plan Do it well; say All planned: the thread`, `chat-claude: interrupted: the thread`, `chat-claude: compacted: the thread`, …

## orq-adapter-grok-3

### Grok: `session/cancel` is sent before the open question is answered

- Kind: behaviour
- TypeScript: `apps/daemon/src/agent-host/adapters/grok/session.ts`, interrupt (settles open requests, then sends session/cancel); Rust `src/agent_host/adapters/grok/session.rs`
- On an interrupt TypeScript first answers the open `_x.ai/ask_user_question` with `{"outcome":"cancelled"}` and then sends `session/cancel`; Rust sends them the other way round (seen in what the fake CLI received), so the CLI ends the tool call itself.
- Scenario `chat-grok`, step `ask, answered: the thread`, at `.json.thread.items[33].payload.detail` (text)
- Expected `{"outcome":"cancelled"}`
- Got `{}`
- Also in 6 more: `chat-grok: todo; plan Do it well; say All planned: the thread`, `chat-grok: interrupted: the thread`, `chat-grok: compacted: the thread`, `chat-grok: at the end: the event log`, `chat-grok: what the CLI was asked`, `chat-grok: appdir on disk`

## orq-root-3

### HTTP block: a configured header is sent after the default content type

- Kind: behaviour
- TypeScript: `apps/daemon/src/workflows/nodes/http.ts`; Rust `src/workflows/nodes/http.rs`
- The request carries `connection, x-key, content-type`; Rust sends `connection, content-type, x-key`. Visible to the server and in the block's output text.
- Scenario `workflows-runs`, step `everything`, at `.json.run.blocks.Ask.output.body.headers` (key order)
- Expected `connection,x-key,content-type,accept,accept-language,sec-fetch-mode,user-agent,accept-encoding,content-length`
- Got `connection,content-type,x-key,accept,accept-language,sec-fetch-mode,user-agent,accept-encoding,content-length`
- Also in 3 more: `workflows-runs: GET /api/workflow-runs/<id>/nodes/Ask/output`, `workflows-runs: again from the switch`, `workflows-runs: appdir on disk`

## orq-root-7

### Git log: a `skip` that is no number answers an empty list

- Kind: behaviour
- TypeScript: apps/daemon/src/index.ts GET /api/git/log, GitService.log
- TypeScript passes `--skip=NaN` on and git (2.43) reads it as 0: the answer is the whole first page. Rust answers `[]` since 5af66cc74, on the assumption that git refuses it.
- Scenario `git`, step `log&skip=x&limit=-4`, at `.json[0]` (only left)
- Expected `{"sha":"303c5e23efe34f7c0566919369bf874501aa1960","shortSha":"303c5e2","parents":["42f52fc572f813fc0db3824167006b25103c9bd6"],"subject":"from the daemon ñ","body":"body\nlines\n","authorName":"Diff Harness","authorEmail"…`
- Got `(absent)`

## orq-html-preview-1

### Turning a plugin on answers with a later job state

- Kind: timing
- TypeScript: `apps/daemon/src/plugins/plugins-service.ts`, update / setJob; Rust `src/plugins/plugins_service.rs`
- TypeScript always answers `job: "checking"`: the answer is made in the tick that queued the check. In Rust the job has moved on to `installing` by then.
- Scenario `knowledge`, step `PUT /api/plugins/knowledge-graph`, at `.json.job` (text)
- Expected `checking`
- Got `installing`

## orq-knowledge-1

### Knowledge events: one status event less

- Kind: timing
- TypeScript: `apps/daemon/src/knowledge/service.ts`, the coalescing of graph-status events; Rust `src/knowledge/service.rs`
- Coalescing: the ends are the same, one intermediate `knowledge.graph-status` or `knowledge.status` is not sent.
- Scenario `knowledge`, step `events`, at `.knowledge knowledge.graph-status[4]` (only left)
- Expected `{"id":"36511aca-b6a0-4c40-aae9-0ac774847fe5","channel":"knowledge","type":"knowledge.graph-status","createdAt":"2026-12-26T15:54:45.693Z","payload":{"graphId":"kg_gtwytt7yvv","enabled":true,"installed":false,"entries":0,…`
- Got `(absent)`

## orq-agent-host-store-1

### A deleted chat's folder is still there 20 seconds later

- Kind: timing, seen in an earlier run only
- TypeScript: `apps/daemon/src/agent-host/store/index.ts`, deleteThread; Rust `src/agent_host/store/mod.rs`
- Seen once, on a loaded machine, and not again in 40 runs of the scenario alone: `control_session close` right after a rewind left `agent/threads/<id>` in place. Either the deletion never came to its `rm`, or something wrote to the thread after it (the log, the raw log and a checkpoint all make the folder).
- Scenario `mcp`, step `control_session {"action":"close"}` (timed out)
- Expected `the thread's folder is gone`
- Got `it is there`

## orq-session-profiles-3

### Agent Profiles are prepared before the CLI's version is known, at every start

- Kind: timing
- TypeScript: `apps/daemon/src/session-profiles/lifecycle.ts`, start / fingerprint (cliVersion comes from registry.ts detectVersions, which runs in the background); Rust `src/session_profiles/lifecycle.rs`
- The fingerprint holds the CLI version. Rust starts so fast that the version is still unknown (`cli: null`), so a prepared version that is current is made again, and once more later: the profile answers `preparing` after a restart and one more prepared folder stays behind. TypeScript has the same race but in practice the detection wins.
- Scenario `cross-live`, step `appdir on disk`, at `.daemon/session-profiles/prepared/5548ae59-8851-4eed-8b11-6afc6951b958/claude/shared/v-a5f9276f953d-my4lm7vt-1c0bd3af` (only right)
- Expected `(absent)`
- Got `{"dir":"700"}`

## fastify

### Request log: the static server's errors carry a `name`

- Kind: wording
- TypeScript: @fastify/send's http-errors as pino's err serializer writes them
- `err.name` (`ForbiddenError`, `BadRequestError`, …) is in the Rust log line and not in the TypeScript one. Log file only.
- Scenario `web`, step `daemon log lines`, at `.requests{0}.err.name` (only right)
- Expected `(absent)`
- Got `ForbiddenError`

## orq-root-5

### Journal: a caught error's own properties are printed another way

- Kind: wording
- TypeScript: `apps/daemon/src/push.ts`, logger.error("push send failed", error) and other console.error(error) calls; Rust `src/push.rs`
- Node prints an error's properties on lines of their own (`errno: -3001,` `code: 'EAI_AGAIN',` …, `step: 'download'`); Rust adds `[code EAI_AGAIN]` to the first line and leaves the others out. Journal text only.
- Scenario `config`, step `daemon log lines`, at `.journal{0}` (text)
- Expected `push send failed Error: getaddrinfo EAI_AGAIN push.example.invalid`
- Got `push send failed Error: getaddrinfo EAI_AGAIN push.example.invalid [code EAI_AGAIN]`
- Also in 2 more: `machines-tailnet: daemon log lines`, `knowledge: daemon log lines`

## orq-root-6

### Reorder without `ids`: another error message

- Kind: wording
- TypeScript: `apps/daemon/src/sessions.ts`, SessionManager.reorder, called from index.ts POST /api/sessions/reorder; Rust `src/sessions.rs`
- `{}` leaves `ids` undefined: V8 says "Cannot read properties of undefined (reading 'forEach')"; Rust answers "ids.forEach is not a function", which is V8's message for an `ids` that is there but no array. Same status 500.
- Scenario `terminals-tmux`, step `POST /api/sessions/reorder`, at `.json.message` (text)
- Expected `Cannot read properties of undefined (reading 'forEach')`
- Got `ids.forEach is not a function`
- Also in 3 more: `terminals-tmux: daemon log lines`, `terminals-direct: POST /api/sessions/reorder`, `terminals-direct: daemon log lines`

## Key order

The keys and values are the same, their order is not: TypeScript writes the order in which the object was put together, the port the order of the declaration (PORTING.md). A client that parses the JSON does not notice; files on disk and texts made with JSON.stringify do. One example each; optional fields move the same way.

| crate | object | made in | expected | got | steps |
| --- | --- | --- | --- | --- | ---: |
| orq-html-preview-1 | a plugin's state in plugins.json | `plugins/plugins-service.ts` | `engine,lastCheckAt,lastError` | `lastCheckAt,lastError,engine` | 1 |
| orq-knowledge-1 | a graph's status and graph.json | `knowledge/service.ts` | `version,id,name,description,globalChats,subject,createdAt,updatedAt,lineageId` | `version,id,name,description,globalChats,subject,lineageId,createdAt,updatedAt` | 1 |
| orq-workflows-3 | the blocks of a run (`WorkflowRunBlock`) (fields are added as the block goes through its states; also in run.json) | `workflows/engine.ts` | `nodeId,name,type,status,attempt,pass,passes,passAttemptBase,loopEdgeId,queuedAt,startedAt,logs,output,handle,endedAt` | `nodeId,name,type,status,attempt,pass,queuedAt,startedAt,logs,output,handle,endedAt,passes,passAttemptBase,loopEdgeId` | 1 |
