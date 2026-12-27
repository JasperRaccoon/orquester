# Runtime and library crates: what each exports and what its users must know

Written by the crate authors. Read the section of a crate before you use it.

## rt-js
`rt-js` is done and committed as `3e774f94` on `feat/daemon-rust`. It lives in `crates/rt-js`.

**Exports (also as `rt::…`):** `json`, `num`, `str16`, `regex` (`Regex`, `re!`), `date`, `intl`, `uri`, `url`, `base64`, `buffer`, `crypto`, `serde_ext`, `sort`. `StringDecoder` is in `rt::string_decoder`.

**Tests:** `scripts/x test -p rt-js` gives 21 passed, 0 failed (10 golden suites against Node 24, 11 API tests). The regex suite runs every regex literal in the daemon. `rt` checks clean.

**What users must know**
- Lone surrogates become U+FFFD. `Match::get/str/text` and `split` borrow, so half an emoji at the edge is dropped; `Match::whole(i)` keeps it as U+FFFD.
- `Regex` has no `lastIndex`: use `match_all`, `exec_at` (UTF-16 units) or `exec_from` (bytes). `index()` counts UTF-16 units; `start()`, `end()` and `range()` are bytes.
- After about 4 KB of text a regex builds a DFA prefilter. Build a `Regex` once and reuse it.
- `parse_as::<T>` reads straight into structs; `parse` and `stringify` give JS number and key order. Nesting past 512 levels throws the `RangeError`; Node accepts more.
- Use `sort::sort_by` for ported comparators, because Rust's own sort can panic on inconsistent ones.
- `date::Zone` is `node_tz::Zone`: use `Zone::find(name)` and `date::local_zone()`. The Date setters return a new `Date`.
- The crypto test runs `node` from the PATH each time instead of reading a checked-in golden, so no private keys are in git.

**Not covered, or different from Node**
- `url`: hosts with an invalid `xn--` label give `Invalid URL`; Node accepts them. Those inputs are left out of the golden.
- `num::to_string_radix` past 2^53 prints different digits from V8; the daemon doesn't use it.
- `Intl.DateTimeFormat` is `en-US` only, the only locale the daemon uses.
- Regex flag `v` with `i` may miss case pairs added in recent Unicode versions; untested.

## rt-fs
**rt-fs is complete and committed (last commit ac3dd03c).** `rt` re-exports it as `fs, os, path, readline, stream, string_decoder, testing`; `assets` comes from rt-core.

**Modules**
- `path`: all of posix, plus `path::win32`. `os`: everything the daemon calls (signals are in rt-process).
- `fs` is the promises API and `fs::sync` the `…Sync` one, with the same names. Variants: `read_file_to_string`, `*_with(options)`, `stat_opt`/`lstat_opt` (throwIfNoEntry: false), `readdir_types`, `readdir_recursive`, `sync::realpath_native`. Also `FileHandle`, `Dir`, `create_read_stream`/`create_write_stream`, `watch`, `watch_events` (async iterator), `constants`.
- `stream`: Readable, Writable, Duplex, Transform, PassThrough, pipeline, finished, tokio IO bridges. `readline`: `create_interface(&Readable)`, `on_line`, `once_line`, `lines().next().await`.
- `testing`: `fixture`, `fixture_bytes`, `fixture_path`, `temp_dir(prefix)` (removed on drop).

**Tests:** `scripts/x test -p rt-fs`: 21 passed, 0 failed, in 25 consecutive runs; clippy clean. Goldens are random programs recorded on Node 24.22.1. Larger sets with other seeds also passed for fs (about 8,700), file streams (20,000), watch (6,000) and readline (20,000).

**What users must know**
- Errors carry Node's code, message, `errno`, `syscall` and `path`; test with `e.code() == Some("ENOENT")`.
- An fs operation completes even if its future is dropped. `FileHandle::close()` waits for running operations.
- Watchers never keep the daemon alive, and run until `close()` even if every handle is dropped.
- Streams and readline flow on later ticks: attach listeners before the next `.await`.

**Differences from Node**
- `create_read_stream` with `start > end` emits `error` instead of throwing.
- `mkdir` recursive returns ENOENT where Node loops forever (e.g. under `/proc`).
- `lines()` on an already closed interface ends instead of hanging.
- 2 of 40,000 random stream programs differ, only in listener bookkeeping of destroyed streams.

**macOS:** type-checked only (aarch64 and x86_64, tests included), never run on a Mac.
- `watch` is FSEvents for directories and kqueue for single files, as in libuv (`watch_fsevents.rs`; Linux: `watch_inotify.rs`). Only its pure event translation (`Watched::hears`) has run, on Linux.
- `os` facts come from sysctl and mach (`os_macos.rs`), `sync`/`datasync` are `F_FULLFSYNC`, `copy_file` always copies (`FICLONE_FORCE` fails with ENOSYS).
- The fs goldens were recorded on Linux, so their tests skip on macOS. Record them there with `tests/oracle/fs-programs.mjs` and name the file in `RT_FS_PROGRAMS`.

**Not provided, unused by the daemon:** `matchesGlob`, `os.constants`, cp `filter`, bigint stats, `FileHandle` readv/writev/readLines/webstreams, readline terminal mode and `question`. `sync::cp` follows the promises algorithm. No `BLOCKED.md`.

## rt-process
rt-process is committed (b64c2fbc) and re-exported by `rt` as `rt::{process, net, dgram, dns}`. `rt_core::env` (`rt::env`) is the process.env view behind it.

