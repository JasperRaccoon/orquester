//! Port of apps/daemon/src/agent-host/adapters/opencode/testing/peer.ts
//!
//! The scripted OpenCode mock peer, shared by the server-pool tests, the snapshot-budget tests and the server-recycle tests.
//!
//! A tiny Node script written into a temp dir and launched through the *same* `spawn_provider_child` path the real `opencode serve` uses,
//! behind a shell shim named `opencode`. It prints the real readiness line, serves `/global/health` and the catalogue routes, and can be
//! told to misbehave, so the spawn, the stdout scrape, the handshake deadline, the auth header, the version gate and the refcounted
//! lifecycle are exercised without an account, a network call or the real CLI.
//!
//! **Not covered**, said out loud rather than implied: the peer spawns no grandchild, so nothing asserts that a kill reaches a whole
//! process group (the reason `detached: true` is set), and `OPENCODE_CONFIG_CONTENT` precedence is unverified.
use crate::agent_host::adapters::opencode::semver::MINIMUM_OPENCODE_VERSION;
use rt::fs::{RmOptions, sync};
use rt::process::{SpawnSyncOptions, exec_file_sync, node_path};
use rt::{json, os, path};

/// `MOCK_MODE` selects the behaviour:
/// - `ok`: ready line, then a healthy server on the requested port
/// - `old`: healthy, but a version below the minimum
/// - `unhealthy`: `{healthy:false}`
/// - `silent`: binds nothing and never prints the readiness line (handshake deadline); it says it is up on stderr, so a test can act once
///   the pool is waiting on it
/// - `die`: exits 3 before printing anything
/// - `noisy`: prints the `OPENCODE_SERVER_PASSWORD` warning FIRST
/// - `slow`: like `ok`, but a cold `opencode serve` start: bound, it says on stderr that it is not ready, with its pid, and prints the
///   readiness line only on `SIGUSR2`, so the test decides when the start ends, not a clock
/// - `late`: like `ok`, but it says on stderr which port it will bind, with its pid, and binds it only on `SIGUSR2`, so the test can take
///   the port first
///
/// `MOCK_BIND_ERROR` is what it prints when the port is taken, instead of Node's own `EADDRINUSE`.
///
/// `MOCK_PROVIDER_STATUS` makes `GET /provider` answer that status instead of a catalogue, which is how a catalogue failure is told apart
/// from a start failure. Every other catalogue route always answers.
///
/// `MOCK_COMMANDS` / `MOCK_SKILLS` (JSON arrays) replace the `/command` / `/skill` answers: a keyed server started with them in its pool
/// env serves another catalogue than the global one.
///
/// `MOCK_CLI_MODELS` replaces what `opencode models --verbose` prints; `fail` makes it exit 1.
///
/// `MOCK_REPORT_ENV` (comma-separated names) makes `GET /__peer/env` answer those variables as the peer process sees them (`null` when
/// unset), and adds them as `env` to the `MOCK_UPSTREAM` announcement, so a test can tell which env a server was started with.
///
/// `MOCK_UPSTREAM` (an `http://` origin the test listens on) makes the peer a real server process in front of the test's own OpenCode
/// fake: it announces itself there (`POST /__peer/up` with its pid and origin) before printing the readiness line, then forwards every
/// non-catalogue request (streamed, so `GET /event` stays an SSE stream) with an `x-peer-origin` header naming the server it reached. The
/// session routes then run against one store across server restarts, as the real data directory does.
///
/// `${MINIMUM_OPENCODE_VERSION}` is filled in by [`make_peer`].
const PEER_SOURCE: &str = r#"
import { createServer, request } from "node:http";

const upstream = process.env.MOCK_UPSTREAM;
const reportedEnv = () =>
  Object.fromEntries(
    (process.env.MOCK_REPORT_ENV ?? "")
      .split(",")
      .filter((name) => name.length > 0)
      .map((name) => [name, process.env[name] ?? null])
  );
const mode = process.env.MOCK_MODE ?? "ok";
const version = process.env.MOCK_VERSION ?? "${MINIMUM_OPENCODE_VERSION}";
const providerStatus = Number(process.env.MOCK_PROVIDER_STATUS ?? "200");
const password = process.env.OPENCODE_SERVER_PASSWORD;
const portArg = process.argv.find((a) => a.startsWith("--port="));
const hostArg = process.argv.find((a) => a.startsWith("--hostname="));
const port = Number(portArg?.slice("--port=".length) ?? "0");
const host = hostArg?.slice("--hostname=".length) ?? "127.0.0.1";

