# Differences between the TypeScript and the Rust daemon

Written by `node findings.mjs` from 2 runs of every scenario, `ts` (expected) against `rs` (got). Of 46 scenarios 10 are the same, 22 differ in nothing but the order of JSON keys, 14 in more.
Rust binary of 2026-12-26T14:16:24.518Z, built from the working tree at 4fa42f017. A finding is one likely cause and lists the steps it shows in; reproduce it with `node run.mjs --only <scenario>`. The causes are in `findings-notes.mjs`.

| crate | behaviour | timing | wording | unexplained | key order |
| --- | ---: | ---: | ---: | ---: | ---: |
| orq-root-3 | 1 |  |  |  | 2 |
| claude-sdk | 1 |  |  |  |  |
| orq-adapter-grok-3 | 1 |  |  |  |  |
| orq-root-7 | 1 |  |  |  |  |
| orq-html-preview-1 |  | 1 |  |  | 1 |
| orq-knowledge-1 |  | 1 |  |  | 1 |
| orq-session-profiles-3 |  | 1 |  |  | 1 |
| orq-agent-host-store-1 |  | 1 |  |  |  |
| orq-root-6 |  |  | 1 |  | 2 |
| orq-root-5 |  |  | 1 |  | 1 |
| fastify |  |  | 1 |  |  |
| unassigned |  |  |  | 1 |  |
| orq-adapter-claude-1 |  |  |  |  | 2 |
| orq-adapter-codex-4 |  |  |  |  | 2 |
| orq-agent-host-orchestration-4 |  |  |  |  | 2 |
| orq-api-agent-chat-9 |  |  |  |  | 2 |
| orq-workflows-2 |  |  |  |  | 2 |
| orq-adapter-claude-2 |  |  |  |  | 1 |
| orq-adapter-claude-4 |  |  |  |  | 1 |
| orq-adapter-grok-2 |  |  |  |  | 1 |
| orq-agent-host-orchestration-2 |  |  |  |  | 1 |
| orq-agent-profile-2 |  |  |  |  | 1 |
| orq-agent-profile-adapters-2 |  |  |  |  | 1 |
| orq-boxes-providers-2 |  |  |  |  | 1 |
| orq-secret-files-1 |  |  |  |  | 1 |
| orq-workflows-3 |  |  |  |  | 1 |
| orq-workflows-agent-3 |  |  |  |  | 1 |
| orq-workflows-gates-1 |  |  |  |  | 1 |
| **all** | 4 | 4 | 3 | 1 | 29 |

## orq-root-3

### HTTP block: a configured header is sent after the default content type

- Kind: behaviour
- TypeScript: `apps/daemon/src/workflows/nodes/http.ts`; Rust `src/workflows/nodes/http.rs`
- The request carries `connection, x-key, content-type`; Rust sends `connection, content-type, x-key`. Visible to the server and in the block's output text.
- Scenario `workflows-runs`, step `everything`, at `.json.run.blocks.Ask.output.body.headers` (key order)
- Expected `connection,x-key,content-type,accept,accept-language,sec-fetch-mode,user-agent,accept-encoding,content-length`
- Got `connection,content-type,x-key,accept,accept-language,sec-fetch-mode,user-agent,accept-encoding,content-length`
- Also in 3 more: `workflows-runs: GET /api/workflow-runs/<id>/nodes/Ask/output`, `workflows-runs: again from the switch`, `workflows-runs: appdir on disk`

## claude-sdk

### Claude: an approval, a question or a proposed plan overtakes the tool rows sent before it

- Kind: behaviour
- TypeScript: the SDK's Query read loop (Rust `src/query.rs`, `take`: `asked` runs at once, a message waits in the queue)
- The CLI writes the `tool_use` stream events, then `can_use_tool`. In TypeScript the thread has `tool.started`, `tool.updated`, `approval.requested`; in Rust `approval.requested` comes first, so the chat shows the approval above its tool. The control request is handled while earlier messages still wait to be read by the adapter.
- Scenario `restart-claude`, step `an approval that outlived the daemon: the thread`, at `.json.thread.items[6]` (row order)
- Expected `activity tool.started at 6`
- Got `at 7`
- Also in 19 more: `restart-claude: appdir on disk`, `chat-claude: bash touch refused.txt, answered: the thread`, `chat-claude: write two.txt second; write two.txt third, answered: the thread`, `chat-claude: ask, answered: the thread`, `chat-claude: todo; plan Do it well; say All planned: the thread`, `chat-claude: interrupted: the thread`, …

