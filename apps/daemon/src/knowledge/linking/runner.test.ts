import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, describe, it, type TestContext } from "node:test";
import { promisify } from "node:util";
import { FakeClock } from "../../workflows/agent/testing/fake-clock.ts";
import { InboxBroker } from "./inbox.ts";
import { writeMykgConfig } from "./mykg-config.ts";
import { mykgSessionPaths } from "./mykg-files.ts";
import { MYKG_SITE_DIR, mykgArgs, mykgEnv, MykgRun, procMykgProbe, stopStaleMykg, type MykgProcessProbe } from "./runner.ts";
import { FAKE_RUNTIME as RUNTIME, defaultAnswer, fakeSpawn } from "./testing.ts";

const roots: string[] = [];
after(async () => {
  await Promise.all(roots.map((root) => rm(root, { recursive: true, force: true })));
});

async function setup(entries: Record<string, string>): Promise<{ root: string; mykgDir: string; homeDir: string; inputDir: string }> {
  const root = await mkdtemp(join(tmpdir(), "orq-runner-"));
  roots.push(root);
  const mykgDir = join(root, "mykg");
  const inputDir = join(mykgDir, "input");
  const homeDir = join(root, "home");
  await mkdir(inputDir, { recursive: true });
  await mkdir(homeDir, { recursive: true });
  await writeMykgConfig(mykgDir, { concurrency: 2 });
  for (const [id, body] of Object.entries(entries)) await writeFile(join(inputDir, `${id}.md`), body);
  return { root, mykgDir, homeDir, inputDir };
}

/** Answers every task of a session's inbox until the run ends (a stand-in for the worker chats). */
function answerAll(broker: InboxBroker): Promise<number> {
  return (async () => {
    let answered = 0;
    let reply = await broker.next("worker");
    while (reply.kind === "task") {
      const submitted = await broker.submit("worker", reply.task.taskId, defaultAnswer(reply.task));
      if (!submitted.accepted) throw new Error(submitted.error);
      answered += 1;
      reply = submitted.next;
    }
    return answered;
  })();
}

describe("mykg argv and env", () => {
  it("refuses a recorded session name that could become a flag or a path", () => {
    for (const session of ["--help", "../x", "a/b"]) {
      assert.throws(() => mykgArgs({ inputDir: "/in", mode: "update", session }), /Not a myKG session name/, session);
      assert.throws(() => mykgArgs({ inputDir: "/in", mode: "rebuild", session }), /Not a myKG session name/, session);
    }
  });

  it("builds the four invocations", () => {
    assert.deepEqual(mykgArgs({ inputDir: "/in", mode: "full", session: null }), ["extract-graph", "/in"]);
    assert.deepEqual(mykgArgs({ inputDir: "/in", mode: "rebuild", session: "s2" }), ["extract-graph", "/in", "--session", "s2"]);
    assert.deepEqual(mykgArgs({ inputDir: "/in", mode: "update", session: "s1" }), ["extract-graph", "/in", "--session", "s1", "--update"]);
    assert.deepEqual(mykgArgs({ inputDir: "/in", mode: "grow-schema", session: "s1" }), [
      "extract-graph",
      "/in",
      "--session",
      "s1",
      "--update",
      "--append-with-grow-schema"
    ]);
    assert.throws(() => mykgArgs({ inputDir: "/in", mode: "update", session: null }));
  });

  it("is a minimal environment: HOME in the plugin, the venv first on PATH, nothing of the daemon's", () => {
    const env = mykgEnv(RUNTIME, "/plugin/mykg-home");
    assert.equal(env.HOME, "/plugin/mykg-home");
    assert.equal(env.PATH!.split(":")[0], "/plugin/runtime/versions/0.4.10/venv/bin");
    assert.equal(env.VIRTUAL_ENV, "/plugin/runtime/versions/0.4.10/venv");
    assert.equal(env.TIKTOKEN_CACHE_DIR, RUNTIME.tiktokenCacheDir, "the runtime's prefetched encodings");
    for (const key of Object.keys(env)) assert.doesNotMatch(key, /API_KEY|_TOKEN$|ANTHROPIC|OPENAI|CLAUDE|CODEX|ACCOUNT|SECRET/);
    assert.deepEqual(Object.keys(env).sort(), [
      "HOME",
      "LANG",
      "LC_ALL",
      "NO_COLOR",
      "PATH",
      "PYTHONDONTWRITEBYTECODE",
      "PYTHONIOENCODING",
      "PYTHONPATH",
      "PYTHONUNBUFFERED",
      "TERM",
      "TIKTOKEN_CACHE_DIR",
      "TMPDIR",
      "VIRTUAL_ENV",
      "XDG_CACHE_HOME",
      "XDG_CONFIG_HOME",
      "XDG_DATA_HOME"
    ]);
  });
});