**Modules**
- `process`: `spawn`, `ChildProcess`, `exec_file`, `exec`, `spawn_sync`, `exec_file_sync(_bytes)`, `exec_sync`, `Stdio`, `Signal` and the SIG* consts, `kill`, `on_signal`, `umask`, `startup` (what node does to its process first: open-file limit, signals; for `main` only), pid/ids/cwd/title/exit/warnings, memory/cpu/resource usage, `node_path`, `node_version`, `stdin`/`stdout` streams.
- `net`: `connect`, `connected().await`, `Socket` (derefs to `Duplex`), `create_server`, `Server`, `is_ip*`, `BlockList`; `net::raw` has plain tokio streams.
- `console`: `log`, `info`, `warn`, `error`; the injected-logger trait `Logger` (every `Pick<Console, …>`), `console()` and `silent()` to pass as one. Append an error argument as ` {error:?}`: it prints as `util.inspect` does (own properties, cause and members on lines of their own), from what the error or its `ErrorClass` (`props`, `own_keys`, `class_name`) says it owns. There are no stack frames: a line ending in `at <anonymous>` stands for them where text follows. An object argument (`logger.warn("x failed", { id, code })`): append `inspect_fields(&[("id", id.into()), ("code", Logged::or_undefined(code))])`, console's own `util.inspect` layout.
- `dgram`: `create_socket`. `dns`: `lookup*`, `Resolver` (resolve4/6/cname/ns/ptr/txt/mx/srv, reverse, set_servers, cancel). `errors`: Node's error texts.

**Tests:** 23 passed, 0 failed (process 8, net 7, dns 5, dgram 2, umask 1), mostly against golden output of Node 24.22.1. Oracles are in `crates/rt-process/tests/oracle`. Clippy is clean.

**Must know**
- `server.listen()` and dgram `bind()` return a promise. A failure rejects it and is NOT also emitted as `error`. Paths and IPs bind synchronously, so a `umask` set around `listen` works.
- `spawn` returns `Err` for what Node throws. ENOENT/EACCES come as an `error` event, then `close(-2, null)`, with no `exit`. An `error` without a listener goes to `rt_core::tick::uncaught`.
- `child.stdout` (field) is an `Option`; `child.stdout()` is TS's `child.stdout!`. `kill()` without arguments is `kill(SIGTERM)`.
- Exec failures are `ExecException`. TS's numeric `error.code` is `.exit_code` or `prop("code")`; `error.code()` holds only string codes.
- `ChildProcess::from_parts` plus `emit_*` makes test fakes or remote children.
- `exec_path()` is this binary. Run JS with `node_path()`.
- `rt::env` is per thread and never writes C `environ`. rt-fs `os::homedir`/`tmpdir` should read it.
- `umask` is process-wide, so tests using it need their own test file.
- `ref_`/`unref` do nothing. `socket.async_io()` gives `AsyncRead + AsyncWrite`.

**Not covered**
- `node:tls`: the daemon never imports it; HTTPS belongs to rt-http.
- `fork`/IPC: per PORTING.md, use a subcommand or a duplex `Stdio::Pipe` at fd 3.
- macOS code paths are type-checked (aarch64 and x86_64, tests included) but have never run on a Mac.
- macOS, unlike Node there: `Resolver` reads `/etc/resolv.conf`, not the system configuration, and `spawn_sync` looks for the child's end every 5 ms (no pidfd).

## toml-patch
`crates/toml-patch` is complete: every checked-in case and about 128,000 extra generated ones match the npm package exactly. It is committed (f348341b, dbcc7022).

**Exports**
- **Functions:** `parse`, `parse_with(ParseOptions)`, `parse_bytes`, `stringify`, `stringify_with`, `patch(existing, &value)`, `patch_with(.., format)`, `parse_document`.
- **`TomlDocument`:** `new`, `with_options`, `from_bytes`, `to_toml_string`, `to_js_object`, `cst`, `patch`, `patch_with`, `update`, `overwrite`.
- **Values:** `TomlValue`, `TomlTable` (JS key order), `BigInt`, `TomlDate`/`DateKind`, `ToTomlTable` (also takes `serde_json` values).
- **Options:** `ParseOptions`, `IntegersAsBigInt`, `TomlFormat`, `PartialTomlFormat`, `FormatArg`, `NewLine`, `MultilineContainerMode`.
- **Tree and errors:** `Node`, `NodeType`, `Location`, `Position`, `ParseError`.

**Tests:** `scripts/x test -p toml-patch` gives 15 passed, 0 failed, 1 ignored (the runner for extra vector files). The roughly 5,000 checked-in vectors cover the package's own suite, its fuzzers, a generated corpus and the daemon's Grok/Codex edits. Clippy is clean.

**Must know**
- `{integersAsBigInt: false}` is `ParseOptions { integers_as_big_int: IntegersAsBigInt::Never, ..Default::default() }`.
- `parseDocument(text).cst` is `parse_document(text)?.cst()`. `node.key_path()` replaces `block.key.item.value`, and lines and columns are `i64` in UTF-16 units.
- `Node` and `TomlDocument` are not `Send`, so do not hold them across an await.
- `parse` keeps the TOML date classes; `TomlDocument::to_js_object` returns plain dates, as in JS.
- More than 256 nested inline containers or 1000 key segments fails with `RangeError: Maximum call stack size exceeded`. Node only fails at deeper nesting.
- The package's `console.warn` messages go to stderr.

