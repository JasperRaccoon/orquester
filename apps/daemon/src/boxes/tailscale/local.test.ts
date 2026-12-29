import assert from "node:assert/strict";
import test from "node:test";

import {
  createLocalTailscale,
  parseServeRoutes,
  parseTailscaleStatus,
  serveTarget,
  type CommandRunner,
  type RunResult
} from "./local.ts";

// Shapes as `tailscale status --json` / `tailscale serve status --json` (1.102) print them, trimmed.
const STATUS_RUNNING = JSON.stringify({
  BackendState: "Running",
  TailscaleIPs: ["100.80.44.62", "fd7a:115c:a1e0::8835:2c3f"],
  Self: { DNSName: "ryzen7700.taila64f1b.ts.net.", HostName: "ryzen7700", TailscaleIPs: ["fd7a:115c:a1e0::8835:2c3f", "100.80.44.62"] },
  MagicDNSSuffix: "taila64f1b.ts.net",
  CertDomains: ["ryzen7700.taila64f1b.ts.net"]
});
const STATUS_STOPPED = JSON.stringify({ BackendState: "Stopped", Self: { DNSName: "ryzen7700.taila64f1b.ts.net.", TailscaleIPs: [] } });
const SERVE_DAEMON = JSON.stringify({
  TCP: { "10000": { HTTPS: true } },
  Web: { "ryzen7700.taila64f1b.ts.net:10000": { Handlers: { "/": { Proxy: "http://127.0.0.1:47831" } } } }
});
const SERVE_OTHER = JSON.stringify({
  TCP: { "10000": { HTTPS: true } },
  Web: { "ryzen7700.taila64f1b.ts.net:10000": { Handlers: { "/": { Proxy: "http://127.0.0.1:3000" } } } }
});
const DAEMON = { host: "127.0.0.1", port: 47831 };
const NAME = "ryzen7700.taila64f1b.ts.net";

class FakeRunner {
  calls: string[] = [];
  constructor(private readonly answer: (line: string) => RunResult | Error) {}
  run: CommandRunner = async (file, args) => {
    const line = [file, ...args].join(" ");
    this.calls.push(line);
    const result = this.answer(line);
    if (result instanceof Error) throw result;
    return result;
  };
}

const ok = (stdout: string): RunResult => ({ stdout, stderr: "" });
const failed = (stderr: string, extra: Record<string, unknown> = {}): Error => Object.assign(new Error(`Command failed: tailscale\n${stderr}`), { code: 1, stderr, stdout: "" }, extra);
const notFound = (): Error => Object.assign(new Error("spawn tailscale ENOENT"), { code: "ENOENT" });

test("parseTailscaleStatus: state, DNS name without the trailing dot, first IPv4", () => {
  assert.deepEqual(parseTailscaleStatus(STATUS_RUNNING), { running: true, dnsName: NAME, tailnetIp: "100.80.44.62", httpsCerts: true });
  assert.deepEqual(parseTailscaleStatus(STATUS_STOPPED), { running: false, dnsName: NAME, tailnetIp: null, httpsCerts: false });
  assert.deepEqual(parseTailscaleStatus(JSON.stringify({ BackendState: "Running", Self: { DNSName: "" } })), { running: true, dnsName: null, tailnetIp: null, httpsCerts: false });
  assert.equal(parseTailscaleStatus("not json"), null);
});

test("parseServeRoutes: each port's kind and proxy target, files and paths without one", () => {
  const json = JSON.stringify({
    TCP: { "443": { HTTPS: true }, "5173": { HTTPS: true }, "8443": { TCPForward: "127.0.0.1:9000", TerminateTLS: NAME }, "2222": { TCPForward: "localhost:22" } },
    Web: {
      [`${NAME}:443`]: { Handlers: { "/": { Path: "/srv/www" } } },
      [`${NAME}:5173`]: { Handlers: { "/": { Proxy: "http://[::1]:5173" } } }
    }
  });
  assert.deepEqual(parseServeRoutes(json, NAME).routes, [
    { port: 443, kind: "web", https: true, target: null },
    { port: 2222, kind: "tcp", https: false, target: { host: "localhost", port: 22, url: "http://localhost:22" } },
    { port: 5173, kind: "web", https: true, target: { host: "::1", port: 5173, url: "http://[::1]:5173" } },
    { port: 8443, kind: "tcp", https: true, target: { host: "127.0.0.1", port: 9000, url: "http://127.0.0.1:9000" } }
  ]);
});