## orq-adapter-grok-3

### Grok: `session/cancel` is sent before the open question is answered

- Kind: behaviour
- TypeScript: `apps/daemon/src/agent-host/adapters/grok/session.ts`, interrupt (settles open requests, then sends session/cancel); Rust `src/agent_host/adapters/grok/session.rs`
- On an interrupt TypeScript first answers the open `_x.ai/ask_user_question` with `{"outcome":"cancelled"}` and then sends `session/cancel`; Rust sends them the other way round (seen in what the fake CLI received), so the CLI ends the tool call itself.
- Scenario `chat-grok`, step `ask, answered: the thread`, at `.json.thread.items[33].payload.detail` (text)
- Expected `{"outcome":"cancelled"}`
- Got `{}`
- Also in 6 more: `chat-grok: todo; plan Do it well; say All planned: the thread`, `chat-grok: interrupted: the thread`, `chat-grok: compacted: the thread`, `chat-grok: at the end: the event log`, `chat-grok: what the CLI was asked`, `chat-grok: appdir on disk`

## orq-root-7

### Git log: a `skip` that is no number answers an empty list

- Kind: behaviour
- TypeScript: apps/daemon/src/index.ts GET /api/git/log, GitService.log
- TypeScript passes `--skip=NaN` on and git (2.43) reads it as 0: the answer is the whole first page. Rust answers `[]` since 5af66cc74, on the assumption that git refuses it.
- Scenario `git`, step `log&skip=x&limit=-4`, at `.json[0]` (only left)
- Expected `{"sha":"5680e70500d72390648e76fbce79c42586731528","shortSha":"5680e70","parents":["42f52fc572f813fc0db3824167006b25103c9bd6"],"subject":"from the daemon ñ","body":"body\nlines\n","authorName":"Diff Harness","authorEmail"…`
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
- Expected `{"id":"bb538ad0-0855-4a2f-82a4-e700a56effce","channel":"knowledge","type":"knowledge.graph-status","createdAt":"2026-12-26T14:48:07.384Z","payload":{"graphId":"kg_7rpa3kshg3","enabled":true,"installed":false,"entries":0,…`
- Got `(absent)`

## orq-session-profiles-3

### Agent Profiles are prepared before the CLI's version is known, at every start

- Kind: timing
- TypeScript: `apps/daemon/src/session-profiles/lifecycle.ts`, start / fingerprint (cliVersion comes from registry.ts detectVersions, which runs in the background); Rust `src/session_profiles/lifecycle.rs`
- The fingerprint holds the CLI version. Rust starts so fast that the version is still unknown (`cli: null`), so a prepared version that is current is made again, and once more later: the profile answers `preparing` after a restart and one more prepared folder stays behind. TypeScript has the same race but in practice the detection wins.
- Scenario `cross-live`, step `appdir on disk`, at `.daemon/session-profiles/prepared/5d6163a2-988a-40e6-acee-bfbd7b44b3e5/claude/shared/v-a5f9276f953d-my4j8072-3c844b81` (only right)
- Expected `(absent)`
- Got `{"dir":"700"}`
- Also in 2 more: `cross-live: GET /api/session-profiles`, `cross-live: GET /api/session-profiles/<id>`

## orq-agent-host-store-1

### A deleted chat's folder is still there 20 seconds later

- Kind: timing, seen in an earlier run only
- TypeScript: `apps/daemon/src/agent-host/store/index.ts`, deleteThread; Rust `src/agent_host/store/mod.rs`
- Seen once, on a loaded machine, and not again in 40 runs of the scenario alone: `control_session close` right after a rewind left `agent/threads/<id>` in place. Either the deletion never came to its `rm`, or something wrote to the thread after it (the log, the raw log and a checkpoint all make the folder).
- Scenario `mcp`, step `control_session {"action":"close"}` (timed out)
- Expected `the thread's folder is gone`
- Got `it is there`

