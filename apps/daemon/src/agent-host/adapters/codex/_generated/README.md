# Generated `codex app-server` protocol bindings

Captured from **`codex-cli 0.154.0`** on **2026-09-21**: the part of the protocol this program uses, not all
of it. `regenerate-meta.mjs` writes everything else in this directory but `index.ts` and this file; nothing it writes is
edited by hand. Orquester's equivalent of T3 Code's `packages/effect-codex-app-server/src/_generated/`.

## Layout

| Path | What |
|---|---|
| `protocol/` | 422 of the types `codex app-server generate-ts --experimental` writes, each file exactly as it wrote it, and its two `index.ts` barrels without the lines of the other types. Root = the v1/legacy surface; `protocol/v2/` = the current API (`thread/*`, `turn/*`, `item/*`, `account/*`, …); `protocol/serde_json/JsonValue.ts` = the `serde_json::Value` escape hatch. |
| `meta.ts` | A typed `…ByMethod` interface of params (and results) per direction, the method unions, and `SERVER_REQUEST_METHODS`, the one method table that is read at run time. |
| `regenerate-meta.mjs` | Writes both. Plain Node, no deps; not part of the TypeScript program (`allowJs: false`). |
| `index.ts` | Barrel. `export type * as CodexProtocol from "./protocol"` + `export * from "./meta"`. |

What is kept follows from its roots:

- the 24 client→server requests in `CLIENT_REQUESTS` of `regenerate-meta.mjs`, which are the ones the chat adapter sends
  (0.154.0 has 162);
- **every** server→client request (11) and server notification (83), used or not. The switch in `../normalise.ts` is exhaustive
  over the notifications, so a CLI that adds one is a type error there; one this build has never seen is a
  `runtime.warning` at run time;
- the types those name, and what those types import.

`apps/daemon/src/agent-profile/adapters/codex/codex-config-client.ts` sends `config/batchWrite`, `plugin/*`, `marketplace/*`,
`hooks/list` and `skills/config/write` with types of its own, so those are not here.

```ts
import { type CodexProtocol, SERVER_REQUEST_METHODS } from "./_generated";
type StartParams = CodexProtocol.v2.ThreadStartParams;
type Approval = CodexProtocol.v2.CommandExecutionApprovalDecision;
```

The generated files use extensionless relative imports, which is what the daemon already does
(`moduleResolution: "Bundler"`, tsx at runtime). They typecheck under the repo's strict
`tsconfig.base.json` **unmodified** — there is no `@ts-nocheck` anywhere in this directory.

## Regenerating

For a newer CLI, or to send one more request: add its method to `CLIENT_REQUESTS` and run the CLI of the version you want
(`codex --version`). The full output is the input of the script and is not committed.

```sh
SCRATCH=$(mktemp -d)
codex app-server generate-ts --experimental --out "$SCRATCH"

node apps/daemon/src/agent-host/adapters/codex/_generated/regenerate-meta.mjs "$SCRATCH" "<codex version>"
pnpm --filter @orquester/daemon typecheck
```

The script stops at a method whose result type the `<Base>Params → <Base>Response` rule cannot find; add that one to
`RESULT_OVERRIDES` rather than guessing in the adapter.

Then the Rust twins, which are written from the files here. Give `apps/daemon-rs/plan/PORTMAP.tsv` and `plan/units.json` a
line for every new file of `protocol/` (a type goes to `orq-adapter-codex-1`, or to `-2` when it names a type of `-2`) and
remove the lines of files that are gone:

```sh
cd apps/daemon-rs
for crate in 1 2 3; do node crates/orq-adapter-codex-1/generate.mjs orq-adapter-codex-$crate; done
node crates/orq-adapter-codex-2/generate-meta.mjs
```

`generate-json-schema` produces the same protocol as JSON Schema (draft-07), including a bundled
`codex_app_server_protocol.schemas.json` and a v2-only bundle. It is **not** committed — nothing
in Orquester validates Codex frames at runtime (the adapter is a normaliser, not a validator), so
it would be 5.4 MB of dead weight. Regenerate it on demand if you ever need runtime validation.

## Stable vs `--experimental` — why we ship the experimental output

`generate-ts` without `--experimental` emits a *subset*: fewer client-request methods, one
fewer server-request method, and — the reason this matters — **fewer fields on types the stable
server actually sends**. The one that bites:

```
# stable generator output, v2/CommandExecutionRequestApprovalParams.ts
proposedNetworkPolicyAmendments?: Array<NetworkPolicyAmendment> | null};
                                                                     ^ ends here
```

but the shipped 0.154.0 server sends, on every command approval (see
`apps/daemon/test/fixtures/codex/02-command-approval-accept.ndjson`):

```json
{"method":"item/commandExecution/requestApproval","id":0,"params":{ … ,
 "proposedExecpolicyAmendment":["ls","-1"],
 "availableDecisions":["accept",{"acceptWithExecpolicyAmendment":{"execpolicy_amendment":["ls","-1"]}},"cancel"]}}
```

`availableDecisions` — the field the UI needs in order to render the provider's own button set
(§4.3) — exists **only** in the `--experimental` output. Likewise `additionalPermissions`. So the
stable output would silently under-describe real traffic. Several experimental-only methods answer
perfectly well on the stable binary (`collaborationMode/list` is in the probe fixture), so being
experimental says nothing about whether a request may be sent.

## Method catalogue vs T3 Code

T3's `meta.gen.ts` header pins upstream protocol ref `678157acaa819d5510adfe359abb5d0392cfe461`.
Diffed against the full 0.154.0 output:

**Nothing was removed or renamed.** Every method T3 knows still exists, spelled the same way.
The catalogue only grew.

- **client→server requests: 92 → 162 (+70).**
  `server/diagnostics`, `userVerification/{status,enroll,delete,verify}`,
  `thread/{increment_elicitation,decrement_elicitation}`,
  `thread/queue/{add,list,update,delete,reorder,start}`, `thread/section/move`,
  `thread/settings/update`, `thread/memoryMode/set`, `memory/reset`,
  `thread/backgroundTerminals/{clean,list,terminate}`, **`thread/revert`**,
  `project/{list,read,create,import,update,move,delete}`,
  `threadSection/{list,create,update,delete}`, `thread/{search,searchOccurrences}`,
  **`thread/turns/list`**, **`thread/items/list`**, `plugin/{search,reconcile}`,
  `turn/settings/update`,
  `thread/realtime/{start,appendAudio,appendText,appendSpeech,stop,listVoices}`,
  `thread/timeline/list`,
  `remoteControl/{enable,disable,status/read,pairing/start,pairing/status,client/list,client/revoke}`,
  **`collaborationMode/list`**, `mock/experimentalMethod`,
  `environment/{add,info,status}`, `mcpServer/event/stream/{start,stop}`,
  `account/bedrock/{discover,setup}`, `process/{spawn,writeStdin,kill,resizePty}`,
  `externalAgentConfig/import/recordHistory`,
  `fuzzyFileSearch/session{Start,Update,Stop}`.
  The three in bold matter for §4.5: the spec says `thread/turns/list` is "a raw call not in the
  generated meta" and that rollback is a two-path affair — in 0.154.0 `thread/turns/list`,
  `thread/items/list` and `thread/revert` are all first-class generated methods, and
  `thread/rollback` carries `/** DEPRECATED: `thread/rollback` will be removed soon. */`.
- **server→client requests: 10 → 11 (+1).** `currentTime/read` (experimental-only). All ten T3
  handles are unchanged, including the two legacy ones (`applyPatchApproval`,
  `execCommandApproval`) that T3 answers `-32601`.
- **server notifications: 72 → 83 (+11).** `thread/reverted`, `thread/queue/changed`,
  `project/changed`, `thread/project/updated`, `autoApprovalReview/strictReviewRequired`,
  `mcpServer/event/stream/notification`,
  `modelProvider/{authRecoveryStarted,authRecoveryCompleted}`,
  `thread/realtime/item/{started,transcript/delta,completed}`.
  `thread/reverted` is the one an adapter must handle: it is what `thread/revert` emits.
- **client→server notifications: 1 → 1.** Still only `initialized`.

## Transport, confirmed against the generated schema

The generated types have no `jsonrpc` field anywhere — `JSONRPCRequest` is
`{id, method, params?, trace?}` and `JSONRPCResponse` is `{id, result}`. NDJSON, one JSON object
per line, exactly as T3's `packages/effect-codex-app-server/src/protocol.ts` writes it. The
`trace` field (a W3C Trace Context) is new since T3's pin and is optional.
