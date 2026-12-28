# Generated ACP types

Plain-TypeScript data for the Agent Client Protocol, for the Grok adapter's ACP client to import.
No Effect, no runtime dependency, no validation library — types plus `as const` tables.
Only what the ACP adapters use is here: the roots listed in `trim.mjs`, and the types those need.

## Files

| File | Contents | Produced by |
|---|---|---|
| `meta.ts` | `ACP_PROTOCOL_VERSION` | `meta.unstable.json`, then `trim.mjs` |
| `schema.ts` | One type alias per kept `$defs` entry, alphabetical | `schema.unstable.json`, then `trim.mjs` |
| `xai.ts` | The `x.ai/*` extension surface: method names in both spellings, a catalog with an `observed` flag per entry, and the payload types | **hand-written** from the captures + T3 Code |
| `trim.mjs` | The roots, and the filter that writes `meta.ts` and `schema.ts` from the generator's full output | hand-written |

## Source and ref

```
https://github.com/agentclientprotocol/agent-client-protocol/releases/download/v0.11.3/schema.unstable.json
https://github.com/agentclientprotocol/agent-client-protocol/releases/download/v0.11.3/meta.unstable.json
```

`v0.11.3` is the exact release T3 Code pins — `packages/effect-acp/scripts/generate.ts:16`
(`const CURRENT_SCHEMA_RELEASE = "v0.11.3"`) — so these types and T3's
`packages/effect-acp/src/_generated/` describe the same protocol.

The Grok CLI this was validated against (1.0.34) negotiates `protocolVersion: 1`, matching
`ACP_PROTOCOL_VERSION`.

## How to regenerate

The generator is scratch tooling, not part of the repo; the trim after it is. The full output is not
committed: only `trim.mjs`' result is.

1. Download the two assets for the target release into a working directory.
2. In that directory write the full `schema.ts`: this folder's header comment, a line
   `// N type definitions, alphabetical.`, then walk `$defs` and emit one `export type` per entry:
   - `$ref: "#/$defs/X"` → `X`
   - `const` → a string/number literal; `enum` → a union of literals
   - `oneOf` / `anyOf` → a union; `allOf` → an intersection (a discriminated `oneOf` member is
     `Base & { tag: "literal" }`)
   - `type: ["integer","null"]` → `number | null`
   - `type: "array"` → `ReadonlyArray<T>`; `additionalProperties: true` → an index signature
   - every property `readonly`, and optional unless listed in `required`
   - the first sentence of `description` becomes a JSDoc line
3. `Error` is emitted as **`AcpError`** so it cannot shadow the global `Error` type. It is the only
   rename.
4. Beside it write the full `meta.ts`: the method tables and `ACP_PROTOCOL_VERSION` (`version` in
   `meta.unstable.json`), each an `export const`. In both files a blank line stands between two
   declarations and none inside one.
5. Bump `Release` in the header comments and run `node trim.mjs <that directory>`. It keeps `ROOTS`
   and everything they reference, and fails on a root the release no longer declares.
6. Write the Rust types from the result: `node apps/daemon-rs/crates/orq-adapter-grok-1/generate.mjs`.
   So both daemons have the same set.
7. Typecheck the daemon and run the tests of both Grok adapters.

To use a type that is not here, add it to `ROOTS` and repeat from step 5. For v0.11.3 the full
`schema.ts` and `meta.ts` are also in this repository's history: `git show 0cbae3120:<path>`.

`xai.ts` is **not** regenerable — xAI publishes no schema. Re-derive it from a fresh capture and
keep the `observed` / `observedSpelling` / `observedWrapped` flags honest: `observed: false` means
"T3 registers it, we have never seen it", and nothing should depend on such an entry.

## Using it

The types describe what the adapters read; they validate nothing. A method or an update that has no
type here still arrives, and must take the documented fallback (surface it plus a `runtime.warning`),
never silent loss. `XAI_EXTENSION_CATALOG` lists the `x.ai/*` methods seen in the captures.

Read `../../../../../../test/fixtures/grok/README.md` ("Protocol observations") before writing the
client. Several of the shapes here are advertised by the protocol but never used by Grok, and
several things Grok does are not in the protocol at all.