## orq-root-6

### Reorder without `ids`: another error message

- Kind: wording
- TypeScript: `apps/daemon/src/sessions.ts`, SessionManager.reorder, called from index.ts POST /api/sessions/reorder; Rust `src/sessions.rs`
- `{}` leaves `ids` undefined: V8 says "Cannot read properties of undefined (reading 'forEach')"; Rust answers "ids.forEach is not a function", which is V8's message for an `ids` that is there but no array. Same status 500.
- Scenario `terminals-tmux`, step `POST /api/sessions/reorder`, at `.json.message` (text)
- Expected `Cannot read properties of undefined (reading 'forEach')`
- Got `ids.forEach is not a function`
- Also in 3 more: `terminals-tmux: daemon log lines`, `terminals-direct: POST /api/sessions/reorder`, `terminals-direct: daemon log lines`

## orq-root-5

### Journal: a caught error's own properties are printed another way

- Kind: wording
- TypeScript: `apps/daemon/src/push.ts`, logger.error("push send failed", error) and other console.error(error) calls; Rust `src/push.rs`
- Node prints an error's properties on lines of their own (`errno: -3001,` `code: 'EAI_AGAIN',` …, `step: 'download'`); Rust adds `[code EAI_AGAIN]` to the first line and leaves the others out. Journal text only.
- Scenario `config`, step `daemon log lines`, at `.journal{0}` (text)
- Expected `push send failed Error: getaddrinfo EAI_AGAIN push.example.invalid`
- Got `push send failed Error: getaddrinfo EAI_AGAIN push.example.invalid [code EAI_AGAIN]`
- Also in 2 more: `machines-tailnet: daemon log lines`, `knowledge: daemon log lines`

## fastify

### Request log: the static server's errors carry a `name`

- Kind: wording
- TypeScript: @fastify/send's http-errors as pino's err serializer writes them
- `err.name` (`ForbiddenError`, `BadRequestError`, …) is in the Rust log line and not in the TypeScript one. Log file only.
- Scenario `web`, step `daemon log lines`, at `.requests{0}.err.name` (only right)
- Expected `(absent)`
- Got `ForbiddenError`

## unassigned

### todos-prompts: appdir after unreadable files

- Kind: unexplained, seen in 1 of 2 runs
- Scenario `todos-prompts`, step `appdir after unreadable files`, at `.daemon/saved-prompts.json.corrupt-2026-12-26T14-53-44-684Z` (only left)
- Expected `{"file":"600","body":"{ not json"}`
- Got `(absent)`

## Key order

The keys and values are the same, their order is not: TypeScript writes the order in which the object was put together, the port the order of the declaration (PORTING.md). A client that parses the JSON does not notice; files on disk and texts made with JSON.stringify do. One example each; optional fields move the same way.