**Not covered** (reasons in `NOT_PORTED.md`)
- Temporal values, which Node 24 does not have.
- The `patch-lite` and `smol-toml-date` entry points, which the daemon does not import.
- Lone surrogates, which a Rust string cannot hold.
- One package quirk on invalid TOML: with a table below a date, `TomlDocument` in JS fails on its second read. Here it keeps working.

## jsonc
`crates/jsonc` is a complete port of jsonc-parser 3.3.1, committed as 0044e75f. Everything below is exported from the crate root; the modules are private.

**Exports**
- Parser: `parse`, `parse_tree`, `visit`, `strip_comments`, `get_location`, `get_node_value`, `get_node_path`, `find_node_at_location`, `find_node_at_offset`, plus `ParseOptions`, `ParseError`, `Node`, `NodeType`, `Segment`, `JSONPath`, `Location`, `JSONVisitor`, `PathSupplier`, `MAX_DEPTH`
- Edits: `modify`, `ModificationOptions`, `format`, `FormattingOptions`, `apply_edits`, `Edit`, `EditResult`, `Range`
- Scanner and codes: `create_scanner`, `JSONScanner`, `SyntaxKind`, `ScanError`, `ParseErrorCode`, `print_parse_error_code`

**Tests:** `test result: ok. 4 passed; 0 failed`. The checked-in golden file covers 230 documents through every function. About 42,000 more generated documents, run locally, also matched the original.

**What users must know**
- Offsets, lengths and columns are UTF-16 units in `i64`. Slice with `rt::str16`, never `&text[a..b]`.
- TS `undefined` is `None`: `modify(text, &path, None, &opts)` removes. `parse(text, Some(&mut errors), ParseOptions { .. })` returns `Result<Option<Value>>`.
- Syntax errors go to `errors`. `Err` from the parse functions means only nesting past `MAX_DEPTH`.
- `Node` is a cheap handle that keeps its tree alive. Its fields are methods (`node_type()`, `offset()`, `child(0)`), `parent()` always works, and `==` is JS `===`.
- Parsed values follow JS: `1.0` becomes integer `1`, integer-like keys come first, a repeated key keeps its last value, and `__proto__` is not kept by `parse`.
- Both option structs can be `const` (`eol: Some(Cow::Borrowed("\n"))`).
- Original bugs are kept, e.g. `modify` throws a `TypeError` at exactly 200 characters of indent, and a comment token's value includes the character before it.

**Differences from the original**
- Nesting deeper than 1500 returns `RangeError: Maximum call stack size exceeded`. Node gives up between about 2,700 and 6,200. The lower limit keeps recursion over the resulting `Value` within a 2 MiB debug stack.
- `Value` cannot hold `Infinity` (`1e999` becomes `Null`) or a lone surrogate (becomes U+FFFD).
- `JSONVisitor` callbacks cannot throw to stop a walk; the daemon never uses `visit`.
- `JSON.stringify` is a small private copy in `src/json.rs`, because `rt-js` had no `json` module yet.

The commit also carried other agents' pending lines in `Cargo.lock` and `plan/external-deps.toml` (`regress`, `p384`, `p521`).

## yaml-js
`crates/yaml-js` is a complete port of yaml 2.9.1 for the daemon's uses, committed as 03d47796. Clippy is clean.

**Exports**
- Crate root: `parse`, `parse_json`, `parse_document`, `parse_all_documents`, `stringify`, `set_warning_handler`.
- Modules (main types also re-exported at the root): `value` (`Value`, `Object`), `options` (one `Options` struct with the package defaults), `document` (`Document`: get/set/add/delete and `_in` forms, `create_node`, `create_pair`, `create_alias`, `set_schema`, `visit`, `visit_mut`, `to_js`, `to_string_with`), `node`, `tags` (`Tag`, `Schema`, `TagSpec`), `errors` (`YAMLError`), `directives`.

**Tests:** `scripts/x test -p yaml-js`: 18 passed, 0 failed (10 API, 7 golden, 1 doctest).
- 10,530 golden cases are checked in, covering values, output text, and error code, message and position.
- The last local fuzz round was about 1.36M cases with 4 differences, all in the self-reference gap below. About 1,100 SKILL.md front matters on this host also matched; neither set is checked in.
- To fuzz again: `TZ=UTC node tests/oracle/gen.mjs --fuzz N SEED DIR`, then run the tests with `YAML_JS_GOLDEN_DIR=DIR`.

**What a user must know**
- Keep `Value`, not `serde_json`, when writing back what was parsed: dates, `NaN`, `-0` and shared references survive only there. A repeated `Arc` is written as `&a1`/`*a1`, as in JS.
- Errors are `rt_core::Error`; `downcast_ref::<YAMLError>()` gives `code`, `pos` and `line_pos`.
- `stringify(undefined)` returns `""`. Warnings go to stderr unless a handler is set.
- For the `JS_YAML_BOOL` tag, use `CustomTags::Map` with `Tag { …, ..Tag::new("tag:…") }`; `tests/golden.rs` has it ready to copy.

**Not covered**
- Not ported because the daemon never uses them: reviver/replacer functions, `intAsBigInt`, `keepSourceTokens`, `version: null`, a `uniqueKeys` function, `visit.REMOVE`, `visitAsync`, and the CST/Lexer/Parser classes.
- Lone surrogates become U+FFFD, because Rust strings cannot hold them.
- Self-containing documents (`&a [*a]`) parse, but `to_js` fails with "Converting circular structure to JSON". A merge source that uses its own unfinished parent as a key gives different key text.
- The `!!merge` value is the string `<<`, not a Symbol, so an aliased `<<` key differs.
- A date used as a mapping key gets V8's long zone name only for common zones; others get the C library abbreviation.

