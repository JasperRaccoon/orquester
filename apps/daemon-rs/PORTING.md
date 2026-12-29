# Porting guide: `apps/daemon` (TypeScript) → `apps/daemon-rs` (Rust)

The Rust daemon can stand in for the TypeScript one at any time: same appdir, same files on disk, same HTTP/WS/unix-socket
wire, same child processes, same log lines, same error strings. It must read what the TS daemon wrote and
the TS daemon must be able to read what it wrote. This is a literal port, not a redesign. When unsure,
the TypeScript source is the spec: read it, never guess from a name. An odd behaviour is kept.

Hosts and the packaged desktop app run the Rust daemon; `apps/daemon` stays the specification. A change of behaviour goes into
both daemons, with its tests, in the same change.

## Where things are
- Time zones: `rt::date`/`rt::intl` (or `node-tz` under them, Node 24's own tzdata). Never chrono-tz.
- `plan/PORTMAP.tsv`: every ported TS file → its crate and Rust module. One TS module = one Rust module, path mirrored
  (`src/boxes/hub/hub.ts` → `crates/orq-…/src/boxes/hub/hub.rs`; `index.ts` → `mod.rs`; `-`/`.` → `_`;
  packages live under `api_pkg/`, `config_pkg/`, `registry_pkg/`). First line of each module: `//! Port of <ts path>`.
- `plan/units.json`: per crate, its TS files and TS tests; `typescript-only` lists what has no Rust side (benchmarks; `evals/tool-use` with
  its `grade.test.ts` and `runtime.test.ts`, a tool developers run by hand that no daemon loads; hand-run integration checks; client code: message
  liveness, the starter templates and the step outline; `fixture-redaction.test.ts`, which checks the shared fixtures), and what has it outside the `orq-*`
  modules: small helpers, test helpers, and `local-time-zone` with its test (`crates/node-tz`). A new, moved or deleted TS file changes this
  file and `PORTMAP.tsv`. The crate graph is acyclic; never add an edge that closes a cycle. A type an *upstream* TS file
  only `import type`s from downstream (the `DaemonApi` family) is declared in the contracts crate
  (`mcp/daemon_api_contract.rs`) and re-exported by the module that owned it in TS.
- `crates/rt*`: Node/JS semantics. `crates/{zod,fastify,mcp-sdk,claude-sdk,toml-patch,jsonc,yaml-js,croner-js,…}`: ports
  of the npm libraries. Use them; do not reach for another crate that behaves "about the same", and do not
  re-implement a helper that is there. Missing something? Add it there, additively, with a test.
- `plan/LIBRARIES.md`: what each runtime/library crate exports and what its users must know. Read the sections of the crates you use.
- `assets/`: non-code files the daemon ships (scripts, prompts, locks), at the same relative path as under
  `apps/daemon/src`. Resolve with `rt::assets::path("desktops/assets/app-run.sh")`; TS `readFileSync(new URL(...))` → `rt::assets`.
  Files that are JavaScript because Node runs them ON ANOTHER MACHINE or run USER JavaScript stay JavaScript assets
  (workflow/box code hosts, device gate, hub launcher, NODE_OPTIONS preloads). `process.execPath` used to run such
  a file → `rt::process::node_path()`. A daemon-internal Node helper (history worker, image/zip workers, ssh
  ProxyCommand helper, agent-host entry) becomes a Rust thread or a subcommand of the `orquester-daemon` binary.

## Execution model (do not deviate)
- One OS thread runs everything, as in Node: tokio `current_thread` + `LocalSet`. State is `Rc`, `Cell`, `RefCell`. Futures are `!Send`.
  What is atomic in TS (no `await` in between) must stay atomic in Rust: never add an `.await` where TS has none.
- NEVER hold a `RefCell` borrow across an `.await` or while calling a callback, listener, trait-object or anything
  that can re-enter. Copy out, drop the borrow, then call. (clippy `await_holding_refcell_ref` is denied.) A borrow taken in the head of a
  `for`, `match`, `if let` or `while let` lives through its body, also when the head only takes the value out: `let` it first.
- An async TS call that is not awaited immediately STARTS RUNNING NOW. Rust futures are lazy: use
  `rt::spawn(fut)` (runs synchronously up to its first pending await, then in the background; returns a clonable
  `rt::Promise<T>`). `void foo()` → `rt::spawn(foo()).detach()`. `Promise.all/allSettled/race` → `rt::promise::{all, all_settled, race}`.
  Dropping a Rust future cancels it; a JS promise never cancels: put work that must finish in `rt::spawn`.
- Classes → `struct Foo` used as `Rc<Foo>` with interior mutability when shared; methods needing `this` later take `self: &Rc<Self>` or hold a
  `Weak`. Break reference cycles with `Weak` where the TS object is really dropped.
- CPU-heavy or blocking work goes to `rt::blocking(move || …)` only where TS used a worker, or for file/SQLite calls inside rt itself.
- Timers: `rt::time::{set_timeout, set_interval, sleep, now_ms}`; `unref` is a method. They honour tokio's paused clock, which tests use for `mock.timers`.
- `AbortSignal`/`AbortController` → `rt::abort`; `EventEmitter` → `rt::events::Emitter` (synchronous, ordered, re-entrant); streams → `rt::stream`.

## Errors
- `rt::Error` is the JS thrown value: `name`, `message`, `code`, `cause`, extra props, and a downcastable typed payload.
  `rt::Result<T>`. TS `class FooError extends Error` → a struct implementing `rt::ErrorClass`; `throw new FooError(..)` → `return Err(FooError{..}.into())`;
  `e instanceof FooError` → `e.downcast_ref::<FooError>()`; `e.code === "ENOENT"` → `e.code() == Some("ENOENT")`.
- fs/net/child errors carry Node's codes AND Node's message text (`ENOENT: no such file or directory, open '/x'`): they reach users.
- A TS `catch` that only guards against what a type rules out here has no counterpart, nor has its log line or fallback text: a listener
  or a stop that returns nothing, a thrown value that is no `Error` (`"Cannot read file."`), a field serde has already checked.
- `catch {}` in TS swallows; do the same, no added logging. Never `unwrap()`/`expect()` on something that can fail at run time; a panic
  ends its task and unwinds whoever awaits it, where TS answers one request with an error. Index with `.get()`.

## Data
- `interface`/`type` object → `struct` with the same name, `#[derive(Clone, Debug, Serialize, Deserialize)]`, `#[serde(rename_all = "camelCase")]`, same field ORDER (it is
  the JSON key order). `x?: T` → `Option<T>` + `skip_serializing_if = "Option::is_none"`. `T | null` → `Option<T>` serialised as null. `x?: T | null` → `Option<Option<T>>` with
  `rt::serde_ext::double_option`. Persisted/wire objects whose unknown keys TS keeps get `#[serde(flatten)] pub extra: serde_json::Map`.
- `interface A extends B` → a field with the flattened `B`, and `rt::extends!(A.field: B);`.
- String unions → `rt::string_enum! { pub enum Mode { Plan = "plan" } }` (add `, ..Other` when TS lets other spellings through); discriminated unions → `#[serde(tag = "...")]` enum. `unknown`/`any`/loosely read JSON → `serde_json::Value`.
- JSON that TS only casts (`JSON.parse(x) as Foo`, a peer's answer, an older file) never fails there on a missing or odd field: give such structs `#[serde(default)]`/`Option`, or keep the `Value`, so one unexpected field does not lose the whole record. Validate only where TS validates.
  TS reads provider frames through `support/frame-shape.ts`: a field of another type is a missing one. The typed structs and the `Value` readers (`json::get_str`, …) are that in Rust.
- `number`: integers (counts, ms timestamps, seq, pids, bytes) → `i64` with `rt::serde_ext::int` when it comes off the wire; anything that may be fractional → `f64`.
- `Record<string, T>`/`Map` → `IndexMap` (insertion order is observable); `Set` → `IndexSet`.
- Serialise only with `rt::json::{stringify, stringify_pretty}` (JS number format, key order). Parse with `rt::json::parse` (V8's error text).
- `.length`, `.slice`, `.substring`, `charCodeAt`, limits "in chars": UTF-16 units → `rt::str16`. Byte limits: `Buffer.byteLength` → `.len()`.
- `text.replace(/\s+/g, " ").trim()`, TS's `oneLine` → `str16::one_line`.
- Regex: `rt::re!(r"pattern", "gi")` (ECMAScript semantics). Not the `regex` crate: its `\w \d \b $` differ.
- `Date`, `toISOString`, `localeCompare`, `Intl`, `encodeURIComponent`, `URL`, base64, hashing → `rt::{date, intl, uri, url, base64, crypto}`.
- `.sort()` is stable, and default sort compares UTF-16 strings. `||` differs from `??`: empty string, 0 and false are falsy.
- zod schema → `zod` crate schema with the same modifiers, messages, and refinements; `.parse` output is then deserialised into the struct. Issue text is user-visible.

## Types and signatures
- Same names as TS: types `PascalCase`, functions/fields `snake_case` of the TS name, constants `SCREAMING_SNAKE` as in TS.
- `string` params → `&str`, stored → `String`; optional options-object → a `#[derive(Default)]` struct. An `async function` → `pub async fn` returning `rt::Result<T>`; a function that cannot throw returns `T`.
- Interface with methods, or an injected `deps` object → `trait` (`#[async_trait(?Send)]`) used as `Rc<dyn Trait>`; a lone injected function → `Rc<dyn Fn(A) -> R>`, async one → `Rc<dyn Fn(A) -> rt::LocalBoxFuture<'static, R>>`. Optional injected
  functions → `Option<…>` in a `…Deps` struct with public fields and the TS default applied in the constructor. Keep every injection seam: the tests use them.
- Everything exported in TS is `pub`; what TS keeps private is not. An export no Rust code needs may stay out: list it in the crate's `NOT_PORTED.md`.
- Re-exports stay re-exports (`pub use`). TS barrels are modules of `pub use`.

## Comments
Keep comments that state an invariant, a reason or a protocol fact, shortened where possible. Drop narration.

## Tests
- `foo.test.ts` → `foo_test.rs` beside `foo.rs`, `#[cfg(test)] #[path = "foo_test.rs"] mod foo_test;`. Port EVERY `test()/it()` with the same assertions; the test's name becomes the fn name (snake case, shortened) with
  the original title in a doc comment. Async tests: `#[rt::test]`; `mock.timers` → `#[rt::test(paused)]`. Table tests stay table tests.
- Fixtures are read from `apps/daemon/test/fixtures` and `apps/daemon/src/**/fixtures` through `rt::testing::fixture(..)`, never copied.
- `*.testing.ts`, fakes and harnesses are ordinary modules (other crates' tests use them).
- A test that only checks a TypeScript/Node artefact (tsx loading, type-level checks, the module graph) is listed in the crate's `NOT_PORTED.md` with the reason. Nothing else may be skipped, `#[ignore]`d, weakened or deleted. If a test shows
  the port is wrong, fix the port.
- Two exceptions carry their reason in the attribute. A test the TS suite also runs only with an environment variable (a live CLI, a model directory) is `#[ignore = "needs <VARIABLE>"]`.
  On macOS (`.github/workflows/mac.yml`) a test that needs `/proc`, lets this machine play a Linux box, or meets a limit of macOS or of its CI machines carries
  `#[cfg_attr(target_os = "macos", ignore = "<that reason>")]`. It runs on Linux.
  One the TS suite itself skips off Linux may be `#[cfg(target_os = "linux")]`.
- Where TS calls `t.skip` for a missing program or for root, the Rust test returns early: the test runner has no skip at run time.
- Tests never touch the live daemon, its appdir (`/var/lib/orquester/daemon`, `~/.claude`, …), its tmux socket, ports or the network: temp dirs only.

## Rules of work
- The ported TS tests are the check for the daemon crates: no fuzzers, oracle generators or golden corpora there.
- Build ONLY through `scripts/x` (a pool of shared target dirs): `scripts/x check -p <crate>`, `scripts/x test -p <crate> [filter]`. Never bare `cargo`, never a full-workspace build.
- `node scripts/parity.mjs --all` finds TS files, exports and tests without a Rust side, `node scripts/titles.mjs -v` the TS test titles no Rust test names. Both exit 0 when nothing is missing.
- No `todo!()`, `unimplemented!()`, stub, "simplified", or "not supported in Rust port". Say so when something truly cannot be done; never fake it.
- Proprietary code: `@anthropic-ai/claude-agent-sdk` is not open source. Do not transliterate its bundled `.mjs`. Work from its published types (`sdk.d.ts`), the MIT Python SDK, our own TS usage, the recorded fixtures and what the CLI is observed to receive.