| crate | object | made in | expected | got | steps |
| --- | --- | --- | --- | --- | ---: |
| orq-adapter-claude-1 | a turn's `tokenUsage` (each adapter's own literal: claude/usage.ts, codex/usage.ts, grok/history.ts, opencode) | `agent-host/adapters/claude/usage.ts` | `usageStatus,usageScope,inputTokens,outputTokens,cachedInputTokens,cacheCreationTokens,reasoningTokens,hasSubagents` | `usageScope,cachedInputTokens,cacheCreationTokens,reasoningTokens,hasSubagents,usageStatus,inputTokens,outputTokens` | 43 |
| orq-adapter-claude-1 | a usage window | `agent-host/adapters/claude/usage.ts` | `id,kind,label,windowDurationMins,usedPercent,resetsAt` | `id,kind,label,usedPercent,resetsAt,windowDurationMins` | 2 |
| orq-adapter-claude-2 | a provider's models (also codex, opencode and grok) | `agent-host/adapters/claude/models.ts` | `slug,name,shortName,isDefault,capabilities,subProvider,autoCompact` | `slug,name,shortName,subProvider,isDefault,capabilities,autoCompact` | 4 |
| orq-adapter-claude-4 | a provider's capabilities | `agent-host/adapters/claude/probe.ts` | `sessionModelSwitch,showPlanModeToggle,reportsContextWindow,supportsConversationRollback,supportsSessionFork,compaction` | `sessionModelSwitch,supportsConversationRollback,supportsSessionFork,showPlanModeToggle,reportsContextWindow,compaction` | 4 |
| orq-adapter-codex-4 | a question's fields (also grok's and claude's) | `agent-host/adapters/codex/normalise.ts` | `id,header,question,options,allowCustomAnswer,isOther,multiSelect` | `id,header,question,options,allowCustomAnswer,multiSelect,isOther` | 16 |
| orq-adapter-codex-4 | `additionalContext` sent to Codex (on the wire to the CLI) | `agent-host/adapters/codex/session-tools.ts` | `kind,value` | `value,kind` | 1 |
| orq-adapter-grok-2 | an MCP server sent to Grok (on the wire to the CLI) | `agent-host/adapters/grok/session-tools.ts` | `type,name,url,headers` | `type,headers,name,url` | 1 |
| orq-agent-host-orchestration-2 | an event in events.ndjson (the order in the log lines: type and payload before occurredAt, in the durable record) | `agent-host/orchestration/events.ts` | `eventId,threadId,type,payload,occurredAt,commandId,causationEventId,metadata,seq` | `eventId,threadId,occurredAt,commandId,causationEventId,metadata,type,payload,seq` | 24 |
| orq-agent-host-orchestration-4 | a thread's `session` (in answers, events.ndjson, state.json and meta.json) | `agent-host/orchestration/orchestrator.ts` | `status,activeTurnId,providerThreadId,resumeCursor` | `status,resumeCursor,providerThreadId,activeTurnId` | 116 |
| orq-agent-host-orchestration-4 | a receipt in receipts.json | `agent-host/orchestration/orchestrator.ts` | `commandId,threadId,status,acceptedAt,seq` | `commandId,threadId,seq,status,acceptedAt` | 14 |
| orq-agent-profile-2 | the instruction file's info | `agent-profile/service.ts` | `path,exists,bytes,lines,revision,warnings,mtime` | `path,exists,bytes,lines,mtime,revision,warnings` | 9 |
| orq-agent-profile-adapters-2 | an item of the agent's own configuration (and adapters/grok, codex, opencode) | `agent-profile/adapters/claude/index.ts` | `id,kind,name,enabled,toggleable,editable,deletable,source,path,meta,locked,warnings,revision` | `id,kind,name,enabled,toggleable,editable,deletable,locked,source,path,revision,warnings,meta` | 28 |
| orq-api-agent-chat-9 | a message item (`messageKind`, `reasoningKind`, `context`, `attachments` and `agentId` are appended) | `packages/api/src/agent-chat/fold.ts` | `kind,id,role,text,turnId,streaming,createdAt,updatedAt,messageKind` | `kind,id,role,text,turnId,messageKind,streaming,createdAt,updatedAt` | 108 |
| orq-api-agent-chat-9 | a turn (`causedBy`) | `packages/api/src/agent-chat/fold.ts` | `turnId,state,turnCount,requestedAt,startedAt,completedAt,assistantMessageId,userMessageId,interactionMode,model,causedBy,tokenUsage,totalCostUsd` | `turnId,state,turnCount,requestedAt,startedAt,completedAt,assistantMessageId,userMessageId,interactionMode,model,tokenUsage,totalCostUsd,causedBy` | 2 |
| orq-boxes-providers-2 | a box provider's credential fields (each provider's literal) | `boxes/providers/upcloud.ts` | `id,label,secret,optional,placeholder,help` | `id,label,secret,placeholder,help,optional` | 3 |
| orq-html-preview-1 | a plugin's state in plugins.json | `plugins/plugins-service.ts` | `engine,lastCheckAt,lastError` | `lastCheckAt,lastError,engine` | 1 |
| orq-knowledge-1 | a graph's status and graph.json | `knowledge/service.ts` | `graphId,enabled,installed,entries,concepts,edges,collections,failedEntries,linking,lastRun,recentRuns,workers,tokens,lastError,embeddingModelReady,conceptMerges,relink` | `graphId,enabled,installed,entries,concepts,edges,collections,failedEntries,linking,lastRun,recentRuns,workers,tokens,lastError,embeddingModelReady,relink,conceptMerges` | 3 |
| orq-root-3 | a recent project | `recent-projects.ts` | `workspace,name,path,lastInteractedAt,interactionCount` | `name,workspace,path,lastInteractedAt,interactionCount` | 32 |
| orq-root-3 | a branch | `git.ts` | `name,current,ahead,behind,upstream` | `name,current,upstream,ahead,behind` | 2 |
| orq-root-5 | a process and its detail | `system-status.ts` | `pid,ppid,name,cmdline,rssBytes,managed,stoppable,role,cpuPercent,diskReadBps,diskWriteBps,state,threads,startedAt,user` | `pid,ppid,name,cmdline,rssBytes,managed,stoppable,role,cpuPercent,state,threads,user,startedAt,diskReadBps,diskWriteBps` | 3 |
| orq-root-6 | a session (what is known of the chat is merged in last) | `sessions.ts` | `id,kind,refId,title,projectPath,cwd,cols,rows,status,order,createdAt,chatPending,profileId,hasPendingApprovals,hasPendingUserInput,hasActionableProposedPlan,backgroundLiv…` | `id,kind,refId,title,projectPath,cwd,cols,rows,status,order,createdAt,activity,hasPendingApprovals,hasPendingUserInput,hasActionableProposedPlan,backgroundLiveness,latestT…` | 16 |
| orq-root-6 | a registry entry (`resolvedBin`, `version`, `chat` and `installError` are patched in) | `registry.ts` | `id,name,kind,bin,resolvedBin,enabled,installState` | `id,name,kind,bin,enabled,resolvedBin,installState` | 3 |
| orq-secret-files-1 | a repository in the secret files' index | `secret-files/vault-store.ts` | `repoKey,updatedAt,label` | `repoKey,label,updatedAt` | 2 |
| orq-session-profiles-3 | an Agent Profile's item (`kind` comes after the common fields) | `session-profiles/service.ts` | `id,name,enabled,agents,description,createdAt,updatedAt,kind` | `id,kind,name,enabled,agents,description,createdAt,updatedAt` | 17 |
| orq-workflows-2 | a workflow's summary (`errorCount`, `lastRun` and `notify` are appended) | `workflows/summary.ts` | `id,name,enabled,revision,project,triggers,nodeCount,errorCount,lastRun,activeRuns,notify,createdAt,updatedAt` | `id,name,enabled,revision,project,triggers,nodeCount,errorCount,activeRuns,createdAt,updatedAt,notify,lastRun` | 7 |
| orq-workflows-2 | a run and its summary (`summaryOf` and the engine append skipReason, endedAt, durationMs) | `workflows/run-context.ts` | `id,workflowId,workflowName,status,trigger,test,queuedAt,skipReason,endedAt,durationMs` | `id,workflowId,workflowName,status,skipReason,trigger,test,queuedAt,endedAt,durationMs` | 3 |
| orq-workflows-3 | the blocks of a run (`WorkflowRunBlock`) (fields are added as the block goes through its states; also in run.json) | `workflows/engine.ts` | `nodeId,name,type,status,attempt,queuedAt,startedAt,output,handle,endedAt` | `nodeId,name,type,status,attempt,queuedAt,startedAt,endedAt,output,handle` | 19 |
| orq-workflows-agent-3 | the hops of an agent block | `workflows/agent/executor.ts` | `agent,model,accountId,accountLabel,sessionId,startedAt,via,endedAt` | `agent,model,accountId,accountLabel,sessionId,startedAt,endedAt,via` | 2 |
| orq-workflows-gates-1 | an open gate (`workflowName` and `projectPath` are spread in last) | `workflows/gates/host.ts` | `gateId,runId,workflowId,nodeId,nodeName,source,question,details,choices,decider,phase,openedAt,phaseStartedAt,phaseDeadlineAt,escalated,workflowName,projectPath` | `gateId,runId,workflowId,workflowName,projectPath,nodeId,nodeName,source,question,details,choices,decider,phase,openedAt,phaseStartedAt,phaseDeadlineAt,escalated` | 3 |