## croner-js
Both crates are finished and committed under `crates/`: croner-js (d682f9f6) and dagre (5663d507). I also added a third crate, node-tz (e31d832a), because chrono-tz's zone data appeared older than Node's.

**Exports**
- **croner-js:** `Cron`, `CronPattern`, `CronDate`, `CronOptions`, `CronMode`, `PatternOptions`, `ResolvedOptions`, `DateInput`, `PatternInput`, `Tz`, `Catch`, `Protect`, `CronCallback`, `scheduled_jobs`.
- **dagre:** `layout`, `Graph`, `GraphLabel`, `NodeLabel`, `EdgeLabel`, `LayoutOptions`, `Shared`, `Ranker`, `Point`, `debug_ordering`, `graphlib::{Graph, Edge, alg, json, PriorityQueue}`, `util`, `js`, `VERSION`.
- **node-tz:** `Zone` (`find`, `utc`, `system`, `offset_seconds`, `to_local_ms`, `from_local_ms`, `fields`), `names`, `tzdata_version` (2026e), taken from Node's own ICU.

**Tests:** croner-js 9 passed, dagre 6 passed, node-tz 4 passed, 0 failed. In dagre, 508 generated graphs match the JS exactly: positions, points, ranks, orders and error text. 120 of them are shaped like the workflow layout. A further 250 graph programs and 200 algorithm graphs match too.

**What users must know**
- **croner-js dates:** they are epoch ms (`i64`), and `None` or `DateInput::Now` means now. Where JS returns an Invalid Date, you get `Err(RangeError "Invalid time value")`.
- **croner-js `runs_left()`:** it returns Infinity without `max_runs`. JS gives undefined only when no options object is passed.
- **dagre labels:** they are shared as in JS. Pass a plain label, then read it with `graph.node(id)?.get().x`.
- **dagre re-layout:** laying out the same `Graph` again follows its previous order unless `use_dynamic: Some(false)`.
- **dagre dummy ids:** the counter is per thread here and per process in JS, and it can affect results.

**Not matched in dagre (none arise from the workflow layout)**
- `minlen` values that are not a multiple of 0.5, because JS then keys layers by fractions.
- Node ids named like `Object.prototype` members (such as "toString"), which corrupt the JS maps.
- `acyclicer: "greedy"` with weight 0 can loop forever, as it does in JS. Fractional weights that would hang its queue return an error instead.

## sqlite
`crates/sqlite` and `crates/pty` are done and committed (0403c5c2). All tests pass: sqlite 11, pty 12 (doctests included). 278 sqlite steps, 4 sqlite procedures and 33 terminal cases are replayed against results recorded from the real packages. The pty suite also ran 100 times without a failure.

**sqlite** exports:
- `Database` (`new`, `open(path, Options)`, `prepare`, `prepare_cached`, `exec`, `pragma`, `pragma_simple`, `transaction`, `transaction_with(Behavior)`, `backup`, `close`), `Options`, `Behavior`, `BackupOptions`, `BackupProgress`
- `Statement` (`run`, `get`, `all`, `iterate`, `bind`, `pluck`, `raw`, `expand`, `columns`, `safe_integers`), `StatementIterator`, `RunResult`, `ColumnDefinition`
- `Row` (`text`, `int`, `real`, `blob`, `get`, `value`, `to_json`, `deserialize`), `Value`, `BigInt`, `Param`, `Params`, `params!`, `SqliteError`

What users must know:
- As in JS, integers bind as REAL, so a column without affinity (FTS5 UNINDEXED) stores `5.0`. Use `BigInt(i)` for a true INTEGER.
- `db.transaction(|| ..)` runs immediately; it is TS's `db.transaction(fn)()`.
- Pass a blob as `(bytes,)`; a lone `Vec<u8>` means many numbers.
- `prepare_cached` is an addition; better-sqlite3 has no such cache.
- I moved `rusqlite` to 0.40, which bundles better-sqlite3's exact SQLite, 3.53.2. `.cargo/config.toml` sets its build flags, so build from `apps/daemon-rs`.

**pty** exports `spawn(file, &args, IPtyForkOptions)`, `IPty` (`on_data`, `on_buffer`, `on_exit`, `write`, `resize`, `kill(Option<i32>)`, `pause`, `resume`, `destroy`, `pid`, `process`, `cols`, `rows`, `pts_name`), `IExitEvent` and `Encoding`.
- A missing file or cwd is not an `Err`: it is printed on the terminal and the exit code is 1, as in node-pty.
- Deliberate difference: the terminal's master descriptor does not leak into other child processes.

Not covered:
- **sqlite, unused by the daemon:** `function`, `aggregate`, `table`, `loadExtension`, `serialize`, opening from a Buffer, `verbose`, `unsafeMode`.
- **pty, unused by the daemon:** `uid`/`gid`, `handleFlowControl`, `open`.
- **`DELETE`/`UPDATE … LIMIT`:** the bundled SQLite parser lacks it; no index query uses it.
- **macOS pty:** type-checked only (aarch64 and x86_64), never run on a Mac. I added the aarch64 rustup target to the host toolchain.

## zip-js
**zip-js, parquet-js and rt-zlib are finished and committed; `rt` compiles.** Commits: rt-zlib f5a0cbbd, zip-js 0468e745, parquet-js f18b0e4e. No stubs.