test("serveTarget: loopback for loopback and wildcard binds, else the bound host", () => {
  assert.equal(serveTarget(DAEMON), "http://127.0.0.1:47831");
  assert.equal(serveTarget({ host: "0.0.0.0", port: 9000 }), "http://127.0.0.1:9000");
  assert.equal(serveTarget({ host: "192.168.1.5", port: 9000 }), "http://192.168.1.5:9000");
  assert.equal(serveTarget({ host: "fd00::5", port: 9000 }), "http://[fd00::5]:9000");
});

test("state: not installed", async () => {
  const runner = new FakeRunner(() => notFound());
  const local = createLocalTailscale({ daemonHttp: () => DAEMON, run: runner.run });
  const state = await local.state();
  assert.equal(state.installed, false);
  assert.equal(state.running, false);
  assert.equal(state.serveCommand, null);
  assert.equal(state.suggestedUrl, null);
});

test("state: installed but stopped, or tailscaled down", async () => {
  const stopped = createLocalTailscale({ daemonHttp: () => DAEMON, run: new FakeRunner(() => ok(STATUS_STOPPED)).run });
  const state = await stopped.state();
  assert.equal(state.installed, true);
  assert.equal(state.running, false);
  assert.equal(state.serving, false);
  assert.equal(state.serveCommand, "tailscale serve --bg --https=10000 http://127.0.0.1:47831");

  const down = createLocalTailscale({
    daemonHttp: () => DAEMON,
    run: new FakeRunner(() => failed("failed to connect to local tailscaled; it doesn't appear to be running")).run
  });
  assert.deepEqual([(await down.state()).installed, (await down.state()).running], [true, false]);
});

test("an unreadable serve response isn't an empty set of routes available to overwrite", async () => {
  const runner = new FakeRunner((line) => ok(line === "tailscale status --json" ? STATUS_RUNNING : "The Tailscale GUI failed to start"));
  const local = createLocalTailscale({ daemonHttp: () => DAEMON, run: runner.run });
  assert.equal((await local.snapshot()).serveKnown, false);
  const state = await local.state();
  assert.deepEqual([state.running, state.serving, state.suggestedUrl, state.serveCommand], [true, false, null, null]);
});

test("state: a port serves the daemon by any proxy form or a TLS-terminated forward, never on another machine's name or an address the daemon isn't bound to", async () => {
  const stateOf = (serve: string, daemon = DAEMON) =>
    createLocalTailscale({ daemonHttp: () => daemon, run: new FakeRunner((line) => ok(line === "tailscale status --json" ? STATUS_RUNNING : serve)).run }).state();
  const short = await stateOf(JSON.stringify({ Web: { [`${NAME}:443`]: { Handlers: { "/": { Proxy: "localhost:47831" } } } } }));
  assert.deepEqual([short.serving, short.servePort, short.suggestedUrl], [true, 443, `https://${NAME}`]);
  const tcp = await stateOf(JSON.stringify({ TCP: { "8443": { TCPForward: "127.0.0.1:47831", TerminateTLS: NAME } } }));
  assert.deepEqual([tcp.serving, tcp.servePort], [true, 8443]);
  const otherName = JSON.stringify({ Web: { "other.taila64f1b.ts.net:443": { Handlers: { "/": { Proxy: "http://127.0.0.1:47831" } } } } });
  assert.equal((await stateOf(otherName)).serving, false);
  // A daemon bound to its LAN address is not reached through loopback.
  assert.equal((await stateOf(SERVE_DAEMON, { host: "192.168.1.5", port: 47831 })).serving, false);
  const nothing = await stateOf("{}");
  assert.deepEqual([nothing.serving, nothing.servePort], [false, 10000]);
});

test("state: a read begun before a serve change is neither joined nor cached after it", async () => {
  let serving = false;
  let atPrefs!: () => void;
  const reached = new Promise<void>((resolve) => (atPrefs = resolve));
  let release!: () => void;
  const released = new Promise<void>((resolve) => (release = resolve));
  let prefsReads = 0;
  const runner = new FakeRunner((line) => {
    if (line === "tailscale status --json") return ok(STATUS_RUNNING);
    if (line === "tailscale serve status --json") return ok(serving ? SERVE_DAEMON : "{}");
    if (line.startsWith("tailscale serve --bg")) serving = true;
    return ok("{}");
  });
  const run: CommandRunner = async (file, args, options) => {
    if (args.includes("prefs") && (prefsReads += 1) === 1) {
      atPrefs();
      await released;
    }
    return await runner.run(file, args, options);
  };
  const local = createLocalTailscale({ daemonHttp: () => DAEMON, run, user: () => "orquester", isRoot: () => false });
  const before = local.state();
  await reached;
  assert.ok((await local.serve(10000)).ok);
  assert.equal((await local.state({ fresh: true })).serving, true);
  release();
  assert.equal((await before).serving, false);
  assert.equal(local.cached()?.serving, true);
});