const CATALOGUE = {
  "/provider": {
    all: [{ id: "openrouter", name: "OpenRouter", models: { "google/gemini-3.1-flash-lite": { id: "google/gemini-3.1-flash-lite", name: "Gemini 3.1 Flash Lite" } } }],
    connected: ["openrouter"],
    default: { openrouter: "google/gemini-3.1-flash-lite" }
  },
  "/agent": [{ name: "build", description: "Build agent", mode: "primary" }],
  "/command": process.env.MOCK_COMMANDS ? JSON.parse(process.env.MOCK_COMMANDS) : [{ name: "init", description: "Initialise AGENTS.md" }],
  "/skill": process.env.MOCK_SKILLS ? JSON.parse(process.env.MOCK_SKILLS) : [{ name: "review", description: "Review a diff", location: "/skills/review/SKILL.md" }]
};

let origin = "";

function forward(req, res) {
  const target = new URL(req.url ?? "/", upstream);
  const out = request(
    target,
    { method: req.method, headers: { ...req.headers, host: target.host, "x-peer-origin": origin } },
    (answer) => {
      res.writeHead(answer.statusCode ?? 502, answer.headers);
      res.flushHeaders();
      answer.pipe(res);
    }
  );
  out.on("error", () => {
    if (!res.headersSent) res.writeHead(502);
    res.end();
  });
  res.on("close", () => out.destroy());
  req.pipe(out);
}

function announceUpstream() {
  return new Promise((resolve, reject) => {
    const out = request(new URL("/__peer/up", upstream), { method: "POST", headers: { "content-type": "application/json" } }, (answer) => {
      answer.resume();
      answer.on("end", resolve);
    });
    out.on("error", reject);
    out.end(JSON.stringify({ pid: process.pid, origin, env: reportedEnv() }));
  });
}

if (mode === "die") {
  process.stderr.write("mock peer: fatal error\n");
  process.exit(3);
}
if (mode === "silent") {
  process.stderr.write("mock peer: up, never ready\n");
  setInterval(() => {}, 1000);
} else {
  const server = createServer((req, res) => {
    const auth = req.headers.authorization;
    if (password !== undefined && auth !== "Basic " + Buffer.from("opencode:" + password).toString("base64")) {
      res.writeHead(401).end();
      return;
    }
    if (req.url?.startsWith("/global/health")) {
      const body = mode === "unhealthy"
        ? { healthy: false, version }
        : { healthy: true, version: mode === "old" ? "1.10.0" : version };
      res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(body));
      return;
    }
    const route = (req.url ?? "").split("?")[0];
    if (route === "/__peer/env") {
      res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(reportedEnv()));
      return;
    }
    if (route === "/provider" && providerStatus !== 200) {
      res.writeHead(providerStatus, { "content-type": "application/json" }).end('{"error":"provider catalogue unavailable"}');
      return;
    }
    if (Object.prototype.hasOwnProperty.call(CATALOGUE, route)) {
      res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(CATALOGUE[route]));
      return;
    }
    if (upstream !== undefined) {
      forward(req, res);
      return;
    }
    res.writeHead(200, { "content-type": "application/json" }).end("{}");
  });
  // The real CLI does not say why it could not bind.
  if (process.env.MOCK_BIND_ERROR) {
    server.on("error", () => {
      process.stderr.write(process.env.MOCK_BIND_ERROR + "\n");
      process.exit(1);
    });
  }
  const listen = () => server.listen(port, host, async () => {
    origin = "http://" + host + ":" + server.address().port;
    if (upstream !== undefined) await announceUpstream();
    const announce = () => {
      if (mode === "noisy") {
        process.stdout.write("startup noise\n".repeat(6000));
        process.stdout.write("Warning: expected opencode server listening on http://127.0.0.1:1\n");
      }
      process.stdout.write("opencode server listening on http://" + host + ":" + server.address().port + "\n");
    };
    // A cold start: the port is bound but the CLI has not said so yet, which
    // is exactly the window the host used to spend its whole budget in. It
    // ends when the test says so.
    if (mode === "slow") {
      process.on("SIGUSR2", announce);
      process.stderr.write("mock peer: bound, not ready (pid " + process.pid + ")\n");
    } else {
      announce();
    }
  });
  if (mode === "late") {
    process.on("SIGUSR2", listen);
    setInterval(() => {}, 1000);
    process.stderr.write("mock peer: will bind port " + port + " (pid " + process.pid + ")\n");
  } else {
    listen();
  }
}
"#;