**Modules**
- `rt::zlib` (rt-zlib): `ZlibOptions`, `constants`, `crc32`/`crc32_from`; per mode `create_x`, `x_sync`, async `x`; `Zlib` {write, flush, end, params, reset, pipe}.
- `zip_js`: `open`, `from_buffer`, `from_file`, `from_random_access_reader` → `ZipFile` {read_entry, each_entry, open_read_stream, …}; `Options`, `Entry`, `RandomAccessReader`, file-name, date and extra-field helpers.
- `parquet_js`: `async_buffer_from_file`, `cached_async_buffer`, `AsyncBuffer` (also on `Bytes`), `parquet_metadata(_async)`, `parquet_schema`, `parquet_read_objects(ReadOptions)`, `compressors`, `Value`/`Object` (`json_stringify(replacer)`, `to_js_string`).

**Tests** (all pass; vectors recorded from the originals)
- rt-zlib 7 passed; zip-js 4 passed (3,500+ cases); parquet-js 6 passed: about 2,000 reads, 8,434 codec runs, 14,820 one-byte corruptions.
- Two failures count as equal in the corruption test, whatever their text. It also tolerates up to 32 other differences, and the codec test up to 2 (invalid zstd codes: garbage in JS, an error here).

**Must know**
- zlib, brotli and zstd output is valid but not byte-identical to Node's. Brotli dictionaries and brotli `reset` return errors. zstd-sys is pinned to =2.0.16.
- `Zlib::pipe` and zip read streams are `LocalBoxStream<Result<Bytes>>`; wrap with `rt::stream::Readable::from_stream`.
- zip-js always reads entries lazily; with `decode_strings: false`, read the `_raw` fields.
- Parquet LZ4: hyparquet's bug is kept. Match lengths of 19 or more are misread, so most real LZ4 files fail with "lz4 offset out of range N".
- `FileBuffer::slice` returns one byte past `end`, as hyparquet's file reader does.
- `String(date)` gives the zone's name only in UTC, otherwise `GMT±hh:mm`; checked only under `TZ=UTC`.
- parquet-js returns "Maximum call stack size exceeded" beyond 200 levels of nesting. JS allows more; no real file should reach it.

**Not covered** (the daemon does not use them): `parquetQuery`, filters and bloom filters, page indexes, `onChunk`/`onPage`, custom parsers, URLs, `toJson`.

## onnx
Both crates are finished and committed: `onnx` in c61e7157, `transcribe` in 98befdb6. Under `crates`:

**onnx**
- Root: `InferenceSession`, `InferenceSessionHandler`, `ModelSource`, `SessionOptions`, `RunOptions`, `Tensor`, `TensorData`, `ValueMetadata`, `library_path`.
- `testing::mock_create` is the fake-session seam. `tokenizers` has `Tokenizer`, `EncodeOptions`, `Encoding`, `AddedToken`.

**transcribe** (all re-exported at the root)
- `artifact_dir`, `TranscribeModel`, `Session`, `Stream`, `VadSession`, `TranscribeError`, and the option, result and enum types.

**rt-core additions**: `npm::{package_dir, package_dir_from}`, and `Debug` for `AbortSignal`.

**Tests**: onnx `15 passed; 0 failed; 0 ignored`; transcribe `10 passed; 0 failed; 0 ignored`; clippy `--all-targets` clean. Real models matched Node when run with `ORQUESTER_KG_MODEL_DIR` / `ORQUESTER_SPEECH_MODEL_DIR`; without those variables, the real-model checks return early and count as passed. I deleted the downloaded models afterwards.

**Must know**
- Native libraries come from the installed npm packages; `ORQUESTER_NODE_MODULES` is searched first. Overrides: `ORQUESTER_ONNXRUNTIME_LIB`, `TRANSCRIBE_LIBRARY`. Once loaded, they stay for the process lifetime.
- transcribe: the JS error class is `error.name()`; status and partial result are on `downcast_ref::<TranscribeError>()`. Getters return `Result` and refuse while a call is in flight.
- One run or active stream per model. Dropping a `Stream` does not end it: call `finalize` or `reset`. A dropped call still holds its turn until the native work ends.
- The native library reads `TRANSCRIBE_BACKENDS` and `TRANSCRIBE_NO_MMAP` from the C environment, not `rt_core::env`.
- The Rust `tokenizers` crate gave different ids on 3/81 (e5) and 2/81 (MiniLM) texts, so I ported the JS package instead.
- For rt-js: Node 24 uses Unicode 17; `regress` tables are older and `unicode-normalization` is 18.
- `scripts/commit` always includes the shared `Cargo.toml`, `Cargo.lock` and `plan/external-deps.toml`, so 98befdb6 may carry siblings' dependency edits.

**Not covered (unused by the daemon)**
- onnx: token decoding, non-CPU providers, external data, preallocated outputs, profiling.
- transcribe: diarize/langid/turn roles, `runBatch`, `tokenize`, backend listing and device choice, log handler, source-build lookup, macOS exit hook.

## zod
Crate `crates/zod`, commit 631199f7 (it also adds `rt::json::order_keys` in rt-js).

**Exports**
- `z`: constructors (`z::object([("a", z::string().min(1))])`, `enum_`, `union`, `discriminated_union`, `lazy`, `preprocess`, `custom`, `coerce::*`, …).
- Root: `Schema` (all methods and parsing), `schema!` / `StaticSchema`, `Val`, `UNDEFINED`, `NEVER`, `ZodError`, `ZodIssue`, `ZodIssueCode`, `IssueData`, `PathSegment`, `ZodParams`, `ParseParams`, `RefinementCtx`, `set_error_map`, `zod_to_json_schema` and its options.
- `mcp`: the MCP SDK's conversion (`object_from_shape`, `normalize_object_schema`, `to_json_schema_compat`, `tool_input_schema`).

