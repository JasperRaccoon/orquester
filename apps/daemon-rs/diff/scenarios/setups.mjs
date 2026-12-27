// What an agent CLI's setup and an agent profile take in: changes with the right revision, a git
// repository over HTTPS on this machine, a marketplace that is a folder here, and its plugins.
import { appendFileSync, readFileSync } from "node:fs";
import { basename, join } from "node:path";
import { Bitbucket } from "../lib/bitbucket.mjs";
import { q, seedProject, writeFiles } from "../lib/seed.mjs";
import { until } from "../lib/side.mjs";
import { GLOBAL_CONFIG } from "./kits.mjs";

const skill = (name, text = name) => `---\nname: ${name}\ndescription: About ${name}\n---\n${text}\n`;

/** The CLIs' setup with a marketplace in a folder of this machine and one of its plugins installed. */
function withPlugins(d) {
  const shop = join(d.world.home, "shop");
  const installed = join(d.world.home, ".claude/plugins/cache/shop/helper/1.0.0");
  const plugin = (name) => ({ ".claude-plugin/plugin.json": JSON.stringify({ name, version: "1.0.0", description: `The ${name}` }), "skills/assist/SKILL.md": skill("assist"), "commands/go.md": "Go\n", "hooks/hooks.json": JSON.stringify({ hooks: { Stop: [{ hooks: [{ type: "command", command: "echo plugin" }] }] } }), "run.sh": { text: "#!/bin/sh\necho hi\n", mode: 0o755 } });
  writeFiles(d.world.home, {
    ...GLOBAL_CONFIG,
    ".claude/skills/roto/SKILL.md": skill("roto"),
    ".grok/GROK.md": "old rules of Grok\n",
    ".claude/settings.json": JSON.stringify({ enabledPlugins: { "helper@shop": true }, hooks: { Stop: [{ hooks: [{ type: "command", command: "echo done" }] }] } }),
    ".claude/plugins/known_marketplaces.json": JSON.stringify({ shop: { source: { source: "directory", path: shop }, installLocation: shop, lastUpdated: "2026-01-01T00:00:00.000Z" } }),
    ".claude/plugins/installed_plugins.json": JSON.stringify({ version: 2, plugins: { "helper@shop": [{ scope: "user", installPath: installed, version: "1.0.0", installedAt: "2026-01-01T00:00:00.000Z", lastUpdated: "2026-01-01T00:00:00.000Z" }] } })
  });
  writeFiles(shop, { ".claude-plugin/marketplace.json": JSON.stringify({ name: "shop", owner: { name: "Ada" }, plugins: [{ name: "helper", source: "./plugins/helper", description: "Helps", version: "1.0.0" }, { name: "other", source: "./plugins/other", description: "Another", version: "2.0.0" }, { name: "away", source: { source: "github", repo: "a/b" } }, { name: "gone", source: "./plugins/gone" }] }) });
  for (const name of ["helper", "other"]) writeFiles(join(shop, "plugins", name), plugin(name));
  writeFiles(installed, plugin("helper"));
}

/** A repository with skills in it, that git may clone although nobody vouches for the server. */
async function repository(d) {
  const server = await Bitbucket.start(d);
  server.public = true;
  appendFileSync(join(d.world.home, ".gitconfig"), "[http]\n\tsslVerify = false\n\tproxy =\n");
  writeFiles(server.work, { "skills/alpha/SKILL.md": skill("alpha"), "skills/alpha/more/notes.md": "notes\n", "skills/beta/SKILL.md": skill("beta"), "commands/ship.md": "---\ndescription: Ships\n---\nShip\n" });
  server.commit("skills/alpha/link.md", "a file\n", "skills");
  server.push("main");
  return server;
}

