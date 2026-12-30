# Differential harness

Runs the same steps against two daemons on identical worlds and compares everything a client, an agent CLI
or the disk can see. `ts` is the TypeScript daemon, `rs` the Rust port. Plain Node ESM, no dependencies
beyond what the TypeScript checkout has installed.

```sh
node run.mjs --left ts --right rs                      # every scenario, 4 daemons at a time
node run.mjs --only files,git --show                   # some, with each step's answer
node run.mjs --right ts                                # self-diff: must be empty
node run.mjs --rs-cmd '/path/orquester-daemon --appdir <dir>'
node run.mjs --list | --help
node coverage.mjs [--all]                              # what the scenarios hit, and why not the rest
```

Exit code: 0 the same, 1 a difference, 2 it could not run. `--keep` leaves the worlds and a
`recording.json` per side in `/var/lib/orquester/tmp/daemon-diff/runs/<run>/<nn><l|r>`; delete them when done.
Every run also writes `last-<left>-<right>.json` there (differences, requests, refused connections).

`ORQ_RS_BIN_DIR` names the folder of the Rust binary (default `apps/daemon-rs/bin` of the checkout below, as in a deploy).
From another place the binary uses the assets, and any `apps/box-agent/dist`, of the tree it was built in, which the
TypeScript side does not see: the `machine-*`, `boxes` and `tailnet` scenarios then differ.

## Setup

The TypeScript side never runs from this repository, only from its own checkout:

```sh
base=/var/lib/orquester/tmp/daemon-diff
git worktree add --detach $base/checkout "$(git merge-base HEAD main)"
(cd $base/checkout && pnpm install --frozen-lockfile)
mkdir -p $base/checkout/apps/daemon-rs/bin   # and copy the built `orquester-daemon` into it
```

`gcc` is needed for the guard below, and Go with the modules of `apps/box-agent` (`go mod download` there) for `machine-agent`. `DIFF_BASE` moves the whole tree; keep it short, a unix socket path has
at most 107 bytes.

## Safety

The machine may run a live daemon. Every daemon the harness starts:

- has its own appdir, `HOME`, `TMPDIR` and tmux folder below the run's directory and a free loopback port;
- gets an environment built from nothing, and a `PATH` of one folder with links to the few tools it needs
  and the fake CLIs. The real `docker`, `tailscale`, `systemctl`, `sudo` and `ssh` are never in it: a
  scenario that needs `tailscale` or `sudo` gets a fake that only keeps a JSON file in the run;
- runs with `lib/netguard.c` preloaded, and so does everything it starts. The guard refuses, and logs, any
  connection that is not loopback, any DNS question, the live daemon's port, any unix socket outside the
  run, and any signal to a process older than the run. `HTTP(S)_PROXY` point at a closed port as a second
  layer. An X display is reachable only when this very run started its server. The update check of both daemons (`api.github.com`) ends there. Any other refused connection that
  only one side tries is reported as a difference;
- is stopped through its recorded pid and start time, or its own tmux socket, never by name: at the end of
  a scenario, on a failure and on Ctrl-C. A harness that was killed is cleaned up by the next one.

The guard works on dynamically linked programs that use libc; both daemons and their children do. Do not
point `--rs-cmd` at a static binary.

Run at most one harness at a time, with at most 4 jobs; it lowers its own priority. Take the lock for every run,
also alone: `flock /tmp/orquester-diff-harness.lock node run.mjs …` (`coverage.mjs` too).

## What is compared

Per request: status, headers, body, and whether the JSON text is exactly `JSON.stringify`'s. Also WebSocket
frames, NDJSON streams, bus events, the appdir and the project on disk (tree, modes, content, JSON layout,
SQLite schema), the pino log and the journal lines, and what the daemon asked of the agent CLIs
(arguments, environment, frames).

Nothing is replaced beforehand by a constant except the run's own paths and port. Two values are equal, or
they are cut into volatile tokens (ids, timestamps, secrets, hashes) of the same kind, and an id on the left
must stand for one and the same id on the right through the whole scenario: a wrong relation between two ids
is a difference. A hash may contain a path of the run, so a hash is only compared as an id. Wrappers in
`lib/compare.mjs` say where order carries no promise (`unordered`, `distinct`, `byName`).

What the clock decides is left out where it is recorded, with the reason next to it: `lib/chat.mjs` for
chats, `BACKGROUND_*` in `lib/side.mjs`.

## Scenarios

`scenarios/*.mjs` export `[{ name, about, world, run(d) }]`; `d` is a `Side` (`lib/side.mjs`). A step is
recorded by every `d.get/post/…`, `d.record`, `d.recordTree`. `world.fakes` puts fake agent CLIs on the
`PATH`, `world.tools` adds real tools of the host (the X server of `desktops`), `world.without` takes some away. `d.start({ spec: d.other })` opens the appdir with the other
side's daemon.

Wait for an event or a state (`d.event`, `until`), never for a time.

The fake CLIs in `fakes/` speak each provider's real protocol, after the captures in
`apps/daemon/test/fixtures`. A prompt whose last line is `do: bash echo hi; ask; say Done` tells them what
to do; the verbs are listed in `fakes/lib.mjs`. `do: replay 04` plays a recorded capture.

Other stand-ins: `fakes/chromium.mjs` speaks DevTools over a port and over a pipe (browser tabs, `html_preview`),
`fakes/voxl.mjs` streams a desktop, `lib/bitbucket.mjs` is a git host on loopback, and `lib/box.mjs` is
`orq-agent` on an owner's machine: it dials the daemon and runs its commands in a home inside the run.

## Coverage

`coverage.mjs` asks the TypeScript daemon for its registered routes, and its source for the WebSocket messages,
bus events, MCP tools and workflow block types. It holds them against what the runs so far recorded in
`last-*.json`: a route counts as hit with any answer and is listed when it never succeeded; a tool counts when it
answered without an error. `untested.mjs` gives the reason for each of the rest. The exit code is 1 when a reason
is missing. Run the scenarios first, or it judges old results.

## FINDINGS.md

The differences of `ts` against `rs`, by owning crate. `node findings.mjs [<result>.json …]` writes it, from
`last-ts-rs.json` or from several kept copies of it, whose findings it joins; the cause of each comes from the rules in
`findings-notes.mjs`, and a difference no rule fits is listed as unexplained.