**Tests:** `scripts/x test -p zod`: 14 passed, 0 failed (11 API, 2 replays, 1 doctest). The replay covers 446 repo schemas (370 distinct, 4941 inputs) plus 220 random ones, sync and async, with 6 JSON Schema variants each. Four larger runs of 1500 random schemas gave about 171,600 comparisons, 0 wrong. `rt-js` passes (21 tests).

**For users of the crate**
- Declare a TS `const` schema with `zod::schema! { pub static X = …; }`, not a function: its identity decides `$ref` in JSON Schema.
- A check's message goes in `.message("…")` right after it; constructor params in `.params(ZodParams { … })`; `.refine(check, msg)` takes `()` for no message.
- `undefined` is `None` / `Val(None)`: such an object field is absent from the output, such an array item is `null`.
- `parse` returns an `rt::Error` (`downcast_ref::<ZodError>()`); `safe_parse` returns `Result<Value, ZodError>`.
- Where TS awaits `safeParseAsync`, use `safe_parse_async`: the issue order differs, as in zod.
- Calling a method on the wrong kind of schema panics with `TypeError: schema.x is not a function`.

**Not covered**
- Not used in the repo, so left out: date, bigint, map, set, function, promise, symbol, nan, `deepPartial`, and JSON Schema options other than `$refStrategy`, `pipeStrategy`, `strictUnions`.
- A `Value` cannot hold a key that is present but `undefined`, so `z.intersection` (unused in the repo) treats it as missing where zod reports an issue. The generator skips those inputs.
- An emoji in `includes`/`startsWith`/`endsWith` gives U+FFFD in the JSON Schema `pattern`, where node gives lone surrogates.
- `rt`'s `Url::can_parse` refuses `http://xn--/`, which Node accepts, so `.url()` differs there. I dropped that input from the test and did not fix `rt`.

## rt-http
`crates/rt-http` and `crates/ws` are finished and committed (last commit 04a82e98), and all tests pass.

**Exports**
- `rt::http`: client, agents, server, messages, raw headers, upgrades, unix sockets, timeouts, `Socket`. `rt::https`, `rt::tls`.
- `rt::undici`: `Agent`, `build_connector`, `request`, dispatchers, `MockAgent`, errors.
- `rt::fetch` is both the function and the module: `Request`, `Response`, `Headers`, `ReadableStream`, overrides for tests.
- `ws`: `WebSocket`, `WebSocketServer`, `ClientOptions`, `ServerOptions`, `SendOptions`, `ReadyState`, `PerMessageDeflate`, `DeflateOptions`, `WindowBits`, `VerifyClient`/`VerifyDone`/`VerifyInfo`, `HandleProtocols`, `WeakWebSocket`.

**Tests**: rt-http 21 passed, ws 7 passed, 0 failed; rt-process and rt-zlib also pass. Golden data comes from Node 24, undici and ws 8.21. In random ws programs about 0.2–0.3% differ after 3 tries; those I read were compression-thread or read/close timing.

**Must know**
- `node:http` is ported literally over `rt::stream::Duplex`, not hyper: header case and order, event order and "socket hang up" depend on it, and it runs over any duplex.
- Events are `on_x`/`once_x`. An unheard `error` goes to `rt::tick::uncaught` and the rest still happens. `close` is a message's or WebSocket's last event, then its listeners go.
- A `write` or `end` that Node would throw on destroys the message with that error.
- ws: protocols are in `ClientOptions.protocols`; `lookup`, `tls`, `create_connection` are in `ClientOptions.request`; `perMessageDeflate: false` is `PerMessageDeflate::Off`; a string sends text, bytes send binary; `ws._receiver._maxPayload = n` is `set_max_payload(n)`.
- `Headers.get`/`has` with an invalid name give `None`/`false` instead of throwing.
- Additions elsewhere: `after_microtasks` (rt-core), `close_with_handle` (rt-fs), `write_each` (rt-zlib); rt-process sockets now read the end a turn after the last data.

**Not covered, because the daemon does not use it**: HTTP/2, proxies, retries and redirects in `undici.request`; CORS, referrer, integrity, cache and `blob:` in fetch; in ws, `followRedirects`, `createWebSocketStream`, `Blob`, `addEventListener`, `binaryType`, the `headers` and `wsClientError` events, `clientTracking: false`, `concurrencyLimit`.