async function globals(d) {
  withPlugins(d);
  await d.start();
  await d.events();
  const base = "/api/agent-profile";
  for (const agent of ["claude", "codex", "grok", "opencode"]) {
    const at = `${base}/${agent}`;
    const snapshot = async () => (await d.get(at, { quiet: true })).json;
    const row = async (kind, name) => (await snapshot()).items.find((item) => item.kind === kind && item.name === name && item.editable !== false);
    const add = (draft) => d.post(`${at}/items`, { draft }, { step: `${agent}: add ${draft.kind}` });
    const { info } = (await d.get(`${at}/instructions`, { quiet: true })).json;
    if (agent === "grok") await d.post(`${at}/instructions/migrate-legacy`, { revision: info.revision });
    const current = (await d.get(`${at}/instructions`, { step: `${agent}: the instructions`, quiet: agent !== "grok" })).json.info;
    await d.put(`${at}/instructions`, { text: "New rules ñ\n", revision: current.revision });
    await add({ kind: "mcp", mcp: { name: "added", transport: "stdio", command: "node", args: ["a.js"], env: [{ key: "K", value: "hidden" }] } });
    await add({ kind: "skill", document: { name: "fresh", frontmatter: { description: "Fresh" }, body: "Fresh.\n" } });
    await add({ kind: "command", document: { name: "brief", frontmatter: { description: "Brief" }, body: "Brief.\n" } });
    await add({ kind: "hook", hook: { event: "Stop", command: "echo bye" } });
    const drafts = {
      mcp: ["added", { kind: "mcp", mcp: { name: "changed", transport: "stdio", command: "node", args: ["b.js"], env: [{ key: "K", keep: true }] } }, "changed"],
      skill: ["fresh", { kind: "skill", document: { name: "fresher", frontmatter: { description: "Fresher" }, body: "Fresher.\n" } }, "fresher"],
      command: ["brief", { kind: "command", document: { name: "brief", frontmatter: { description: "Briefer" }, body: "Briefer.\n" } }, "brief"]
    };
    for (const [kind, [name, draft, renamed]] of Object.entries(drafts)) {
      const step = (what) => ({ step: `${agent}: ${what} the ${kind}` });
      let item = await row(kind, name);
      if (!item) continue;
      await d.put(`${at}/items/${q(item.id)}`, { revision: item.revision, draft }, step("change"));
      item = (await row(kind, renamed)) ?? item;
      await d.post(`${at}/items/${q(item.id)}/enabled`, { revision: item.revision, enabled: false }, step("switch off"));
      item = (await row(kind, renamed)) ?? item;
      await d.post(`${at}/items/${q(item.id)}/enabled`, { revision: item.revision, enabled: true }, step("switch on"));
      item = (await row(kind, renamed)) ?? item;
      await d.post(`${at}/items/${q(item.id)}/copy`, { toAgent: agent === "claude" ? "grok" : "claude", onConflict: "keep-both" }, step("copy"));
      await d.delete(`${at}/items/${q(item.id)}?revision=${q(item.revision)}`, step("delete"));
    }
    const hook = (await snapshot()).items.find((item) => item.kind === "hook");
    if (hook) await d.post(`${at}/items/${q(hook.id)}/trust`, { revision: hook.revision }, { step: `${agent}: trust a hook` });
  }
  for (const path of ["shop/plugins", "shop/plugins/helper", "shop/plugins/other", "shop/plugins/away", "shop/plugins/gone", "shop/plugins/none"]) await d.get(`${base}/claude/marketplaces/${path}`);
  const server = await repository(d);
  const scanned = (await d.post(`${base}/claude/imports/git`, { url: `${server.url}/scm/eng/app.git` })).json;
  await d.post(`${base}/claude/imports/git`, { url: `${server.url}/scm/eng/none.git` });
  await d.get(`${base}/claude/imports/${scanned?.importId}`, { step: "what the repository holds" });
  await d.post(`${base}/claude/items`, { import: { importId: scanned?.importId, picks: (scanned?.candidates ?? []).map((item) => item.ref) } }, { step: "take all of it" });
  server.stop();
  await d.get(`${base}/claude`, { step: "claude at the end" });
  d.record("the CLIs' files", d.tree(d.world.home, { skip: (path) => !/^\.(claude|codex|grok|agents|config)/.test(path) }));
  await d.stop();
  d.recordAppdir();
  d.recordLogs();
}

