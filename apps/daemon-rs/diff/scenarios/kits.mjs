// What an owner keeps for agents: secrets, secret files, git and agent accounts, agent profiles
// (session profiles) and each agent CLI's own configuration.
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { until } from "../lib/side.mjs";
import { git, q, seedProject, writeFiles } from "../lib/seed.mjs";

const b64 = (value) => Buffer.from(JSON.stringify(value)).toString("base64url");
/** A JWT nobody signed: enough for the daemon to read an account's identity from. */
export const fakeJwt = (claims) => `${b64({ alg: "none", typ: "JWT" })}.${b64({ exp: 4_102_444_800, ...claims })}.c2ln`;

export const claudeLogin = (n = 1) => JSON.stringify({
  claudeAiOauth: { accessToken: `sk-ant-oat01-fake${n}`, refreshToken: `sk-ant-ort01-fake${n}`, expiresAt: 4_102_444_800_000, scopes: ["user:inference", "user:profile"], subscriptionType: "max", rateLimitTier: "default_claude_max_20x" }
});
export const codexLogin = (n = 1) => JSON.stringify({
  auth_mode: "chatgpt", OPENAI_API_KEY: null,
  tokens: {
    id_token: fakeJwt({ email: `codex${n}@example.invalid`, "https://api.openai.com/auth": { chatgpt_plan_type: "plus", chatgpt_account_id: `acc-${n}` } }),
    access_token: fakeJwt({ "https://api.openai.com/auth": { chatgpt_plan_type: "plus", chatgpt_account_id: `acc-${n}` }, "https://api.openai.com/profile": { email: `codex${n}@example.invalid` } }),
    refresh_token: `rt-fake-${n}`, account_id: `acc-${n}`
  },
  last_refresh: "2026-01-01T00:00:00Z"
});
export const grokLogin = (n = 1) => JSON.stringify({
  "https://auth.x.ai::fake-client": { key: fakeJwt({ sub: `user-${n}`, email: `grok${n}@example.invalid` }), auth_mode: "oidc", refresh_token: `grok-rt-${n}`, expires_at: "2099-01-01T00:00:00Z", user_id: `user-${n}`, email: `grok${n}@example.invalid`, oidc_issuer: "https://auth.x.ai", oidc_client_id: "fake-client" }
});

export const GLOBAL_CONFIG = {
  ".claude/CLAUDE.md": "# Mine\n\nBe brief.\n",
  ".claude/settings.json": `${JSON.stringify({ model: "opus", hooks: { Stop: [{ hooks: [{ type: "command", command: "echo done" }] }] }, unknown: { keep: true } }, null, 2)}\n`,
  ".claude/skills/review/SKILL.md": "---\nname: review\ndescription: Reviews a diff\nallowed-tools: [Read, Grep]\n---\n\nRead the diff.\n",
  ".claude/skills/review/notes/extra.md": "more\n",
  ".claude/skills/roto/SKILL.md": "---\nname: [unclosed\n---\nbody\n",
  ".claude/commands/ship.md": "---\ndescription: Ships it\n---\nShip $ARGUMENTS\n",
  ".claude.json": `${JSON.stringify({ mcpServers: { demo: { type: "stdio", command: "node", args: ["server.js"], env: { TOKEN: "super-secret" } }, web: { type: "http", url: "https://mcp.example.invalid/x", headers: { Authorization: "Bearer hidden" } } }, numStartups: 3 }, null, 2)}\n`,
  ".codex/config.toml": "# my comment\nmodel = \"gpt-5\"\n\n[mcp_servers.demo]\ncommand = \"node\"\nargs = [\"server.js\"]\n\n[mcp_servers.demo.env]\nTOKEN = \"super-secret\"\n",
  ".codex/AGENTS.md": "codex rules\n",
  ".codex/prompts/old.md": "An old prompt\n",
  ".agents/skills/shared/SKILL.md": "---\nname: shared\ndescription: Shared skill\n---\nShared.\n",
  ".grok/config.toml": "[mcp_servers.demo]\nurl = \"https://mcp.example.invalid/x\"\n",
  ".grok/AGENTS.md": "grok rules\n",
  ".config/opencode/opencode.json": "{\n  // a comment\n  \"mcp\": { \"demo\": { \"type\": \"local\", \"command\": [\"node\", \"server.js\"] } }\n}\n",
  ".config/opencode/AGENTS.md": "opencode rules\n",
  ".config/opencode/command/go.md": "Go $ARGUMENTS\n"
};