## fastify
crates/fastify is committed as 5d53a18f, together with additive changes to `rt-http`: `ServerResponse::in_memory`, `head_text`, and raw headers in `from_readable`.
**Tests:** `scripts/x test -p fastify`: 42 passed, 0 failed. rt-http: 21 passed, 0 failed. Clippy is clean on both. The goldens come from real fastify, light-my-request, @fastify/websocket, @fastify/static, find-my-way, proxy-addr and similar packages (`tests/oracle/*.mjs`): wire bytes, inject results, hook order, log lines, start/close and WebSocket scenes, and 150 random route sets.
**Modules (all re-exported at the root):** instance (`Fastify`, `FastifyOptions`, `ParserOptions`), boot (`RegisterOptions`, `Registration`), route (`Route`, `RouteOptions`), request, reply, payload (`Payload`), content_type (`Body` parsing), query (`Query`, `Params`), hooks (`handler`, `ws_handler`), inject (`Inject`, `InjectResponse`, free `inject`), logger, errors (`FST_ERR_*`), proxy_addr (`TrustProxy`), websocket (`register_websocket`), static_files (`register_static`, `Reply::send_file`), find_my_way, lifecycle, context.
**Users must know:**
- Handlers return a value or `reply.send(..)`. Return `Ok(Payload::Pending)` when answering later.
- A hook that may answer returns `Ok(Payload::Undefined)` when it does not. Hooks that never answer return `Ok(())`.
- A wrong declaration (duplicate route, late hook) fails `ready`/`listen`/`inject` instead of throwing in place. After start it goes to `rt::tick::on_uncaught`. `try_route` returns the error directly.
- An invalid `reply.code()` surfaces at `send`.
- `register(..)` may be awaited (loads now) or dropped (loads in its turn).
- `get_ws` works only once `register_websocket()` has loaded: await it, or declare the route in a scope registered afterwards. Routes declared before that ignore upgrades and answer as plain HTTP.
- `inject` starts when awaited, or on the next tick. `.detach()` lets it run alone.
- `request.set/get` replaces decorated properties. The static `set_headers` callback receives the `Reply`.
- `listen` without a host binds every `localhost` address, as fastify does.
**Not covered, because the daemon does not use them:** schema validation, constraints/versioning, reply trailers, http2/https, `frameworkErrors`, `printRoutes`, find-my-way's unsafe-regex check, `injectWS`, `reply.download`, static `list`, and inject's `cookies` parsing, `simulate` and FormData.
**Known difference:** the log line for a method no router knows (e.g. `QUERY`) omits Node's raw request and router dump. Its response is identical.

## mcp-sdk
`crates/mcp-sdk` is ported and committed as f2747a7f (with small additive changes to `zod` and `rt-core`). It is crates/mcp-sdk.

**Modules (as in the npm package):**
- `types`: schemas, typed requests and results, `McpError`, `ErrorCode`
- `server`: `Server`; `server::mcp`: `McpServer`, `register_tool`, `RegisteredTool`
- `server::streamable_http` (over `rt::http`) and `server::web_standard_streamable_http`: sessions, JSON or SSE answers, event store, DNS-rebinding checks
- `client`: `Client`; `client::streamable_http`, `client::sse`; `in_memory`
- `shared::{protocol, transport, stdio, tool_name_validation}`, `eventsource_parser`, `zod4`

**Tests:** mcp-sdk 15 passed, 0 failed, plus 1 doctest (8 runs in a row); zod 15 and rt-core 11 passed. They compare message transcripts, raw HTTP answers and client requests with recordings from the real SDK. Live runs go both ways over loopback; `tools/list` is byte-identical.

**What users must know:**
- `connect` keeps the server or client alive until its transport is dropped. Hold a `Weak` in handlers that need the server, and always close the transport.
- `handle_request(&req, &res, Some(body))`: `Some(Value::Null)` is a body that is `null`; `None` makes the transport read it. If the transport closes before a JSON answer, it returns, where the SDK's promise never settles.
- `Implementation` always serialises in schema order (name, title, icons, version, …). That matches the daemon's `{name, version}`.
- Whether a short SSE answer has `content-length` or is chunked can differ from Node.
- The live tests need `node` on PATH and the repo's `node_modules`.
- `zod`: a `ZodError` now prints as its bare message, and an empty shape's error has zod 4's full English text.
- `rt::promise::tick()` appears to wake concurrent tasks last-in-first-out, which reversed batch answers here. Use `after_microtasks(n)` where order matters.

**Not covered, because the daemon does not use it:**
- Client-side ajv check of `structuredContent` (only its presence is checked, so a mismatch the SDK rejects passes)
- OAuth `authProvider`, tasks, and `McpServer` resource, prompt and completion registration (low-level handlers work)
- `createMessage`/`elicitInput` helpers, typed client methods for prompts, resources and completion (use `request`), the stdio process and WebSocket transports, and the legacy SSE server

## claude-sdk
`claude-sdk` is written and committed as c29e0ae3 and 749bf812, in `crates/claude-sdk`.

**Exports** (flat at the crate root, with a TypeScript-to-Rust table in the `lib.rs` docs)
- Query: `query(QueryParams{prompt, options}) -> Result<Rc<dyn Query>>`, `Prompt`, `Options` and its parts, `SDKMessage`/`SDKUserMessage`, `AbortError`.
- Callbacks: `can_use_tool`, `hook_callback`, `on_user_dialog` and `on_elicitation` build them from async closures; also `PermissionResult`, `PermissionUpdate`, `PermissionMode`.
- MCP and process: `McpServerConfig`, `McpSdkServerConfigWithInstance`, `SpawnedProcess`, `SpawnOptions`, `SpawnClaudeCodeProcess`.
- Transcripts, in `sessions`: `get_session_messages`, `fork_session`, `import_session_to_store`, `project_key`.
- Tests, in `testing`: `FakeCli`, `launched`.
- I also added `emit_warning_with_code` to `rt-process`.

**Tests:** `test result: ok. 15 passed; 0 failed`, plus 1 doctest. Goldens come from black-box runs of SDK 0.3.278: about 200 option sets, about 150 scripted scenarios, 25 really spawned CLIs, and transcripts (26k random trees fuzzed).

**What users must know**
- `Query` is a trait whose methods return eager `Promise`s. Methods a stand-in leaves out reject with "query.x is not a function". Control requests have no deadline.
- Dropping the `Query` does not end it; call `close()`. Breaking out of a `next()` loop needs `return_()`.
- `usage_EXPERIMENTAL_…` is `usage_experimental(skip_behaviors)`. An answer the CLI leaves out is `Value::Null`.
- Errors carry `telemetryMessage` and `errorClass`. `AbortError` has the name "Error", so test it with `e.is::<AbortError>()`.
- Use `Prompt::never()` for probes. End your prompt stream when the query closes, because a late message aborts the controller, as in the SDK.
- `query()` sets `CLAUDE_AGENT_SDK_VERSION` in `rt::env`, as the SDK does in `process.env`.

