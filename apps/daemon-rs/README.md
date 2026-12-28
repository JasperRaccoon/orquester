# Orquester daemon in Rust

A literal port of `apps/daemon` (with the parts of `packages/api`, `packages/config` and `packages/registry` it uses).
Same command line, routes, sockets, files and agent-host protocol: it opens an appdir the TypeScript daemon wrote, and
the other way round. `apps/daemon` stays the specification.

- `PORTING.md`: the rules of the port. `plan/LIBRARIES.md`: what each runtime crate offers.
- `crates/orq-*`: the port, one crate per slice of `apps/daemon`; each file names its TypeScript original. What a crate
  leaves out is in its `NOT_PORTED.md`. `crates/orq-root-8` is the `orquester-daemon` binary.
- `crates/rt-*` and the rest: Node's behaviour and the npm libraries the daemon uses.
- `diff/`: runs both daemons side by side on separate appdirs and compares them. `diff/FINDINGS.md`: what differs.

## Build and test

```sh
scripts/x test -p <crate>        # one crate, isolated from this host's home and environment
scripts/gate <out dir> [jobs]    # CI's, not for your machine without crate names. Every crate: one build, then `jobs` crates' tests at a time; also --part i/n, --no-run, or crate names
cargo build --release --locked -p orq-root-8    # target/release/orquester-daemon
```

## Run

```sh
target/release/orquester-daemon --appdir <dir>
```

The options, `ORQUESTER_*` variables and exit codes are those of `apps/daemon/src/cli.ts`. As there, an unknown option
is ignored: `--help` starts a daemon on `~/.orquester`. The agent host, the history
and speech workers and the ssh helper are the same binary, started with another first argument.

It needs, beside itself:

- **`assets/`**: scripts and files it hands to other programs. Found through `ORQUESTER_DAEMON_ASSETS`, else beside the
  binary or up to four folders above it (so `target/release/` works in place), else where it was built.
- **The repository around the assets**, for the web build it serves, `GET /api/info` and on-demand `orq-agent` builds.
- **`node` on the `PATH`**: workflow code blocks, the device tools and box scripts are JavaScript and run in it. The
  daemon and the agent host themselves do not.
- **`node_modules/onnxruntime-node`** (from `pnpm install`), for the shared library the embeddings and dictation run on.

`--exit-with-stdin` (in both daemons) stops it, as SIGTERM does, once its stdin ends: the desktop app runs it so.
`orquester-daemon self-check` starts nothing: it prints whether the binary finds its assets and a node.

## Deployment

`deploy/` builds this daemon for every release and `orquester.service` starts it; see "The daemon binary" in
[deploy/README.md](../../deploy/README.md), also for going back to the TypeScript daemon. Shell and agent sessions live in
tmux and outlive the change in both directions, like any restart of the daemon; `diff/scenarios/cross.mjs` covers both.