function zipped(d, name, files) {
  const dir = join(d.root, `zip-${name}`);
  writeFiles(dir, files);
  execFileSync(join(d.world.bin, "zip"), ["-q", "-X", "-r", "../packed.zip", "."], { cwd: dir, env: { PATH: d.world.bin, TZ: "UTC" } });
  const bytes = readFileSync(join(d.root, "packed.zip"));
  execFileSync(join(d.world.bin, "rm"), [join(d.root, "packed.zip")]);
  return bytes;
}
const upload = (d, path, body, step) => d.call("POST", path, { body, headers: { "content-type": "application/octet-stream" }, step });

export default [
  {
    name: "secrets",
    about: "secrets and their allowed commands, secret files of a repo's clones",
    async run(d) {
      const one = seedProject(d);
      git(d, one, "remote", "add", "origin", "https://github.com/acme/demo.git");
      const two = seedProject(d, { project: "demo-2" });
      git(d, two, "remote", "add", "origin", "git@github.com:acme/demo.git");
      writeFiles(one, { ".env": "A=1\nB=2\n", ".env.example": "A=\n", ".gitignore": "ignored/\n*.log\n.env\nkeys/\n", "keys/service.json": "{\"k\":1}\n" });
      writeFiles(two, { ".env": "A=1\nB=3\nC=4\n", ".gitignore": ".env\nkeys/\n" });
      await d.start();
      await d.events();
      const plugin = "/api/plugins/secret-files";
      const files = "/api/secret-files";
      const vault = `workspace=acme&repoKey=${q("github.com/acme/demo")}`;
      await d.all([
        ["GET", "/api/secrets"], ["POST", "/api/secrets", { name: "TOKEN", value: "v" }],
        ["GET", files], ["GET", `${files}/vault?${vault}`],
        ["PUT", plugin, { enabled: true }],
        ["GET", "/api/secrets"],
        ["POST", "/api/secrets", {}],
        ["POST", "/api/secrets", { name: "lower", value: "v" }],
        ["POST", "/api/secrets", { name: "EMPTY", value: "" }],
        ["POST", "/api/secrets", { name: "HUGE", value: "x".repeat(70_000) }, { step: "a huge secret" }],
        ["POST", "/api/secrets", { name: "SHORT", value: "abc" }]
      ]);
      const secret = (await d.post("/api/secrets", { name: "TOKEN", value: "a value nobody reads ñ" })).json?.secret;
      const own = (await d.post("/api/secrets", { name: "TOKEN", value: "of the project", projectPath: one }, { step: "a secret of a project" })).json?.secret;
      await d.post("/api/secrets", { name: "TOKEN", value: "again" }, { step: "a second secret of the same name" });
      await d.post("/api/secrets", { name: "OUT", value: "x", projectPath: "/etc" });
      const at = `/api/secrets/${secret?.id}`;
      const allowed = (await d.post(`${at}/allowed`, { command: "npm publish *", cwd: null, envNames: ["NPM_TOKEN"] })).json;
      const entry = allowed?.secret?.allowed?.[0]?.id;
      await d.all([
        ["POST", `${at}/allowed`, { command: "*" }], ["POST", `${at}/allowed`, {}], ["POST", `${at}/allowed`, { command: "x", envNames: ["PATH"] }],
        ["POST", `${at}/allowed`, { command: "x", machineId: "none" }], ["POST", `${at}/allowed`, { command: "npm publish *", cwd: one }],
        ["PUT", `${at}/allowed/${entry}`, { command: "npm publish --dry-run", cwd: "/tmp" }], ["PUT", `${at}/allowed/none`, { command: "x" }],
        ["PUT", at, { name: "RENAMED" }], ["PUT", at, { value: "another value" }], ["PUT", at, {}], ["PUT", "/api/secrets/none", { name: "X" }],
        ["DELETE", `${at}/allowed/${entry}`], ["DELETE", `${at}/allowed/none`],
        ["GET", "/api/secrets"], ["GET", `/api/secrets?projectPath=${q(one)}`], ["GET", `/api/secrets?projectPath=${q(two)}`],
        ["DELETE", `/api/secrets/${own?.id}`], ["DELETE", "/api/secrets/none"]
      ]);

      const body = { workspace: "acme", repoKey: "github.com/acme/demo" };
      await d.get(files, { step: "vaults: none" });
      const found = (await d.get(`${files}/candidates?${vault}`)).json;
      d.record("the candidates' files", (found?.candidates ?? []).map((item) => item.path));
      await d.all([
        ["GET", `${files}/candidates`], ["GET", `${files}/candidates?workspace=../x&repoKey=y`],
        ["POST", `${files}/setup`, {}], ["POST", `${files}/setup`, { ...body, files: [{ path: "../x", source: { projectPath: one } }], excluded: [] }],
        ["POST", `${files}/setup`, { ...body, files: [{ path: "README.md", source: { projectPath: one } }], excluded: [] }],
        ["POST", `${files}/setup`, { ...body, files: [{ path: ".env", source: { merge: true, primary: one } }], excluded: [".env.example"] }],
        ["GET", files], ["GET", `${files}/vault?${vault}`],
        ["PUT", `${files}/files`, { ...body, add: [{ path: "keys/service.json", source: { projectPath: one } }] }],
        ["PUT", `${files}/files`, { ...body, exclude: ["keys/other.json"], include: [".env.example"] }],
        ["PUT", `${files}/files`, { ...body, unmanage: ["nothing"] }],
        ["PUT", `${files}/files`, body]
      ]);
      d.record("clone 1 after the setup", d.tree(one, { skip: (path) => !/^(\.env|keys)/.test(path) }));
      d.record("clone 2 after the setup", d.tree(two, { skip: (path) => !/^(\.env|keys)/.test(path) }));
      writeFiles(two, { ".env": "A=1\nB=5\nC=4\n" });
      await until("the change is seen", async () => JSON.stringify((await d.get(`${files}/vault?${vault}`, { quiet: true })).json).includes("\"modified\""));
      await d.all([
        ["GET", `${files}/vault?${vault}`, undefined, { step: "the vault with a changed clone" }],
        ["GET", `${files}/compare?${vault}&projectPath=${q(two)}&path=.env`], ["GET", `${files}/compare?${vault}&projectPath=${q(two)}&path=none`],
        ["GET", `${files}/compare?${vault}`],
        ["POST", `${files}/push`, { ...body, projectPath: "/etc" }], ["POST", `${files}/push`, { ...body, projectPath: two, expect: { ".env": "wrong" } }],
        ["POST", `${files}/push`, { ...body, projectPath: two }], ["POST", `${files}/push`, { ...body, projectPath: two }, { step: "a second push" }],
        ["POST", `${files}/reset`, { ...body, projectPath: one, files: [".env"] }], ["POST", `${files}/reset`, { ...body, projectPath: one, files: ["none"] }]
      ]);
      d.record("clone 1 after the push", d.tree(one, { skip: (path) => !/^(\.env|keys)/.test(path) }));
      await d.restart();
      await d.events();
      await d.all([
        ["GET", "/api/secrets", undefined, { step: "secrets after a restart" }], ["GET", `${files}/vault?${vault}`, undefined, { step: "the vault after a restart" }],
        ["DELETE", `${files}/vault?${vault}`], ["DELETE", `${files}/vault?${vault}`, undefined, { step: "deleting the vault again" }],
        ["PUT", plugin, { enabled: false }], ["GET", "/api/secrets", undefined, { step: "secrets with the plugin off" }]
      ]);
      // The look at the clones at the start may be over before the bus is listened to.
      d.dropEvent = (item) => item.type === "secretFiles.changed" && item.payload.vault !== undefined;
      d.recordEvents("events after the restart");
      await d.stop();
      d.recordAppdir();
      d.recordLogs();
    }
  },
  {
    name: "accounts",
    about: "git accounts and agent accounts with no network: imports, defaults, links, removals",
    world: { fakes: ["claude", "codex", "grok"] },
    async run(d) {
      seedProject(d);
      await d.start();
      await d.events();
      await d.all([
        ["GET", "/api/accounts"], ["POST", "/api/accounts", {}], ["POST", "/api/accounts", { provider: "gitlab", label: "x" }],
        ["POST", "/api/accounts", { provider: "github", label: "x" }], ["POST", "/api/accounts", { provider: "bitbucket-dc", label: "x", token: "t" }],
        ["DELETE", "/api/accounts/none"], ["POST", "/api/accounts/none/test"], ["POST", "/api/accounts/none/token", { token: "x" }], ["POST", "/api/accounts/none/token", {}],
        ["POST", "/api/accounts/none/confirm-key"], ["GET", "/api/accounts/none/repos"], ["GET", "/api/accounts/none/orgs"],
        ["PUT", "/api/workspaces/acme", { gitAccountId: "none" }],
        ["POST", "/api/workspaces/acme/projects", { name: "cloned", source: "clone", cloneRef: { accountId: "none", fullName: "a/b" } }]
      ]);
      const path = "/api/agent-accounts";
      await d.get(path);
      const login = (content, label, step, options) => d.post(path, { content, ...(label ? { label } : {}) }, { step: `import ${step}`, ...options });
      const claude = (await login(claudeLogin(1), "Personal", "a Claude login")).json;
      const second = (await login(claudeLogin(2), undefined, "a second Claude login")).json;
      const codex = (await login(codexLogin(1), "Codex ñ", "a Codex login")).json;
      const grok = (await login(grokLogin(1), undefined, "a Grok login")).json;
      await login(claudeLogin(1), "Again", "the same Claude login again");
      await login(codexLogin(1), "Again", "the same Codex login again");
      await login("{}", undefined, "an empty login");
      await login("not json", undefined, "what is not JSON");
      await login(JSON.stringify({ claudeAiOauth: {} }), undefined, "a login with no token");
      await d.all([
        ["POST", path, {}], ["POST", path, { from: "/etc/passwd" }], ["POST", path, { from: "/etc/passwd" }, { via: "unix" }], ["POST", path, { from: "/none" }, { via: "unix" }],
        ["POST", path, { fromSystem: "grok" }],
        ["GET", path, undefined, { step: "the accounts" }],
        ["PUT", `${path}/defaults`, { claude: claude?.id }], ["PUT", `${path}/defaults`, { claude: "none" }], ["PUT", `${path}/defaults`, { codex: claude?.id }], ["PUT", `${path}/defaults`, { grok: null }], ["PUT", `${path}/defaults`, {}],
        ["GET", `${path}/claude/link`], ["POST", `${path}/claude/link/code`, { code: "x#y" }], ["POST", `${path}/claude/link/code`, {}]
      ]);
      await d.post(`${path}/claude/link`, undefined, { pick: (json) => { const url = new URL(json.url); return { ...json, url: [url.origin + url.pathname, ...[...url.searchParams].map(([key, value]) => [key, /state|challenge$/.test(key) ? value.length : value])] }; } });
      await d.post(`${path}/claude/link`, undefined, { step: "a second Claude link", pick: (json) => Object.keys(json) });
      await d.post(`${path}/claude/link/code`, { code: "not-the-shape" });
      await d.post(`${path}/claude/link/code`, { code: "code#wrong-state" });
      await d.delete(`${path}/claude/link`);
      for (const agent of ["codex", "grok"]) await d.all([["GET", `${path}/${agent}/link`], ["POST", `${path}/${agent}/link`], ["DELETE", `${path}/${agent}/link`]]);
      d.record("the account homes", d.tree(join(d.daemonDir, "agent-accounts")));
      await d.restart();
      await d.events();
      await d.get(path, { step: "the accounts after a restart" });
      await d.get("/api/gpt-image/settings", { step: "the image accounts" });
      await d.delete(`${path}/${claude?.id}`, { step: "removing the default Claude account" });
      await d.delete(`${path}/${grok?.id}`);
      await d.delete(`${path}/none`);
      await d.get(path, { step: "the accounts left" });
      d.record("what an account summary holds", [second, codex].map((item) => Object.keys(item ?? {})));
      d.recordEvents("events", { collapse: ["agent-accounts.changed", "usage.changed"] });
      await d.stop();
      d.recordAppdir();
      d.recordLogs();
    }
  },
  {
    name: "session-profiles",
    about: "agent profiles: CRUD, items of every kind, instructions, imports, export and import, copies, preparation",
    world: { fakes: ["claude", "codex", "grok", "opencode"] },
    async run(d) {
      seedProject(d);
      writeFiles(d.world.home, GLOBAL_CONFIG);
      await d.start();
      await d.events();
      // Preparation runs behind every change: only its settled state (recorded below) is a promise.
      const settled = (value) => {
        if (Array.isArray(value)) return value.map(settled);
        if (!value || typeof value !== "object") return value;
        return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, key === "preparation" ? item.map((entry) => entry.agent) : settled(item)]));
      };
      d.pick = settled;
      const list = "/api/session-profiles";
      await d.all([["GET", list], ["POST", list, {}], ["POST", list, { name: "" }], ["POST", list, { name: "x".repeat(81) }]]);
      let profile = (await d.post(list, { name: "Revisión", icon: "🔎", description: "Looks at diffs" })).json;
      profile = profile?.profile ?? profile;
      const at = `${list}/${profile.id}`;
      let revision = profile.revision;
      const change = async (method, path, body, step) => {
        const answer = await d.call(method, `${at}${path}`, { json: { revision, ...body }, step });
        revision = answer.json?.profile?.revision ?? answer.json?.revision ?? revision;
        return answer.json;
      };
      await d.post(list, { name: "Revisión" }, { step: "a profile with a taken name" });
      await d.get(at);
      await d.get(`${list}/none`);
      await change("PUT", "", { name: "Review", settings: { hideBuiltinSkills: { claude: false }, claudeWorkflowTool: false } }, "rename");
      await d.put(at, { revision: "old", name: "X" }, { step: "a change with an old revision" });
      await d.put(at, {}, { step: "a change without a revision" });
      const add = (draft, step) => change("POST", "/items", { draft }, `add ${step}`);
      const skill = await add({ kind: "skill", document: { name: "lint", frontmatter: { description: "Lints", "allowed-tools": ["Read"] }, body: "Lint it.\n" } }, "a skill");
      await add({ kind: "skill", document: { name: "Bad Name!", frontmatter: {}, body: "" } }, "a skill with a bad name");
      await add({ kind: "skill", document: { name: "lint", frontmatter: { description: "again" }, body: "x" } }, "a second skill of that name");
      await add({ kind: "command", document: { name: "ship", frontmatter: { description: "Ship" }, body: "Ship $ARGUMENTS\n" }, agents: ["claude", "codex"] }, "a command");
      const mcp = await add({ kind: "mcp", mcp: { name: "files", transport: "stdio", command: "node", args: ["x.js"], env: [{ key: "TOKEN", value: "hidden" }] } }, "an MCP server");
      await add({ kind: "mcp", mcp: { name: "web", transport: "http", url: "https://mcp.example.invalid", headers: [{ key: "Authorization", value: "Bearer hidden" }] } }, "a web MCP server");
      await add({ kind: "mcp", mcp: { name: "bad", transport: "stdio" } }, "an MCP server with no command");
      await add({ kind: "hook", hook: { event: "Stop", command: "echo done", timeoutSec: 5 }, agents: ["claude"] }, "a hook");
      await add({ kind: "hook", hook: { event: "Nonsense", command: "x" }, agents: ["claude"] }, "a hook of an unknown event");
      await add({ kind: "hook", hook: { event: "Stop", command: "x" }, agents: "all" }, "a hook for every agent");
      await add({ kind: "plugin", plugin: { name: "none", marketplace: "nowhere" }, agents: ["claude"] }, "a plugin");
      await add({ kind: "nonsense" }, "an unknown kind");
      const skillId = skill?.itemId;
      const mcpId = mcp?.itemId;
      await d.get(`${at}/items/${skillId}`);
      await d.get(`${at}/items/${mcpId}`);
      await d.get(`${at}/items/none`);
      await change("PUT", `/items/${skillId}`, { draft: { kind: "skill", document: { name: "lint-all", frontmatter: { description: "Lints" }, body: "Lint all.\n" } } }, "change the skill");
      await change("PUT", `/items/${mcpId}`, { draft: { kind: "mcp", mcp: { name: "files", transport: "stdio", command: "node", args: ["y.js"], env: [{ key: "TOKEN", keep: true }] } } }, "change the MCP server and keep its secret");
      await change("POST", `/items/${skillId}/enabled`, { enabled: false }, "switch the skill off");
      await change("POST", `/items/${skillId}/enabled`, { enabled: "x" }, "switch with a bad value");
      const text = (await d.get(`${at}/instructions`)).json;
      await d.put(`${at}/instructions`, { revision: text?.revision ?? "", text: "Be kind. ñ\n" });
      await d.put(`${at}/instructions`, { revision: "old", text: "x" });
      revision = (await d.get(at, { step: "the profile with everything" })).json?.revision ?? revision;
      if (typeof revision !== "string") revision = (await d.get(at, { quiet: true })).json.profile.revision;

      for (const agent of ["claude", "codex", "grok", "opencode", "none"]) await d.get(`${at}/imports/global?agent=${agent}`);
      const global = (await d.get(`${at}/imports/global?agent=claude`, { quiet: true })).json;
      await change("POST", "/imports/global", { agent: "claude", itemIds: (global?.items ?? []).filter((item) => !item.unavailable).map((item) => item.id), instructions: "append", onConflict: "keep-both" }, "import the global Claude setup");
      await change("POST", "/imports/global", { agent: "claude", itemIds: (global?.items ?? []).filter((item) => !item.unavailable && !/roto/.test(JSON.stringify(item))).map((item) => item.id), instructions: "append", onConflict: "keep-both" }, "import what can be read");
      await change("POST", "/imports/global", { agent: "claude", itemIds: ["none"] }, "import an unknown global item");
      const bundle = zipped(d, "skills", { "pack/alpha/SKILL.md": "---\nname: alpha\ndescription: A\n---\nAlpha\n", "pack/alpha/run.sh": { text: "#!/bin/sh\necho a\n", mode: 0o755 }, "pack/beta/SKILL.md": "---\nname: beta\ndescription: B\n---\nBeta\n", "readme.md": "x\n" });
      const scan = (await upload(d, `${at}/imports/upload?name=skills.zip`, bundle, "upload a zip of skills")).json;
      await upload(d, `${at}/imports/upload?name=one.md`, "---\nname: solo\ndescription: S\n---\nSolo\n", "upload a skill file");
      await upload(d, `${at}/imports/upload?name=../x.md`, "x", "upload with a path as its name");
      await upload(d, `${at}/imports/upload?name=broken.zip`, "not a zip", "upload a broken zip");
      await d.call("POST", `${at}/imports/upload?name=a.md`, { body: "x", headers: { "content-type": "text/plain" }, step: "upload as text" });
      await change("POST", `/imports/${scan?.importId}`, { picks: (scan?.candidates ?? []).map((item) => item.ref) }, "take the uploaded skills");
      await change("POST", "/imports/none", { picks: ["x"] }, "take from no import");
      for (const url of ["file:///etc", "https://git.example.invalid/x.git", "", "ext::sh -c id"]) await d.post(`${at}/imports/git`, { url });
      await change("POST", "/plugins", { agent: "claude", source: { type: "marketplace", marketplace: "nowhere", plugin: "none" } }, "copy a plugin nobody has");
      await change("POST", "/plugins", { agent: "claude", source: { type: "global", itemId: "none" } }, "copy a global plugin that is not there");
      await change("POST", "/plugins", { agent: "claude" }, "copy a plugin of nowhere");

      const zip = await d.get(`${at}/export`, { quiet: true });
      d.record("the export", { status: zip.status, type: zip.headers["content-type"], name: zip.headers["content-disposition"] });
      writeFiles(join(d.root, "export"), { "a.zip": zip.body });
      execFileSync(join(d.world.bin, "bsdtar"), ["-xf", "a.zip"], { cwd: join(d.root, "export") });
      d.recordTree("the exported files", join(d.root, "export"), { skip: (path) => path === "a.zip" });
      const copy = (await upload(d, `${list}/import?name=review.zip`, zip.body, "import the export")).json;
      await upload(d, `${list}/import?name=x.zip`, "nothing", "import what is no export");
      const twin = (await d.post(`${at}/duplicate`, { name: "Gemela" })).json;
      await d.post(`${at}/duplicate`, {});
      const twinProfile = twin?.profile ?? twin;
      const items = (await d.get(at, { quiet: true })).json;
      const copyProfile = copy?.profile ?? copy;
      await d.post(`${list}/${copyProfile?.id}/copy-from`, { revision: copyProfile?.revision, fromProfileId: profile.id, itemIds: (items.items ?? items.profile?.items ?? []).slice(0, 2).map((item) => item.id), onConflict: "skip" }, { step: "copy items between profiles" });
      await d.post(`${list}/${copyProfile?.id}/copy-from`, {}, { step: "copy nothing" });
      await until("every profile is prepared", async () => !(await d.get(list, { quiet: true })).json.profiles.some((item) => item.preparation.some((agent) => agent.state === "preparing")));
      d.pick = null;
      await d.get(`${at}/prepare-status`);
      await d.get(`${list}/none/prepare-status`);
      await d.get(list, { step: "the profiles" });
      revision = (await d.get(at, { quiet: true })).json?.revision ?? revision;
      await d.delete(`${at}/items/${skillId}?revision=${revision}`);
      await d.delete(`${at}/items/${skillId}?revision=old`, { step: "delete an item with an old revision" });
      await d.delete(at, { step: "delete without a revision" });
      await d.delete(`${list}/${twinProfile?.id}?revision=${twinProfile?.revision}`);
      await d.delete(`${list}/${twinProfile?.id}?revision=${twinProfile?.revision}`, { step: "delete a profile again" });
      await d.restart();
      d.pick = settled;
      await d.get(at, { step: "the profile after a restart" });
      await until("the profiles are prepared again", async () => !(await d.get(list, { quiet: true })).json.profiles.some((item) => item.preparation.some((agent) => agent.state === "preparing")));
      await d.stop();
      d.recordAppdir();
      d.recordLogs();
    }
  },
  {
    name: "agent-profile",
    about: "each agent CLI's own config: read, add, change, copy, trust, imports, instructions; the files keep what is not theirs",
    world: { fakes: ["claude", "codex", "grok", "opencode"] },
    async run(d) {
      seedProject(d);
      writeFiles(d.world.home, GLOBAL_CONFIG);
      await d.start();
      await d.events();
      const base = "/api/agent-profile";
      await d.get(base);
      await d.get(`${base}/daemon-mcp-servers`);
      await d.post(`${base}/daemon-mcp-servers/check`, { agent: "claude", name: "x", url: `http://127.0.0.1:${d.port}/mcp`, values: [] }, { via: "unix" });
      await d.post(`${base}/daemon-mcp-servers/check`, {}, { via: "unix" });
      for (const agent of ["claude", "codex", "grok", "opencode", "none"]) {
        const at = `${base}/${agent}`;
        const snapshot = (await d.get(at)).json;
        await d.get(`${at}/instructions`);
        const instructions = (await d.get(`${at}/instructions`, { quiet: true })).json;
        await d.put(`${at}/instructions`, { text: "New rules ñ\n", revision: instructions?.info?.revision ?? "x" });
        await d.put(`${at}/instructions`, { text: "Old", revision: "old" }, { step: `${agent}: instructions with an old revision` });
        await d.post(`${at}/instructions/migrate-legacy`, { revision: "x" });
        for (const item of snapshot?.items ?? []) {
          await d.get(`${at}/items/${q(item.id)}`, { step: `${agent}: read ${item.kind} ${item.name}` });
          if (item.kind === "skill") await d.get(`${at}/items/${q(item.id)}/files`, { step: `${agent}: files of ${item.name}` });
        }
        const add = async (draft, step, onConflict) => (await d.post(`${at}/items`, { draft, ...(onConflict ? { onConflict } : {}) }, { step: `${agent}: add ${step}` })).json;
        await add({ kind: "mcp", mcp: { name: "added", transport: "stdio", command: "node", args: ["a.js"], env: [{ key: "K", value: "hidden" }] } }, "an MCP server");
        await add({ kind: "mcp", mcp: { name: "demo", transport: "http", url: "https://x.example.invalid" } }, "an MCP server of a taken name");
        await add({ kind: "mcp", mcp: { name: "demo", transport: "http", url: "https://x.example.invalid" } }, "it keeping both", "keep-both");
        await add({ kind: "skill", document: { name: "fresh", frontmatter: { description: "Fresh" }, body: "Fresh.\n" } }, "a skill");
        await add({ kind: "command", document: { name: "brief", frontmatter: { description: "Brief" }, body: "Brief.\n" } }, "a command");
        await add({ kind: "hook", hook: { event: "Stop", command: "echo bye" } }, "a hook");
        await add({ kind: "nonsense" }, "an unknown kind");
        const now = (await d.get(at, { step: `${agent}: after the additions` })).json;
        const server = (now?.items ?? []).find((item) => item.kind === "mcp" && item.name === "added");
        // An edit carries back the revision of its item, not the snapshot's.
        const fresh = async ({ id }) => (await d.get(at, { quiet: true })).json.items.find((item) => item.id === id)?.revision;
        if (server) {
          const id = q(server.id);
          await d.put(`${at}/items/${id}`, { revision: server.revision, draft: { kind: "mcp", mcp: { name: "added", transport: "stdio", command: "node", args: ["b.js"], env: [{ key: "K", keep: true }] } } }, { step: `${agent}: change the server` });
          await d.put(`${at}/items/${id}`, { revision: "old", draft: { kind: "mcp", mcp: { name: "added", transport: "stdio", command: "x" } } }, { step: `${agent}: change with an old revision` });
          await d.post(`${at}/items/${id}/enabled`, { revision: await fresh(server), enabled: false }, { step: `${agent}: switch the server off` });
          const target = agent === "codex" ? "claude" : "codex";
          await d.get(`${at}/items/${id}/copy-preview?toAgent=${target}`, { step: `${agent}: preview a copy` });
          await d.post(`${at}/items/${id}/copy`, { toAgent: target, onConflict: "keep-both" }, { step: `${agent}: copy the server` });
          await d.delete(`${at}/items/${id}?revision=${q(await fresh(server))}`, { step: `${agent}: delete the server` });
        }
        const hook = (now?.items ?? []).find((item) => item.kind === "hook");
        if (hook) await d.post(`${at}/items/${q(hook.id)}/trust`, { revision: await fresh(hook) }, { step: `${agent}: trust a hook` });
        await d.get(`${at}/names/keep-both?kind=mcp&name=demo`);
        await d.get(`${at}/names/keep-both`);
        await d.get(`${at}/marketplaces/none/plugins`);
        await d.get(`${at}/marketplaces/none/plugins/x`);
        const scan = (await upload(d, `${at}/imports/upload?name=solo.md`, "---\nname: solo\ndescription: S\n---\nSolo\n", `${agent}: upload a skill`)).json;
        if (scan?.importId) {
          await d.get(`${at}/imports/${scan.importId}`);
          await d.post(`${at}/items`, { import: { importId: scan.importId, picks: scan.candidates.map((item) => item.ref) } }, { step: `${agent}: take the upload` });
        }
        await d.get(`${at}/imports/none`);
        await d.post(`${at}/imports/git`, { url: "file:///etc" });
      }
      d.record("the CLIs' files", d.tree(d.world.home, { skip: (path) => !/^\.(claude|codex|grok|agents|config)/.test(path) }));
      d.recordEvents("events");
      await d.stop();
      d.recordAppdir();
      d.recordLogs();
    }
  }
];