describe("MykgRun (against a fake myKG)", () => {
  it("a first run creates and names its session, and its tasks are answered through the inbox", async () => {
    const dirs = await setup({ ke_aaaaaaaaaaaa: "Author: A\nalpha", ke_bbbbbbbbbbbb: "Author: B\nbeta" });
    const clock = new FakeClock();
    const run = new MykgRun({ runtime: RUNTIME, ...dirs, mode: "full", session: null }, { clock, spawn: fakeSpawn });
    const broker = new InboxBroker({ clock });
    const sessions: string[] = [];
    let answering: Promise<number> | null = null;
    run.onSession((session) => {
      sessions.push(session);
      void broker.attach(mykgSessionPaths(dirs.mykgDir, session).intermediate);
      answering = answerAll(broker);
    });
    const result = await run.done;
    broker.finish("run-finished");
    assert.equal(result.kind, "ok");
    assert.equal(sessions.length, 1);
    assert.equal(result.kind === "ok" && result.session, sessions[0]);
    assert.equal(await answering, 3, "one Pass 1 task and one Pass 2 task per entry");
    const nodes = (await readFile(mykgSessionPaths(dirs.mykgDir, sessions[0]!).nodes, "utf8")).trim().split("\n");
    assert.equal(nodes.length, 2);
    broker.dispose();
    const log = (await readFile(join(dirs.mykgDir, "fake-mykg.log"), "utf8")).trim().split("\n").map((line) => JSON.parse(line));
    assert.deepEqual(log[0].argv, ["extract-graph", dirs.inputDir]);
    assert.equal(log[0].env.HOME, dirs.homeDir);
    assert.equal(log[0].env.CLAUDE_CONFIG_DIR, undefined);
    assert.equal(log[0].env.ANTHROPIC_API_KEY, undefined);
  });

  it("a failed run reports the failed step and the stderr tail", async () => {
    const dirs = await setup({ ke_aaaaaaaaaaaa: "alpha" });
    await writeFile(join(dirs.mykgDir, "fake-mykg.json"), JSON.stringify({ fail: "names did not normalize" }));
    const clock = new FakeClock();
    const run = new MykgRun({ runtime: RUNTIME, ...dirs, mode: "full", session: null }, { clock, spawn: fakeSpawn });
    const broker = new InboxBroker({ clock });
    run.onSession((session) => void broker.attach(mykgSessionPaths(dirs.mykgDir, session).intermediate).then(() => answerAll(broker)));
    const result = await run.done;
    broker.dispose();
    assert.equal(result.kind, "failed");
    if (result.kind !== "failed") return;
    assert.match(result.error, /^myKG exited with code 1\./);
    assert.match(result.error, /normalize_names: names did not normalize/);
    assert.match(result.error, /PipelineHaltError/);
  });

  it("cancel stops the child and reports cancelled", async () => {
    const dirs = await setup({ ke_aaaaaaaaaaaa: "alpha" });
    const run = new MykgRun({ runtime: RUNTIME, ...dirs, mode: "full", session: null }, { clock: new FakeClock(), spawn: fakeSpawn });
    run.onSession(() => run.cancel());
    const result = await run.done;
    assert.equal(result.kind, "cancelled");
  });
});

const MYKG_CMDLINE = "/venv/bin/python /venv/bin/mykg extract-graph /plugin/input --session s --update";

/** A process table of one pid the test steers: what it is, and how it answers signals. */
function fakeProcess(clock: FakeClock, options: { cmdline?: string; startTime?: number; exitsOn?: NodeJS.Signals[] } = {}) {
  const signals: { signal: NodeJS.Signals; at: number }[] = [];
  let alive = true;
  const probe: MykgProcessProbe = {
    cmdline: async () => (alive ? (options.cmdline ?? MYKG_CMDLINE) : null),
    startTime: async () => (alive ? (options.startTime ?? 777) : null),
    signal: (_pid, signal) => {
      if (!alive) return false;
      signals.push({ signal, at: clock.now().getTime() });
      if ((options.exitsOn ?? ["SIGTERM"]).includes(signal)) alive = false;
      return true;
    }
  };
  return { probe, signals };
}