**Not covered**
- `Options.sessionStore`, `sessionStoreFlush`, `loadTimeoutMs`, and `startup`, `listSessions`, `tool` and `createSdkMcpServer`: the daemon uses none of them.
- It was not run against the live Claude CLI, which needs an account and the network.

## cdp
`crates/cdp` is done and committed (a2a29c02).

**Exports**
- Functions: `launch`, `connect`, `default_args`, `same` (TS `===`).
- Traits: `Browser`, `Page`, `CDPSession`, `ConnectionTransport`.
- Types: `Frame`, `Target`, `BrowserContext`, `WebWorker`, `HTTPRequest`/`HTTPResponse`, `ConsoleMessage`, `Dialog`, `JSHandle`, `JsValue`, `PageError`, `Connection`; the option structs; `NodeWebSocketTransport`, `PipeTransport`; `TimeoutError`, `ProtocolError`, `TargetCloseError`, `ConnectionClosedError`, `ThrownValue`.
- `cdp::testing`: `FakeBrowser`, `FakePage`, `FakeCDPSession`, `FakeTransport`, `fake_frame`.

**Tests:** 20 passed, 0 failed (`scripts/x test -p cdp`).
- 6 sessions of real puppeteer against real Chrome, replayed with identical commands, order, events, results and error text.
- `defaultArgs` and 21 launch cases checked against puppeteer's own output.
- 3 tests drive the installed Chrome headless with a temporary profile. They skip if `PATH` has no Chromium.

**For users of the crate**
- Methods return `Async<T>`, which starts at the call and keeps running if dropped.
- Events are `x.events().framenavigated.on(f)` or `cdp.on("Page.screencastFrame", f)`; a subscription lasts until `off()`. For async request listeners use `events().request.on_async`.
- `Value::Null` params means none. `default_viewport` is 800x600 unless set to `None` (TS `null`).
- `evaluate` takes a string only. `JsValue::as_f64()` may be NaN or infinite; a non-`Error` throw arrives as `ThrownValue`.
- As in TS, `connect` and `new_page` can hang forever if the browser dies mid-setup; race them with the browser's end.

**Differences from TS**
- `default_args` does not mutate the caller's `args`.
- `waitForNavigation` on a detached frame gives an `Error` where TS throws `undefined`.
- The WebSocket endpoint does not follow redirects, because `ws` does not support it.

**Left out, because a grep found no daemon use:** keyboard, mouse and touch classes (the daemon sends raw CDP input), element handles and locators, Firefox/BiDi, PDF, tracing, coverage, cookies, extensions, `createBrowserContext`, connecting by `browserURL` or channel, interception priorities, and launch `signal`/`dumpio`.

## lockfile
All three pieces are done and committed under `crates` (commits e269e632, fde03a93, 2f467596).

**Exports**
- `lockfile`: `lock, unlock, check`, each with a `_sync` form; `Release, LockOptions, UnlockOptions, CheckOptions, Retries, RetryOptions, timeouts, OnCompromised, LockFs, NodeFs, Callback, testing::tick`. This also adds `rt::process::signal_listener_count`.
- `rt::bcrypt`: `gen_salt, hash, compare`, each with a `_sync` form; `Salt, get_rounds, get_salt, truncates, encode_base64, decode_base64, mock_gen_salt_sync`.
- `web-push-js`: `generate_vapid_keys, set_vapid_details, clear_vapid_details, set_gcm_api_key, encrypt, get_vapid_headers, generate_request_details, send_notification, mock_send_notification, WebPushError, SendResult, PushSubscription, PushKeys, Payload, RequestOptions, RequestDetails, VapidDetails, VapidKeys, EncryptionResult, ContentEncoding, Urgency, Proxy, ProxyOptions, supported_content_encodings`.

**Tests:** all pass, judged against the npm originals: lockfile 8 passed (260 golden programs), bcrypt 4, web-push-js 5 (65 scenarios over real loopback connections, plus golden requests and encryption). Without `openssl` the send test skips itself.

**For users of the crates**
- `sendNotification` failures: read `e.downcast_ref::<WebPushError>()` or `e.prop("statusCode")`. Connection errors pass through with their own `code()`.
- As in the original, a push answer cut short in its body never settles, even with `timeout` set if the peer closed. The doc comment on `send_notification` wrongly says `timeout` ends that wait.
- `vapidDetails: null` is `no_vapid_details: true`; `None` uses the `set_vapid_details` value. Global details, the GCM key and mocks are per thread.
- `TTL` and `Content-Length` in `RequestDetails.headers` are strings.
- Push service headers and body are exact, except salt, keys and signature, which are random by design.

**Differences and gaps**
- `lockfile`: `minTimeout > maxTimeout` always rejects; the original can throw uncaught.
- `web-push-js`: an all-zero VAPID private key is an error, though the original signs with it. Endpoint port `:0` goes to 443. An out-of-range port is refused even with a proxy.
- Wrong-typed JS options cannot be expressed in Rust. Text values for urgency and encoding give the original errors through `parse()`.
- The web-push source (MPL-2.0) was never opened. The `url.parse` and https-proxy-agent parts are MIT ports, with notices in `web-push-js/LICENSE`.