test("state: serving the daemon, cached until fresh is asked", async () => {
  let now = 0;
  const runner = new FakeRunner((line) =>
    line === "tailscale status --json" ? ok(STATUS_RUNNING) : line === "tailscale debug prefs" ? ok(JSON.stringify({ OperatorUser: "orquester", WantRunning: true })) : ok(SERVE_DAEMON)
  );
  const local = createLocalTailscale({ daemonHttp: () => DAEMON, run: runner.run, now: () => now, user: () => "orquester", isRoot: () => false });
  assert.equal(local.cached(), null);
  const state = await local.state();
  assert.deepEqual(state, {
    installed: true,
    running: true,
    dnsName: NAME,
    tailnetIp: "100.80.44.62",
    servePort: 10000,
    serving: true,
    suggestedUrl: `https://${NAME}:10000`,
    serveCommand: "tailscale serve --bg --https=10000 http://127.0.0.1:47831",
    operatorOk: true
  });
  assert.deepEqual(local.cached(), state);
  now = 1_000;
  await local.state();
  assert.equal(runner.calls.length, 3);
  await local.state({ fresh: true });
  assert.equal(runner.calls.length, 6);
});

test("state: port 10000 serving another target is left alone; the next free port is suggested", async () => {
  const runner = new FakeRunner((line) => (line === "tailscale status --json" ? ok(STATUS_RUNNING) : ok(SERVE_OTHER)));
  const state = await createLocalTailscale({ daemonHttp: () => DAEMON, run: runner.run }).state();
  assert.equal(state.serving, false);
  assert.equal(state.servePort, 10001);
  assert.equal(state.suggestedUrl, `https://${NAME}:10001`);
  assert.equal(state.serveCommand, "tailscale serve --bg --https=10001 http://127.0.0.1:47831");
});

test("serve: runs tailscale serve without sudo when allowed", async () => {
  const runner = new FakeRunner(() => ok(""));
  const result = await createLocalTailscale({ daemonHttp: () => DAEMON, run: runner.run }).serve(10000);
  assert.deepEqual(result, { ok: true, port: 10000, sudo: false });
  assert.deepEqual(runner.calls, ["tailscale serve --bg --https=10000 http://127.0.0.1:47831"]);
});

test("serve: a permission refusal retries once through passwordless sudo", async () => {
  const runner = new FakeRunner((line) => (line.startsWith("tailscale serve") ? failed("Access denied: serve config denied") : ok("")));
  const result = await createLocalTailscale({ daemonHttp: () => DAEMON, run: runner.run }).serve(10000);
  assert.deepEqual(result, { ok: true, port: 10000, sudo: true });
  assert.deepEqual(runner.calls, [
    "tailscale serve --bg --https=10000 http://127.0.0.1:47831",
    "sudo -n true",
    "sudo -n tailscale serve --bg --https=10000 http://127.0.0.1:47831"
  ]);
});

test("serve: without sudo, the permission refusal names both remedies", async () => {
  const runner = new FakeRunner((line) =>
    line.startsWith("sudo") ? failed("sudo: a password is required") : failed("Access denied: serve config denied. Use 'sudo tailscale set --operator=$USER'")
  );
  const result = await createLocalTailscale({ daemonHttp: () => DAEMON, run: runner.run, user: () => "orquester" }).serve(10000);
  assert.equal(result.ok, false);
  assert.ok(!result.ok && result.reason === "permission");
  assert.deepEqual(result.commands, ["sudo tailscale set --operator=orquester", "sudo tailscale serve --bg --https=10000 http://127.0.0.1:47831"]);
  assert.match(result.message, /sudo tailscale set --operator=orquester/);
  assert.match(result.message, /sudo tailscale serve --bg --https=10000 http:\/\/127\.0\.0\.1:47831/);
  assert.deepEqual(runner.calls, ["tailscale serve --bg --https=10000 http://127.0.0.1:47831", "sudo -n true"]);
});

test("serve: another failure is reported with Tailscale's line and link", async () => {
  const runner = new FakeRunner(() => failed("Serve is not enabled on your tailnet.\nTo enable, visit:\n\n         https://login.tailscale.com/f/serve?node=abc\n"));
  const result = await createLocalTailscale({ daemonHttp: () => DAEMON, run: runner.run }).serve(10000);
  assert.deepEqual(result, { ok: false, reason: "failed", message: "Serve is not enabled on your tailnet. https://login.tailscale.com/f/serve?node=abc" });
  assert.equal(runner.calls.length, 1);
});