/// Verbatim-shaped output for the three CLI catalogue reads, short enough to embed: `models --verbose` prints a slug line then its JSON
/// body, `agent list` prints slug + JSON, `debug skill` prints JSON objects.
const CLI_MODELS_OUTPUT: &str = r#"openrouter/google/gemini-3.1-flash-lite
{
  "id": "google/gemini-3.1-flash-lite",
  "providerID": "openrouter",
  "name": "Gemini 3.1 Flash Lite"
}"#;

const CLI_AGENTS_OUTPUT: &str = r#"build
{
  "name": "build",
  "description": "Build agent",
  "mode": "primary"
}"#;

const CLI_SKILLS_OUTPUT: &str = r#"[
  {
    "name": "review",
    "description": "Review a diff",
    "location": "/skills/review/SKILL.md"
  }
]"#;

/// A peer's files. They stay until [`Peer::cleanup`].
#[derive(Clone, Debug)]
pub struct Peer {
    pub dir: String,
    /// A shell shim named `opencode`, as every mock peer does.
    pub bin: String,
}

impl Peer {
    /// Removes the peer's directory.
    #[track_caller]
    pub fn cleanup(&self) {
        sync::rm(&self.dir, RmOptions::RECURSIVE_FORCE).unwrap_or_else(|e| panic!("{e}"));
    }
}

/// The peer, in a temp dir of its own. Panics when it cannot be written.
#[track_caller]
pub fn make_peer() -> Peer {
    let dir = sync::mkdtemp(&path::join(&[&os::tmpdir(), "orq-opencode-peer-"])).unwrap_or_else(|e| panic!("{e}"));
    let script = path::join(&[&dir, "peer.mjs"]);
    let source = PEER_SOURCE.replace("${MINIMUM_OPENCODE_VERSION}", MINIMUM_OPENCODE_VERSION);
    sync::write_file(&script, source).unwrap_or_else(|e| panic!("{e}"));
    // The shim swallows the `serve` subcommand and forwards the flags, so the pool's real argv (`serve --hostname=… --port=…`) reaches
    // the peer unchanged. `--version` is answered by the shim itself: the real binary prints and exits, and the adapter's version probe
    // waits for that exit.
    let bin = path::join(&[&dir, "opencode"]);
    let version = format!("  echo \"${{MOCK_VERSION:-{MINIMUM_OPENCODE_VERSION}}}\"");
    let exec = format!("exec {} {} \"$@\"", json::stringify(&node_path()), json::stringify(&script));
    let shim = [
        "#!/bin/sh",
        r#"if [ "$1" = "--version" ]; then"#,
        &version,
        "  exit 0",
        "fi",
        // The catalogue fallbacks: the cwd-less snapshot reads these three subcommands instead of starting a server, so the peer
        // answers them in the real shapes the parsers were written against.
        r#"if [ "$1" = "models" ]; then"#,
        r#"  if [ "$MOCK_CLI_MODELS" = "fail" ]; then exit 1; fi"#,
        r#"  if [ -n "$MOCK_CLI_MODELS" ]; then printf "%s\n" "$MOCK_CLI_MODELS"; exit 0; fi"#,
        "  cat <<'MODELS'",
        CLI_MODELS_OUTPUT,
        "MODELS",
        "  exit 0",
        "fi",
        r#"if [ "$1" = "agent" ]; then"#,
        "  cat <<'AGENTS'",
        CLI_AGENTS_OUTPUT,
        "AGENTS",
        "  exit 0",
        "fi",
        r#"if [ "$1" = "debug" ]; then"#,
        "  cat <<'SKILLS'",
        CLI_SKILLS_OUTPUT,
        "SKILLS",
        "  exit 0",
        "fi",
        "shift",
        &exec,
        "",
    ]
    .join("\n");
    // Another process writes the executable: a child forked by a parallel test would briefly hold our own write descriptor (ETXTBSY).
    let write = SpawnSyncOptions { input: Some(shim.into_bytes()), ..Default::default() };
    exec_file_sync("/bin/sh", &["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh", &bin], write).unwrap_or_else(|e| panic!("{e}"));
    Peer { dir, bin }
}