async function profiles(d) {
  withPlugins(d);
  await d.start();
  await d.events();
  const settled = (value) => {
    if (Array.isArray(value)) return value.map(settled);
    if (!value || typeof value !== "object") return value;
    return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, key === "preparation" ? item.map((entry) => entry.agent) : settled(item)]));
  };
  d.pick = settled;
  const list = "/api/session-profiles";
  const made = (await d.post(list, { name: "Review" })).json;
  const at = `${list}/${(made.profile ?? made).id}`;
  // Changes that come quickly may share one preparation: each waits for the one before it.
  const prepared = () => until("the profile is prepared", async () => !(await d.get(list, { quiet: true })).json.profiles.some((item) => item.preparation.some((agent) => agent.state === "preparing")));
  const change = async (path, body, step) => {
    await prepared();
    const { json } = await d.get(at, { quiet: true });
    return (await d.post(`${at}${path}`, { revision: (json.profile ?? json).revision, ...body }, { step })).json;
  };
  const global = (await d.get(`${at}/imports/global?agent=claude`)).json;
  const ids = (global?.items ?? []).filter((item) => !item.unavailable).map((item) => item.id);
  await change("/imports/global", { agent: "claude", itemIds: ids, instructions: "append", onConflict: "keep-both" }, "take all of Claude's setup");
  await change("/imports/global", { agent: "claude", itemIds: ids.slice(0, 3), instructions: "replace", onConflict: "skip" }, "take some of it again");
  await change("/imports/global", { agent: "claude", itemIds: ids.slice(0, 3) }, "take it once more, with no word on conflicts");
  const plugin = (global?.items ?? []).find((item) => item.kind === "plugin");
  await change("/plugins", { agent: "claude", source: { type: "marketplace", marketplace: "shop", plugin: "other" } }, "a plugin of the marketplace");
  await change("/plugins", { agent: "claude", source: { type: "marketplace", marketplace: "shop", plugin: "gone" } }, "a plugin whose folder is gone");
  await change("/plugins", { agent: "claude", source: { type: "global", itemId: plugin?.id ?? "plugin:none" }, onConflict: "replace" }, "the installed plugin");
  const server = await repository(d);
  const scanned = (await d.post(`${at}/imports/git`, { url: `${server.url}/scm/eng/app.git` })).json;
  await change(`/imports/${scanned?.importId}`, { picks: (scanned?.candidates ?? []).map((item) => item.ref), onConflict: "skip" }, "take the repository's skills");
  server.stop();
  await prepared();
  await d.get(at, { step: "the profile at the end" });
  // Versions that are no longer current are swept some time later: the current ones are what counts.
  d.skipFile = (path) => {
    const [, place, version] = /^(daemon\/session-profiles\/prepared\/.+?)\/(v-[^/]+)/.exec(path) ?? [];
    return version && JSON.parse(readFileSync(join(d.world.appdir, place, "current.json"), "utf8")).version !== version;
  };
  await d.stop();
  d.recordAppdir();
  d.recordLogs();
}

