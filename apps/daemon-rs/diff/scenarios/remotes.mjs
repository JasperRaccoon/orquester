// Git accounts, their repositories and the triggers that watch them, against a Bitbucket Server on loopback.
import { join } from "node:path";
import { Bitbucket } from "../lib/bitbucket.mjs";
import { git, q, seedProject } from "../lib/seed.mjs";
import { until } from "../lib/side.mjs";

/** Key files are random bytes: that they are there, with their mode and kind, is what is compared. */
const keys = (path, entry) => (/^-----BEGIN OPENSSH PRIVATE KEY-----\n/.test(entry.body ?? "") ? { privateKey: entry.body.split("\n").length } : entry);

async function connect(d, body, step) {
  const answer = await d.post("/api/accounts", { provider: "bitbucket-server", ...body }, { step });
  const key = answer.json?.publicKey?.split(" ")[1];
  if (key) d.pairs.push([key, `<KEY ${body.label}>`]);
  return answer.json;
}

async function accounts(d) {
  seedProject(d);
  d.pickFile = keys;
  const bitbucket = await Bitbucket.start(d);
  try {
    await d.start();
    await d.events();
    const alice = { label: "Work", token: "alice-token", username: "alice", baseUrl: `${bitbucket.url}/`, caCertPem: bitbucket.cert };
    await connect(d, { ...alice, baseUrl: undefined }, "no address");
    await connect(d, { ...alice, username: "" }, "no username");
    await connect(d, { ...alice, caCertPem: undefined }, "a certificate nobody vouches for");
    await connect(d, { ...alice, baseUrl: bitbucket.origin }, "the wrong path of the server");
    await connect(d, { ...alice, baseUrl: "http://127.0.0.1:1" }, "a server that is not there");
    await connect(d, { ...alice, baseUrl: "not a url" }, "an address that is none");
    await connect(d, { ...alice, token: "wrong" }, "a wrong token");
    await connect(d, { ...alice, username: "bob" }, "the token of somebody else");
    const work = await connect(d, { ...alice, tokenExpiresAt: "2030-01-02" }, "connect alice");
    const hand = await connect(d, { ...alice, label: "By hand", token: "carol-token", username: "carol" }, "connect carol, whose key is added by hand");
    const at = `/api/accounts/${work.id}`;
    await d.all([["GET", "/api/accounts"], ["GET", `${at}/repos`], ["GET", `${at}/orgs`], ["POST", `${at}/test`], ["POST", `${at}/token`, { token: "bob-token" }], ["POST", `${at}/token`, { token: "nobody" }], ["POST", `${at}/token`, { token: "alice-second-token", tokenExpiresAt: "2031-01-02" }], ["POST", `/api/accounts/${hand.id}/confirm-key`, undefined, { step: "the key is not there yet" }]]);
    bitbucket.keys.push({ id: 90, text: `${hand.publicKey.split(" ").slice(0, 2).join(" ")} pasted`, user: "carol" });
    await d.post(`/api/accounts/${hand.id}/confirm-key`, undefined, { step: "the key was pasted" });
    // A workspace of that account: clones, a new repository, and git with the account's own credentials.
    await d.post("/api/workspaces", { name: "corp", gitAccountId: work.id });
    const projects = "/api/workspaces/corp/projects";
    for (const [step, body] of Object.entries({
      "clone by address": { url: `${bitbucket.url}/scm/ENG/app.git` }, "clone it again": { url: "ENG/app" }, "clone by short name at a branch": { url: "ENG/app", name: "side", ref: "side" }, "clone at a commit": { url: `${bitbucket.url}/projects/ENG/repos/app/browse`, name: "at-commit", ref: git(d, bitbucket.work, "rev-parse", "main").trim() },
      "clone at a ref that is not there": { url: "ENG/app", name: "no-ref", ref: "nope" }, "a ref that is an option": { url: "ENG/app", name: "x", ref: "--upload-pack=x" }, "a repository that is not there": { url: "ENG/none" }, "a repository with no address": { url: "ENG/odd" }, "somebody else's address": { url: "https://github.com/a/b" }, "no address": { url: " " }
    })) await d.post(projects, { source: "clone", ...body }, { step });
    await d.post(projects, { source: "create", owner: "OPS", name: "fresh", visibility: "private", description: "A fresh one" });
    await d.post(projects, { source: "create", owner: "OPS", name: "fresh", visibility: "public" }, { step: "create it again" });
    await d.post(projects, { source: "create", owner: "ENG", name: "app2", visibility: "public" });
    await d.post(projects, { source: "create", owner: "ENG", name: "odd", visibility: "public" }, { step: "create a name the server has" });
    const dir = join(d.workspaces, "corp", "app");
    d.seed(join(dir, "mine.txt"), "mine\n");
    const act = (route, body, step) => d.post(`/api/git/${route}`, { path: dir, ...body }, { step: step ?? `${route} ${JSON.stringify(body ?? {})}` });
    await act("stage", { files: ["mine.txt"] });
    await act("commit", { summary: "With the account's name" });
    await act("push");
    await act("fetch");
    d.record("what the server has", git(d, bitbucket.dir("ENG", "app"), "log", "--all", "--format=%an <%ae> %s"));
    await d.get(`/api/git/log?path=${q(dir)}`);
    await d.delete(at, { step: "an account in use" });
    await d.delete("/api/workspaces/corp");
    await d.delete(at, { step: "an account nobody uses" });
    await d.get("/api/accounts", { step: "the accounts at the end" });
    d.record("what the server was asked", bitbucket.asked);
    d.recordEvents("events");
    await d.stop();
    d.recordTree("home", d.world.home, { skip: (path) => path.startsWith("workspaces/") });
    d.recordAppdir();
    d.recordLogs();
  } finally { bitbucket.stop(); }
}