describe("stopStaleMykg", () => {
  it("leaves alone a pid that is not the recorded myKG child (another command, a reused pid, no process)", async () => {
    const clock = new FakeClock();
    const other = fakeProcess(clock, { cmdline: "/usr/bin/python3 -m http.server" });
    assert.equal(await stopStaleMykg({ pid: null, startTime: null }, { clock, probe: other.probe }), "none");
    assert.equal(await stopStaleMykg({ pid: 1234, startTime: null }, { clock, probe: other.probe }), "none");
    const reused = fakeProcess(clock, { startTime: 999 });
    assert.equal(await stopStaleMykg({ pid: 1234, startTime: 777 }, { clock, probe: reused.probe }), "none", "same command line, another start time");
    const elsewhere = fakeProcess(clock);
    assert.equal(await stopStaleMykg({ pid: 1234, startTime: 777, inputDir: "/other/input" }, { clock, probe: elsewhere.probe }), "none", "another appdir's myKG");
    for (const proc of [other, reused, elsewhere]) assert.deepEqual(proc.signals, []);
  });

  it("waits for the child to exit after SIGTERM", async () => {
    const clock = new FakeClock();
    const proc = fakeProcess(clock, { exitsOn: ["SIGTERM"] });
    const result = await clock.drive(stopStaleMykg({ pid: 1234, startTime: 777, inputDir: "/plugin/input" }, { clock, probe: proc.probe }));
    assert.equal(result, "stopped");
    assert.deepEqual(proc.signals.map((s) => s.signal), ["SIGTERM"]);
  });

  it("escalates to SIGKILL after the grace, and resolves only once the child is gone", async () => {
    const clock = new FakeClock();
    const start = clock.now().getTime();
    const proc = fakeProcess(clock, { exitsOn: ["SIGKILL"] });
    let settled = false;
    const stopping = stopStaleMykg({ pid: 1234, startTime: 777 }, { clock, probe: proc.probe, termGraceMs: 10_000 }).finally(() => (settled = true));
    await clock.advance(9_000);
    assert.equal(settled, false, "still waiting for the SIGTERM to take");
    assert.deepEqual(proc.signals.map((s) => s.signal), ["SIGTERM"]);
    assert.equal(await clock.drive(stopping), "stopped");
    assert.deepEqual(proc.signals.map((s) => [s.signal, s.at - start]), [["SIGTERM", 0], ["SIGKILL", 10_000]]);
  });

  it("answers alive when even SIGKILL does not end it within the bound", async () => {
    const clock = new FakeClock();
    const proc = fakeProcess(clock, { exitsOn: [] });
    assert.equal(await clock.drive(stopStaleMykg({ pid: 1234, startTime: 777 }, { clock, probe: proc.probe, termGraceMs: 1_000, killWaitMs: 1_000 })), "alive");
    assert.deepEqual(proc.signals.map((s) => s.signal), ["SIGTERM", "SIGKILL"]);
  });

  it("stops a real process through /proc (command line and start time)", { skip: process.platform !== "linux" }, async () => {
    const clock = new FakeClock();
    const child = spawn(process.execPath, ["-e", "setInterval(() => {}, 1000)", "mykg", "extract-graph", "/plugin/input"], { stdio: "ignore" });
    const exited = new Promise((resolve) => child.on("exit", (_code, signal) => resolve(signal)));
    const startTime = await procMykgProbe.startTime(child.pid!);
    assert.equal(typeof startTime, "number");
    assert.equal(await stopStaleMykg({ pid: child.pid!, startTime: startTime! + 1, inputDir: "/plugin/input" }, { clock }), "none", "a pid reused by another process");
    let result: string | undefined;
    const stopping = stopStaleMykg({ pid: child.pid!, startTime, inputDir: "/plugin/input" }, { clock }).then((value) => (result = value));
    assert.equal(await exited, "SIGTERM");
    // The child is gone: the next liveness check on the (fake) clock sees it.
    while (result === undefined) await clock.advance(100);
    await stopping;
    assert.equal(result, "stopped");
  });

  it("signals only this knowledge base's myKG extract, never another appdir's on a recycled pid", async () => {
    const clock = new FakeClock();
    for (const other of ["/venv/bin/python /venv/bin/mykg extract-graph /other/in --session s --update", "/venv/bin/mykg extract-graph /in/sub", "grep mykg extract-graph"]) {
      const proc = fakeProcess(clock, { cmdline: other });
      assert.equal(await stopStaleMykg({ pid: 1234, startTime: null, inputDir: "/in" }, { clock, probe: proc.probe }), "none", other);
      assert.deepEqual(proc.signals, [], other);
    }
    const ours = fakeProcess(clock, { cmdline: "/venv/bin/python /venv/bin/mykg extract-graph /in --session s --update", exitsOn: ["SIGTERM"] });
    assert.equal(await clock.drive(stopStaleMykg({ pid: 1234, startTime: null, inputDir: "/in" }, { clock, probe: ours.probe })), "stopped");
    for (const pid of [1, 1.5]) {
      const running = fakeProcess(clock, { cmdline: "/venv/bin/mykg extract-graph /in" });
      assert.equal(await clock.drive(stopStaleMykg({ pid, startTime: null, inputDir: "/in" }, { clock, probe: running.probe })), "none", `pid ${pid}`);
      assert.deepEqual(running.signals, [], `pid ${pid}`);
    }
  });
});