/** What fills a volume, from a scanner that always finds the same. */
async function storage(d) {
  const dir = seedProject(d);
  const file = (name, size, rest = {}) => ({ name, asize: size, dsize: size, ...rest });
  const folder = (name, ...inside) => [{ name, asize: 4096, dsize: 4096 }, ...inside];
  const nest = (path, inside) => path.split("/").filter(Boolean).reduceRight((rows, name) => [folder(name, ...rows)], inside)[0];
  const found = [1, 2, { progname: "gdu", progver: "v5.39.0", timestamp: 1767225600 }, folder("/",
    nest(dir, [file("README.md", 7_000_000_000), folder("empty"), folder("big", ...Array.from({ length: 30 }, (_, index) => file(`part-${index}`, 900_000_000 - index * 1_000_000)))]),
    folder("etc", file("passwd", 5_000_000_000), [{ name: "secret", asize: 0, dsize: 0, read_error: true }]),
    folder("linked", file("one", 3_000_000_000, { ino: 5, hlnkc: true }), file("two", 3_000_000_000, { ino: 5, hlnkc: true }), file("tiny", 10), file("odd ñ \"q\"", 2_000_000_000)))];
  const script = (body) => writeFiles(d.world.appdir, { "bin/gdu": { text: `#!/bin/sh\n[ "$1" = --version ] && { printf 'Version:\\t v5.39.0\\n'; exit 0; }\nwhile [ "$1" != -o ]; do shift; done\n${body}\n`, mode: 0o755 } });
  script(`cat > "$2" <<'END'\n${JSON.stringify(found)}\nEND`);
  // How full this machine is, and what else is mounted, is not the daemon's doing.
  const measured = (value) => {
    if (Array.isArray(value)) return value.map(measured);
    if (!value || typeof value !== "object") return value;
    return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, (key === "sizeBytes" && value.path === "/") || /^(total|used|free|unaccounted)Bytes|usedBytesAtScan|^device$|^fsType$/.test(key) ? typeof item : key === "name" && item === basename(d.root) ? "<the run's folder>" : key === "volumes" ? measured(item.filter((row) => row.id === "/")) : key === "children" ? measured(item.filter((row) => row.kind !== "unaccounted")) : measured(item)]));
  };
  d.pick = measured;
  d.pickFile = (path, entry) => (path.startsWith("daemon/storage/") ? JSON.parse(JSON.stringify(measured(entry)).replaceAll(`"${basename(d.root)}"`, "\"<the run's folder>\"")) : entry);
  await d.start();
  await d.events();
  const at = "/api/system/storage";
  const scanned = () => until("the scan is over", async () => { const { json } = await d.get(at, { quiet: true }); return json.scan.state === "idle" && json; });
  await d.get(at, { step: "before any scan" });
  await d.post(`${at}/scan`, { volume: "/" }, { pick: (value) => ({ supported: value.supported, scan: value.scan.state }) });
  await scanned();
  await d.get(at, { step: "after the scan" });
  for (const query of ["", "&depth=1", "&depth=6", "&depth=9", `&path=${q(dir)}`, `&path=${q(`${dir}/big`)}&depth=2`, "&path=/etc", "&path=/none", "&path=etc"]) await d.get(`${at}/tree?volume=/${query}`);
  await d.post(`${at}/delete`, { path: `${dir}/README.md` }, { step: "delete what the scan has seen" });
  await d.get(`${at}/tree?volume=/&path=${q(dir)}`, { step: "the project after the deletion" });
  script("echo 'cannot read this' >&2; exit 3");
  await d.post(`${at}/scan`, { volume: "/" }, { step: "a scan that fails", pick: (value) => value.scan.state });
  await scanned();
  await d.get(at, { step: "after the scan that failed" });
  script("sleep 60");
  await d.post(`${at}/scan`, { volume: "/" }, { step: "a scan that takes long", pick: (value) => value.scan.state });
  await d.post(`${at}/scan`, { volume: "/" }, { step: "a scan during a scan" });
  await d.delete(`${at}/scan`, { step: "stop the scan" });
  await scanned();
  await d.get(at, { step: "after the scan that was stopped" });
  d.recordEvents("events", { collapse: ["storage.changed"] });
  await d.stop();
  d.recordAppdir();
  d.recordLogs();
}

export default [
  { name: "storage-scan", about: "scans of the root volume with a stand-in scanner: the tree, a failure, a stop", run: storage },
  { name: "agent-profile-edits", about: "each CLI's own setup changed with the right revision, a marketplace in a folder, skills of a git repository", world: { fakes: ["claude", "codex", "grok", "opencode"] }, run: globals },
  { name: "session-profile-imports", about: "an agent profile filled from a CLI's setup, a marketplace, an installed plugin and a git repository", world: { fakes: ["claude", "codex", "grok", "opencode"] }, run: profiles }
];
