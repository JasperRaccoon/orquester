# Differences between the TypeScript and the Rust daemon

Written by `node findings.mjs` from one run of every scenario, `ts` (expected) against `rs` (got). Of 65 scenarios 61 are the same, 4 differ in nothing but the order of JSON keys, 0 in more.
Rust binary of 2026-12-26T18:38:29.352Z, built from the working tree at a5b3887b8. A finding is one likely cause and lists the steps it shows in; reproduce it with `node run.mjs --only <scenario>`. The causes are in `findings-notes.mjs`.

| crate | timing | key order |
| --- | ---: | ---: |
| orq-agent-host-store-1 | 1 |  |
| orq-desktops-1 | 1 |  |
| orq-agent-chat-6 |  | 1 |
| orq-boxes-lends-1 |  | 1 |
| orq-desktops-automation-1 |  | 1 |
| orq-session-profiles-2 |  | 1 |
| **all** | 2 | 4 |

## orq-agent-host-store-1

### A deleted chat's folder is still there 20 seconds later

- Kind: timing, seen in an earlier run only
- TypeScript: `apps/daemon/src/agent-host/store/index.ts`, deleteThread; Rust `src/agent_host/store/mod.rs`
- Seen once, on a loaded machine, and not again in 40 runs of the scenario alone: `control_session close` right after a rewind left `agent/threads/<id>` in place. Either the deletion never came to its `rm`, or something wrote to the thread after it (the log, the raw log and a checkpoint all make the folder).
- Scenario `mcp`, step `control_session {"action":"close"}` (timed out)
- Expected `the thread's folder is gone`
- Got `it is there`

## orq-desktops-1

### The first program of a new desktop may open its window before the window manager runs

- Kind: timing, seen in an earlier run only
- TypeScript: `apps/daemon/src/desktops/manager.ts`, startHost, then launchApp; `ready` is written by assets/desktop-host.sh just before it starts Openbox; Rust `src/desktops/manager.rs`
- The window is then never listed (`windows: []`) and cannot be focused, though the program runs. The gap is in the script, so TypeScript has it too, but Rust starts the program sooner after `ready`: seen on 3 of 8 Rust desktops and 2 of about 50 TypeScript ones on a loaded machine. The scenario now lets its program wait for the window manager.
- Scenario `desktops`, step `a running desktop`, at `.json[0].windows` (timed out)
- Expected `[{"title":"Notes",…}]`
- Got `[]`

## Key order

The keys and values are the same, their order is not: TypeScript writes the order in which the object was put together, the port the order of the declaration (PORTING.md). A client that parses the JSON does not notice; files on disk and texts made with JSON.stringify do. One example each; optional fields move the same way.

| crate | object | made in | expected | got | steps |
| --- | --- | --- | --- | --- | ---: |
| orq-agent-chat-6 | a posted message in agent-reply-outbox.json (`messageId` comes last) | `agent-chat/replies.ts` | `commandId,seq,at,inputHash,messageId` | `commandId,seq,messageId,at,inputHash` | 1 |
| orq-boxes-lends-1 | an account lent to a machine (`status` and `statusMessage` come before `tokenExpiresAt`) | `boxes/lends/service.ts` | `id,accountId,agent,label,threadId,purposeNote,createdAt,expiresAt,status,statusMessage,tokenExpiresAt,home,boxId` | `id,accountId,agent,label,threadId,purposeNote,createdAt,expiresAt,tokenExpiresAt,status,statusMessage,home,boxId` | 2 |
| orq-desktops-automation-1 | an entry of a desktop's action log (`id` and `at` come last; in answers and in `desktop.action`) | `desktops/action-log.ts` | `actor,kind,summary,screenshotId,ok,id,at` | `id,at,actor,kind,summary,screenshotId,ok` | 24 |
| orq-session-profiles-2 | an item imported into an Agent Profile (`kind`, `name` and `description` come last; in profile.json) | `session-profiles/imports.ts` | `id,enabled,agents,createdAt,updatedAt,kind,name,description` | `id,name,enabled,agents,description,createdAt,updatedAt,kind` | 1 |