describe("Orquester's patch of myKG (mykg-site/sitecustomize.py)", () => {
  /** A stand-in `mykg` package at `version`: its own normalization refuses to run, its LLM call answers only once three are in flight. */
  async function fakeMykg(version: string): Promise<string> {
    const site = await mkdtemp(join(tmpdir(), "orq-mykg-site-"));
    roots.push(site);
    await mkdir(join(site, "mykg"), { recursive: true });
    await mkdir(join(site, `mykg-${version}.dist-info`), { recursive: true });
    await writeFile(join(site, `mykg-${version}.dist-info`, "METADATA"), `Metadata-Version: 2.1\nName: mykg\nVersion: ${version}\n`);
    await writeFile(join(site, "mykg", "__init__.py"), "");
    await writeFile(
      join(site, "mykg", "name_normalizer.py"),
      [
        "import json, threading",
        "class _cfg:",
        "    NORMALIZE_NAMES_MAX_PER_TYPE = 100",
        "    NORMALIZE_NAMES_BATCH_TOKEN_TARGET = 1",
        "    PASS2_MAX_WORKERS = 8",
        "NORMALIZE_SYSTEM_PROMPT = 'SYSTEM'",
        "calls = []",
        "three_at_once = threading.Barrier(3, timeout=30)",
        "def _estimate_tokens(obj): return len(json.dumps(obj)) // 4",
        "def llm_complete_with_retry(adapter, system, user, context_label):",
        "    calls.append(context_label)",
        "    three_at_once.wait()",
        "    t = next(iter(json.loads(user)))",
        "    return json.dumps({t: {t.lower() + '-alias': t.lower()}})",
        "def validate_normalization_output(out, inventory): return out, []",
        "def run_name_normalization(inventory, adapter): raise RuntimeError('the sequential loop ran')",
        ""
      ].join("\n")
    );
    return site;
  }

  /** `python3 -s -c <script> <args>` with Orquester's patch and `site` on its path. */
  const python = (site: string, script: string, ...args: string[]) =>
    promisify(execFile)("python3", ["-s", "-c", script, ...args], {
      env: { PATH: process.env.PATH ?? "/usr/bin:/bin", PYTHONPATH: `${MYKG_SITE_DIR}:${site}`, PYTHONDONTWRITEBYTECODE: "1" }
    });

  /** Whether this host has python3; the test is skipped when not. */
  async function needsPython(t: TestContext): Promise<boolean> {
    const has = await promisify(execFile)("python3", ["-c", "pass"]).then(() => true, () => false);
    if (!has) t.skip("python3 is not available here");
    return has;
  }

  const normalize = (site: string) =>
    python(
      site,
      "import json, mykg.name_normalizer as n; m, e = n.run_name_normalization({'A': ['a', 'b'], 'B': ['c', 'd'], 'C': ['e', 'f'], 'D': ['g']}, None); print(json.dumps({'map': m, 'errors': e, 'calls': sorted(n.calls)}))"
    );

  it("resolves each document's edges through that document's own nodes, not the last document's local ids", async (t) => {
    if (!(await needsPython(t))) return;
    const site = await fakeMykg("0.4.10");
    // myKG 0.4.10's assign_stable_ids, as it is (one id map for every document).
    await writeFile(
      join(site, "mykg", "assembler.py"),
      [
        "import logging",
        "from copy import deepcopy",
        "log = logging.getLogger('assembler')",
        "def _coerce_attr(val): return val if isinstance(val, dict) else {'value': val}",
        "def _stable_id(node_type, name_value): return node_type.lower() + '-' + name_value.lower().replace(' ', '-')",
        "def assign_stable_ids(raw):",
        "    updated = deepcopy(raw)",
        "    global_id_map = {}",
        "    for file_data in updated.values():",
        "        for node in file_data['nodes']:",
        "            new_id = _stable_id(node['type'], node['attributes']['name']['value'])",
        "            global_id_map[node['id']] = new_id",
        "            node['id'] = new_id",
        "    for file_data in updated.values():",
        "        for edge in file_data['edges']:",
        "            edge['from'] = global_id_map.get(edge['from'], edge['from'])",
        "            edge['to'] = global_id_map.get(edge['to'], edge['to'])",
        "    return updated",
        ""
      ].join("\n")
    );
    const doc = (agreement: string, party: string) => ({
      nodes: [
        { id: "agreement-nda", type: "NDA", attributes: { name: { value: agreement } } },
        { id: "org-1", type: "Org", attributes: { name: { value: party } } }
      ],
      edges: [{ from: "org-1", to: "agreement-nda", type: "party_to" }]
    });
    const raw = { "a.md": doc("NDA KPMG", "KPMG"), "b.md": doc("NDA HashtagFox", "HashtagFox") };
    const { stdout } = await python(
      site,
      `import json, sys, mykg.assembler as a; out = a.assign_stable_ids(json.loads(sys.argv[1])); print(json.dumps({k: v["edges"] for k, v in out.items()}))`,
      JSON.stringify(raw)
    );
    assert.deepEqual(JSON.parse(stdout), {
      "a.md": [{ from: "org-kpmg", to: "nda-nda-kpmg", type: "party_to" }],
      "b.md": [{ from: "org-hashtagfox", to: "nda-nda-hashtagfox", type: "party_to" }]
    });
  });

  it("unifies a concept across types the schema relates, made-up types, accents and spacing, when the assemble step runs", async (t) => {
    if (!(await needsPython(t))) return;
    const site = await fakeMykg("0.4.10");
    await writeFile(
      join(site, "mykg", "assembler.py"),
      [
        "import logging",
        "log = logging.getLogger('assembler')",
        "def _coerce_attr(val): return val if isinstance(val, dict) else {'value': val}",
        "def _stable_id(node_type, name_value): return node_type.lower() + '-' + '-'.join(name_value.lower().split())",
        "def assign_stable_ids(raw): raise RuntimeError('myKG assigned the ids itself')",
        ""
      ].join("\n")
    );
    await mkdir(join(site, "mykg", "steps"), { recursive: true });
    await writeFile(join(site, "mykg", "steps", "__init__.py"), "");
    await writeFile(join(site, "mykg", "steps", "step_assemble.py"), "from mykg.assembler import assign_stable_ids\ndef run_assemble(ctx): return assign_stable_ids(ctx.raw)\n");
    const schema = { concepts: [{ type: "Organization", parent: null }, { type: "Company", parent: "Organization" }, { type: "Person", parent: null }, { type: "Agreement", parent: null }, { type: "ServicesAgreement", parent: "Agreement" }] };
    const node = (id: string, type: string, name: string) => ({ id, type, attributes: { name: { value: name } } });
    const raw = {
      "a.md": { nodes: [node("org-1", "Organization", "Newry Global Media"), node("p-1", "Person", "Isabel García"), node("ag-1", "ServiceAgreement", "Contrato X")], edges: [] },
      "b.md": { nodes: [node("c-1", "Company", "Newry Global Media"), node("p-1", "Person", "IsabelGarcia"), node("p-2", "Person", "Isabel Garcia")], edges: [] }
    };
    const script = [
      "import json, sys, tempfile, pathlib, types",
      "import mykg.steps.step_assemble as step",
      "d = pathlib.Path(tempfile.mkdtemp()); (d / 'schema.json').write_text(sys.argv[2])",
      "out = step.run_assemble(types.SimpleNamespace(intermediate_dir=d, raw=json.loads(sys.argv[1])))",
      "print(json.dumps({k: [[n['id'], n['type']] for n in v['nodes']] for k, v in out.items()}))"
    ].join("\n");
    const { stdout } = await python(site, script, JSON.stringify(raw), JSON.stringify(schema));
    assert.deepEqual(JSON.parse(stdout), {
      "a.md": [["company-newry-global-media", "Company"], ["person-isabel-garcia", "Person"], ["servicesagreement-contrato-x", "ServicesAgreement"]],
      "b.md": [["company-newry-global-media", "Company"], ["person-isabel-garcia", "Person"], ["person-isabel-garcia", "Person"]]
    });
  });

  it("keeps concepts apart that differ only in letters outside a-z or in the sign a name ends with", async (t) => {
    if (!(await needsPython(t))) return;
    const site = await fakeMykg("0.4.10");
    // myKG 0.4.10's ids: a name's letters outside a-z are dropped.
    await writeFile(
      join(site, "mykg", "ids.py"),
      [
        "import re",
        "def stable_id(node_type, name):",
        "    cleaned = re.sub(r'[^a-z0-9\\s]', '', re.sub(r'\\s+', ' ', name.strip().lower()))",
        "    return re.sub(r'[^a-z0-9]', '', node_type.lower()) + '-' + re.sub(r'\\s+', '-', cleaned.strip())",
        ""
      ].join("\n")
    );
    await writeFile(
      join(site, "mykg", "assembler.py"),
      [
        "import logging",
        "from mykg.ids import stable_id as _ids_stable_id",
        "log = logging.getLogger('assembler')",
        "def _coerce_attr(val): return val if isinstance(val, dict) else {'value': val}",
        "def _stable_id(node_type, name_value): return _ids_stable_id(node_type, name_value)",
        "def assign_stable_ids(raw): raise RuntimeError('myKG assigned the ids itself')",
        ""
      ].join("\n")
    );
    const doc = (...nodes: [string, string][]) => ({ nodes: nodes.map(([type, name], i) => ({ id: `n-${i}`, type, attributes: { name: { value: name } } })), edges: [] });
    const raw = {
      "a.md": doc(["Person", "王伟"], ["Person", "Иван Петров"], ["Tool", "C"], ["Tool", "Isabel García"]),
      "b.md": doc(["Person", "李娜"], ["Person", "王伟"], ["Tool", "C++"], ["Tool", "C#"], ["Tool", "ガス"], ["Tool", "カス"])
    };
    const { stdout } = await python(
      site,
      `import json, sys, mykg.assembler as a; out = a.assign_stable_ids(json.loads(sys.argv[1])); print(json.dumps([[n["id"], n["attributes"]["name"]["value"]] for v in out.values() for n in v["nodes"]]))`,
      JSON.stringify(raw)
    );
    const nodes = JSON.parse(stdout) as [string, string][];
    assert.deepEqual(nodes.map(([, name]) => name), ["王伟", "Иван Петров", "C", "Isabel García", "李娜", "王伟", "C++", "C#", "ガス", "カス"], "no name is another's");
    const ids = new Map(nodes.map(([id, name]) => [name, id]));
    assert.equal(new Set(ids.values()).size, 9);
    assert.equal(nodes[0]![0], nodes[5]![0], "one concept in two documents keeps one id");
    assert.deepEqual([ids.get("C"), ids.get("Isabel García")], ["tool-c", "tool-isabel-garcia"], "a Latin name keeps myKG's id");
  });

  it("asks name normalization's batches at once on myKG 0.4.10, with its labels, and merges them as its loop did; another version is left alone", async (t) => {
    if (!(await needsPython(t))) return;
    const { stdout } = await normalize(await fakeMykg("0.4.10"));
    assert.deepEqual(JSON.parse(stdout), {
      map: { A: { "a-alias": "a" }, B: { "b-alias": "b" }, C: { "c-alias": "c" } },
      errors: [],
      calls: ["normalize_names batch 1/3", "normalize_names batch 2/3", "normalize_names batch 3/3"]
    });
    await assert.rejects(normalize(await fakeMykg("0.4.11")), /the sequential loop ran/);
  });
});