test("a command killed by its timeout is reported as Tailscale not answering", async () => {
  const runner = new FakeRunner((line) => Object.assign(new Error(`Command failed: ${line}\n`), { killed: true, signal: "SIGTERM", code: null, stdout: "", stderr: "" }));
  const local = createLocalTailscale({ daemonHttp: () => DAEMON, run: runner.run, user: () => "orquester", isRoot: () => false });
  const served = await local.serve(10000);
  assert.deepEqual(served, { ok: false, reason: "failed", message: "tailscale serve failed: Tailscale did not answer in time" });
  const operator = await local.setOperator();
  assert.ok(!operator.ok && operator.reason === "failed");
  assert.equal(operator.message, "tailscale set --operator failed: Tailscale did not answer in time");
});

test("state: operatorOk follows Tailscale's OperatorUser, and is absent when it can't be told", async () => {
  const answer = (prefs: RunResult | Error) => (line: string) =>
    line === "tailscale status --json" ? ok(STATUS_RUNNING) : line === "tailscale debug prefs" ? prefs : ok(SERVE_DAEMON);
  const other = createLocalTailscale({ daemonHttp: () => DAEMON, run: new FakeRunner(answer(ok(JSON.stringify({ OperatorUser: "jasper" })))).run, user: () => "orquester", isRoot: () => false });
  assert.equal((await other.state()).operatorOk, false);
  const unknown = createLocalTailscale({ daemonHttp: () => DAEMON, run: new FakeRunner(answer(failed("unknown subcommand"))).run, user: () => "orquester", isRoot: () => false });
  assert.equal("operatorOk" in (await unknown.state()), false);
  const root = new FakeRunner(answer(failed("unused")));
  assert.equal((await createLocalTailscale({ daemonHttp: () => DAEMON, run: root.run, isRoot: () => true }).state()).operatorOk, true);
  assert.ok(!root.calls.includes("tailscale debug prefs"));
});

test("setOperator: sudo -n tailscale set --operator=<user>; without passwordless sudo it names the command", async () => {
  const allowed = new FakeRunner(() => ok(""));
  const local = createLocalTailscale({ daemonHttp: () => DAEMON, run: allowed.run, user: () => "orquester", isRoot: () => false });
  assert.deepEqual(await local.setOperator(), { ok: true, sudo: true });
  assert.deepEqual(allowed.calls, ["sudo -n tailscale set --operator=orquester"]);

  const refused = createLocalTailscale({ daemonHttp: () => DAEMON, run: new FakeRunner(() => failed("sudo: a password is required")).run, user: () => "orquester", isRoot: () => false });
  const result = await refused.setOperator();
  assert.ok(!result.ok && result.reason === "permission");
  assert.equal(result.command, "sudo tailscale set --operator=orquester");
});

test("setOperator: another failure is reported with the command's own line", async () => {
  for (const stderr of ["failed to connect to local tailscaled; it doesn't appear to be running", "sudo: tailscale: command not found"]) {
    const runner = new FakeRunner((line) => failed(stderr, { message: `Command failed: ${line}\n${stderr}` }));
    const result = await createLocalTailscale({ daemonHttp: () => DAEMON, run: runner.run, user: () => "orquester", isRoot: () => false }).setOperator();
    assert.deepEqual(result, { ok: false, reason: "failed", message: stderr, command: "sudo tailscale set --operator=orquester" });
  }
});

test("setOperator: sudo's warning about this machine's name does not hide the command's error", async () => {
  const warning = "sudo: unable to resolve host box-1: Name or service not known";
  for (const [stderr, message] of [
    [`${warning}\nfailed to connect to local tailscaled`, "failed to connect to local tailscaled"],
    [warning, warning]
  ] as const) {
    const runner = new FakeRunner(() => failed(stderr));
    const result = await createLocalTailscale({ daemonHttp: () => DAEMON, run: runner.run, user: () => "orquester", isRoot: () => false }).setOperator();
    assert.equal(result.ok === false && result.message, message);
  }
});

test("unserve: removes one port's handler, through sudo -n when Tailscale refuses the user", async () => {
  const runner = new FakeRunner((line) => (line.startsWith("tailscale serve") ? failed("Access denied: serve config denied") : ok("")));
  const result = await createLocalTailscale({ daemonHttp: () => DAEMON, run: runner.run }).unserve(5173);
  assert.deepEqual(result, { ok: true, sudo: true });
  assert.deepEqual(runner.calls, ["tailscale serve --https=5173 off", "sudo -n true", "sudo -n tailscale serve --https=5173 off"]);
});