/** Schedules that are due when the daemon starts, and refs that move between two starts. */
async function triggers(d) {
  d.pickFile = (path, entry) => {
    // How often the repository that is not there was asked for is the clock's.
    if (path === "daemon/workflow-state.json") for (const row of Object.values(entry.json?.git ?? {})) if (row.failures > 0) row.failures = "<some>";
    return keys(path, entry);
  };
  const bitbucket = await Bitbucket.start(d);
  try {
    await d.start();
    await d.events();
    const account = await connect(d, { label: "Work", token: "alice-token", username: "alice", baseUrl: bitbucket.url, caCertPem: bitbucket.cert }, "connect alice");
    await d.post("/api/workspaces", { name: "corp", gitAccountId: account.id });
    await d.post("/api/workspaces/corp/projects", { source: "clone", url: "ENG/app" });
    const project = { kind: "existing", projectPath: join(d.workspaces, "corp", "app") };
    const url = `${bitbucket.url}/scm/ENG/app.git`;
    const shell = { id: "Say", type: "shell", name: "Say", config: { script: "echo \"$WHAT\"", env: [{ name: "WHAT", value: "{{ trigger | json }}" }] } };
    const note = { id: "Note", type: "note", name: "Note", config: { text: "What starts it" } };
    const flow = async (name, type, config, rest = {}) => {
      const answer = await d.post("/api/workflows", { name, project, enabled: true, nodes: [{ id: "On", type, name: "On", config }, note, shell], edges: [{ source: "On", target: "Say" }], ...rest }, { step: `create ${name}` });
      if (!answer.json?.workflow) throw new Error(`create ${name}: ${answer.status} ${answer.body}`);
      return answer.json.workflow;
    };
    const flows = {
      schedule: await flow("On a schedule", "trigger.schedule", { preset: { kind: "daily", time: "03:30" }, cron: "30 3 * * *" }),
      missed: await flow("On a schedule that was missed", "trigger.schedule", { preset: { kind: "daily", time: "04:30" }, cron: "30 4 * * *" }),
      push: await flow("On a push", "trigger.git", { repo: { kind: "project" }, event: { kind: "push", branches: ["main", "rel/*"] } }),
      tag: await flow("On a tag", "trigger.git", { repo: { kind: "url", url, accountId: account.id }, event: { kind: "tag", pattern: "v*" } }, { project: { kind: "temp", workspace: "corp", source: { kind: "clone", url } } }),
      nowhere: await flow("On a repository that is not there", "trigger.git", { repo: { kind: "url", url: `${bitbucket.url}/scm/ENG/none.git`, accountId: account.id }, event: { kind: "push", branches: [] } })
    };
    const list = async () => (await d.get("/api/workflows", { quiet: true })).json.workflows;
    await until("every repository was looked at once", async () => (await list()).filter((row) => /push|tag/.test(row.name)).every((row) => /"lastPollAt":"/.test(JSON.stringify(row)) || /"(baselined)":true/.test(JSON.stringify(row))) && /"lastError":"/.test(JSON.stringify(await list())), { timeoutMs: 40_000, everyMs: 300 });
    await d.get("/api/workflows", { step: "the list once every repository was looked at" });
    await d.stop({ step: "stop before the refs move" });
    // Meanwhile: a commit, a branch and two tags on the server, and two schedules whose time has come.
    bitbucket.commit("README.md", "changed on the server\n", "second\n\nWith a body");
    git(d, bitbucket.work, "tag", "-a", "v2", "-m", "annotated");
    git(d, bitbucket.work, "tag", "other");
    git(d, bitbucket.work, "branch", "rel/1");
    bitbucket.push("main", "rel/1", "v2", "other");
    const { readFileSync, writeFileSync } = await import("node:fs");
    const file = join(d.daemonDir, "workflow-state.json");
    const state = JSON.parse(readFileSync(file, "utf8"));
    const due = (flowId, minutes) => { for (const [key, cursor] of Object.entries(state.schedules)) if (key.startsWith(flowId)) cursor.nextRunAt = new Date(Date.now() - minutes * 60_000).toISOString(); };
    due(flows.schedule.id, 2);
    due(flows.missed.id, 60);
    writeFileSync(file, `${JSON.stringify(state, null, 2)}\n`);
    await d.start();
    await d.events();
    const runs = async (key) => (await d.get(`/api/workflows/${flows[key].id}/runs`, { quiet: true })).json.runs;
    const over = (rows, count) => rows.length >= count && rows.every((run) => !["queued", "running", "waiting"].includes(run.status));
    await until("the triggers have fired", async () => over(await runs("schedule"), 1) && over(await runs("missed"), 1) && over(await runs("push"), 2) && over(await runs("tag"), 1), { timeoutMs: 60_000, everyMs: 300 });
    for (const key of Object.keys(flows)) {
      const rows = (await d.get(`/api/workflows/${flows[key].id}/runs`, { step: `the runs of ${key}` })).json.runs;
      for (const [index, run] of rows.entries()) await d.get(`/api/workflow-runs/${run.id}`, { step: `run ${index + 1} of ${key}` });
    }
    await d.get("/api/workflows", { step: "the list after they fired" });
    // Workflows that start together end in any order.
    d.recordEvents("events", { drop: ["workflow.upserted", "workflowRun.updated"], loose: ["workflowRun.finished"] });
    await d.stop();
    d.recordAppdir("appdir on disk", { skip: (path) => /workflow-runs?\/.*\.(log|ndjson)$/.test(path) });
    d.recordLogs();
  } finally { bitbucket.stop(); }
}

export default [
  { name: "git-accounts", about: "accounts of a Bitbucket Server on loopback: refusals, keys, tokens, repositories, clones, a new repository, a push", run: accounts },
  { name: "workflow-triggers", about: "schedules that are due or missed at a start, and git triggers on pushes and tags", run: triggers }
];
