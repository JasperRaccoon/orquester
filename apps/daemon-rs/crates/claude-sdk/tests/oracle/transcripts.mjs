// Golden vectors of getSessionMessages, forkSession and importSessionToStore:
//   env -i HOME=/tmp PATH="$PATH" node transcripts.mjs [fuzz cases] [seed] [output of the fuzz cases]
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import { sdk, writeGolden } from "./fake.mjs";

const S = "11111111-1111-4111-8111-111111111111";
const S2 = "22222222-2222-4222-8222-222222222222";
const dir = "/nonexistent/x";
const problem = (e) => ({ error: { name: e.name, message: e.message, ...(e.telemetryMessage && { telemetryMessage: e.telemetryMessage }) } });
const attempt = async (f) => {
  try {
    return await f();
  } catch (e) {
    return problem(e);
  }
};
const readStore = (entries, options = {}, id = S) =>
  attempt(() => sdk.getSessionMessages(id, { dir, ...options, sessionStore: { load: async () => entries, append: async () => {} } }));
/** Fresh ids and times by the order they appear in. */
const normal = (value) => {
  const ids = new Map();
  let text = JSON.stringify(value).replaceAll(/[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}/g, (id) => {
    if (id === S || id === S2) return id;
    if (!ids.has(id)) ids.set(id, `#${ids.size}`);
    return ids.get(id);
  });
  text = text.replaceAll(new RegExp(`${new Date().getUTCFullYear()}-\\d\\d-\\d\\dT\\d\\d:\\d\\d:\\d\\d\\.\\d\\d\\dZ`, "g"), "NOW");
  return JSON.parse(text);
};
const forkStore = (entries, options = {}, id = S) =>
  attempt(async () => {
    const appended = [];
    const result = await sdk.forkSession(id, { dir, ...options, sessionStore: { load: async (key) => (appended.push(["load", key]), entries), append: async (key, batch) => void appended.push(["append", key, batch]) } });
    return normal({ result, appended });
  });

let clock = 0;
const u = (uuid, parentUuid, x = {}) => ({ type: "user", uuid, parentUuid, sessionId: "s", message: { role: "user", content: uuid }, timestamp: new Date(1e12 + 1000 * clock++).toISOString(), ...x });
const a = (uuid, parentUuid, x = {}) => u(uuid, parentUuid, { type: "assistant", message: { role: "assistant", id: `m${uuid}`, content: [{ type: "text", text: uuid }] }, ...x });
const calls = (uuid, parentUuid, id, tools, x = {}) => a(uuid, parentUuid, { message: { role: "assistant", id, content: tools.map((id) => ({ type: "tool_use", id })) }, ...x });
const answer = (uuid, parentUuid, tools, x = {}) => u(uuid, parentUuid, { message: { role: "user", content: tools.map((tool_use_id) => ({ type: "tool_result", tool_use_id })) }, ...x });
const cb = (uuid, compactMetadata, x = {}) => ({ type: "system", subtype: "compact_boundary", uuid, parentUuid: null, sessionId: "s", timestamp: "2001-01-01T00:00:00.000Z", ...(compactMetadata !== undefined && { compactMetadata }), ...x });
const M = (anchorUuid, ...uuids) => ({ preservedMessages: { anchorUuid, uuids } });
const G = (headUuid, anchorUuid, tailUuid) => ({ preservedSegment: { headUuid, anchorUuid, tailUuid } });
const sum = (uuid = "s", parentUuid = "b") => u(uuid, parentUuid, { isCompactSummary: true });
const base = () => [u("u1", null), a("a1", "u1"), u("u2", "a1"), a("a2", "u2")];

// ---- reading
const read = [];
const want = async (name, entries, options = {}, id) => {
  const got = await readStore(entries, options, id);
  read.push({ name, entries, options, ...(id !== undefined && { id }), got });
};
const both = (name, entries) => want(name, entries, { includeSystemMessages: true });
await want("plain", base());
await want("without system", [cb("b", {}), sum(), a("a", "s")]);
await want("empty", []);
await want("null", null);
await want("not a uuid", base(), {}, "nope");
await want("upper case id", base(), {}, "AAAAAAAA-1111-4111-8111-111111111111");
for (const o of [{ limit: 2 }, { limit: 2, offset: 1 }, { offset: 3 }, { limit: 0, offset: 1 }, { offset: -2 }, { offset: -2, limit: 1 }, { limit: -1 }, { offset: 9, limit: 2 }, { offset: 0 }]) await want(`paging ${JSON.stringify(o)}`, base(), o);
for (const [name, meta] of Object.entries({
  nothing: { trigger: "manual" }, absent: undefined, null: null, segment: G("u2", "s", "a2"), messages: M("s", "u2", "a2"), "segment at the boundary": G("u2", "b", "a2"), "messages at the boundary": M("b", "u2", "a2"), "segment without its anchor": G("u2", "zz", "a2"),
  "segment without its tail": G("u2", "s", "zz"), "segment without its head": G("zz", "s", "a2"), "a message missing": M("s", "u2", "zz", "a2"), "no messages": M("s"), "both": { ...G("u1", "s", "a1"), ...M("s", "u2", "a2") }, "both, a message missing": { ...G("u2", "s", "a2"), ...M("s", "u2", "zz") },
  "messages without their anchor": M("zz", "u2", "a2"), "a message twice": M("s", "u2", "u2", "a2"), "the anchor as a message": M("s", "s", "a2"), "null messages": { preservedMessages: null }, "empty segment": { preservedSegment: {} }, "segment that only has ends": { preservedSegment: { headUuid: "u2", tailUuid: "a2" } },
  "segment that has no tail": { preservedSegment: { headUuid: "u2", anchorUuid: "s" } }, "messages that have no anchor": { preservedMessages: { uuids: ["u2", "a2"] } }, "messages that are no list": { preservedMessages: { anchorUuid: "s", uuids: "u2" } }, "messages that have no list": { preservedMessages: { anchorUuid: "s" } }
})) {
  await both(`compaction, ${name}: goes on from the summary`, [...base(), cb("b", meta), sum(), u("u3", "s"), a("a3", "u3")]);
  await both(`compaction, ${name}: goes on from before`, [...base(), cb("b", meta), sum(), u("u3", "a2"), a("a3", "u3")]);
  await both(`compaction, ${name}: ends there`, [...base(), cb("b", meta), sum()]);
}
await both("two compactions", [...base(), cb("b", M("s", "u2", "a2")), sum(), u("u3", "s"), a("a3", "u3"), cb("b2", M("s2", "u3", "a3")), sum("s2", "b2"), u("u4", "s2")]);
await both("the first compaction kept some", [...base(), cb("b", M("s", "u2", "a2")), sum(), u("u3", "s"), a("a3", "u3"), cb("b2", {}), sum("s2", "b2"), u("u4", "a3")]);
await both("a kept message hangs from the anchor", [...base(), u("k", "s"), cb("b", G("u2", "s", "k")), sum(), u("u3", "s")]);
await both("another subtype", [...base(), { ...cb("b", M("s", "u2", "a2")), subtype: "x" }, sum(), u("u3", "s")]);
await both("a user's compact_boundary", [...base(), { ...cb("b", M("s", "u2", "a2")), type: "user" }, sum(), u("u3", "s")]);
await both("fields", [
  { ...cb("b", {}), message: { x: 1 }, timestamp: null, origin: null }, u("s", "b", { timestamp: 5, origin: "s", isCompactSummary: true }), u("n", "s", { isCompactSummary: "true", origin: { kind: "human" }, agentId: "x", sessionId: null, message: null }),
  { type: "assistant", uuid: "z", parentUuid: "n", extra: 1 }
]);
await both("hidden ones", [u("u1", null), u("m", "u1", { isMeta: true }), { ...cb("c", {}), parentUuid: "m", isMeta: true }, { ...cb("d", {}), parentUuid: "c" }, a("t", "d", { teamName: "t" }), a("x", "t", { isSidechain: true }), { type: "progress", uuid: "p", parentUuid: "x" }, { type: "attachment", uuid: "q", parentUuid: "p" }, a("a1", "q")]);
await both("a system message at the end", [u("u1", null), { ...cb("m", {}), parentUuid: "u1" }]);
await both("only a system message", [cb("m", {})]);
await both("a cycle", [u("u1", "a1"), a("a1", "u1")]);
await both("a cycle one leaves", [u("u1", "a1"), a("a1", "u1"), u("u2", "a1")]);
await both("only a sidechain", [u("u1", null, { isSidechain: true })]);
await both("not transcripts", [{ type: "summary", uuid: "q" }, u("u1", null), { type: "custom-title", customTitle: "x" }, { ...a("a1", "u1"), uuid: 5 }, a("a2", "u1")]);
await want("parallel tools", [u("u1", null), calls("c1", "u1", "m", ["t1"]), calls("c2", "c1", "m", ["t2"]), calls("c3", "c2", "m", ["t3"]), answer("r2", "c2", ["t2"]), answer("r1", "c1", ["t1"]), answer("r3", "c3", ["t3"]), a("a2", "r1"), u("u2", "a2")]);
await want("parallel tools by their source", [u("u1", null), calls("c1", "u1", "m", ["t1"]), calls("c2", "c1", "m", ["t2"]), answer("r2", "zz", ["t2"], { sourceToolAssistantUUID: "c2" }), answer("r1", "c1", ["t1"]), a("a2", "r1")]);
await want("parallel tools, answered twice", [u("u1", null), calls("c1", "u1", "m", ["t1"]), calls("c2", "c1", "m", ["t2"]), answer("r2", "zz", ["t2"]), answer("r2b", "zz", ["t2"]), answer("r1", "c1", ["t1"]), a("a2", "r1")]);

// ---- fuzz
const [count = 150, seed = 7, output] = process.argv.slice(2);
let state = Number(seed);
const rnd = () => {
  state = (state + 0x6d2b79f5) | 0;
  let t = Math.imul(state ^ (state >>> 15), 1 | state);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const chance = (p) => rnd() < p;
const pick = (list) => list[Math.floor(rnd() * list.length)];
const fuzz = [];
for (let i = 0; i < Number(count); i++) {
  const entries = [];
  const ids = [];
  const some = () => (chance(0.05) ? "zz" : (pick(ids) ?? "zz"));
  const length = 1 + Math.floor(rnd() * 14);
  const tools = ["t1", "t2", "t3", "t4"];
  const makes = pick([0.02, 0.1, 0.3]);
  for (let n = 0; n < length; n++) {
    const uuid = chance(0.03) ? some() : `e${n}`;
    const type = chance(makes) ? "boundary" : pick(["user", "user", "assistant", "assistant", "assistant", "result", "result", "system", "progress", "attachment"]);
    const e = { type, uuid, parentUuid: ids.length === 0 || chance(0.06) ? null : chance(0.65) ? ids.at(-1) : some() };
    if (chance(0.02)) delete e.parentUuid;
    if (type === "user") e.message = { content: uuid };
    if (type === "assistant") {
      e.message = { content: chance(0.7) ? Array.from({ length: 1 + Math.floor(rnd() * 2) }, () => ({ type: "tool_use", id: pick(tools) })) : [{ type: "text" }] };
      if (chance(0.95)) e.message.id = pick(["m1", "m1", "m2", "m3"]);
    }
    if (type === "result") {
      e.type = "user";
      e.message = { content: Array.from({ length: 1 + Math.floor(rnd() * 2) }, () => ({ type: "tool_result", tool_use_id: pick(tools) })) };
      if (chance(0.3)) e.sourceToolAssistantUUID = some();
    }
    if (type === "boundary") {
      Object.assign(e, { type: "system", subtype: "compact_boundary" });
      if (chance(0.7)) e.parentUuid = null;
      const anchor = chance(0.5) ? `e${n + 1}` : chance(0.5) ? uuid : some();
      e.compactMetadata = {};
      if (chance(0.5)) e.compactMetadata.preservedMessages = { anchorUuid: anchor, uuids: Array.from({ length: Math.floor(rnd() * 4) }, some) };
      if (chance(0.5)) e.compactMetadata.preservedSegment = { headUuid: some(), anchorUuid: anchor, tailUuid: some() };
    }
    if (chance(0.85)) e.timestamp = `2001-01-01T00:00:0${Math.floor(rnd() * 5)}.000Z`;
    if (chance(0.04)) e.isSidechain = true;
    if (chance(0.04)) e.agentId = "g";
    if (chance(0.04)) e.isMeta = true;
    if (chance(0.02)) e.teamName = "t";
    entries.push(e);
    ids.push(uuid);
  }
  const got = await readStore(entries, { includeSystemMessages: true });
  if (output !== undefined || Array.isArray(got)) fuzz.push([entries, Array.isArray(got) ? got.map((m) => m.uuid).join(" ") : got]);
}
if (output !== undefined) {
  fs.writeFileSync(output, JSON.stringify(fuzz));
  process.exit(0);
}

// ---- forking
const fork = [];
const forked = async (name, entries, options = {}, id) => void fork.push({ name, entries, options, ...(id !== undefined && { id }), got: await forkStore(entries, options, id) });
await forked("whole", [{ type: "summary", summary: "x" }, ...base()]);
await forked("up to", base(), { upToMessageId: "a1" });
await forked("up to nothing", base(), { upToMessageId: "" });
await forked("up to an unknown one", base(), { upToMessageId: "zz" });
await forked("up to one twice", [...base(), u("a1", "a2")], { upToMessageId: "a1" });
await forked("not a uuid", base(), {}, "bad");
await forked("no id", base(), {}, "");
await forked("not found", null);
await forked("found empty", []);
await forked("only progress", [{ type: "progress", uuid: "p", parentUuid: null }]);
await forked("only a sidechain", [u("u1", null, { isSidechain: true })]);
await forked("only others", [{ type: "summary" }]);
await forked("replacements and a title", [...base(), { type: "content-replacement", sessionId: S, replacements: [{ a: 1 }] }, { type: "content-replacement", sessionId: "other", replacements: [{ a: 2 }] }, { type: "content-replacement", sessionId: S, replacements: "x" }, { type: "content-replacement", sessionId: S, replacements: [3] }], { title: "  My  " });
await forked("a blank title", base(), { title: "  " });
await forked("fields and links", [
  u("u1", null, { teamName: "t", agentName: "n", slug: "s", sourceToolAssistantUUID: "zz", logicalParentUuid: "nope", extra: [1], forkedFrom: { sessionId: "q", messageUuid: "r" } }), { type: "progress", uuid: "p", parentUuid: "u1" }, { type: "progress", uuid: "p2", parentUuid: "p" }, a("a1", "p2", { isSidechain: true }),
  { type: "assistant", uuid: "a2", parentUuid: "p2", message: {} }, { type: "attachment", uuid: "at", parentUuid: "a2", x: 1 }, { ...cb("b", M("u1", "a2")), logicalParentUuid: "at" }, u("u2", "gone", { logicalParentUuid: null, isMeta: true }), u("u3", "a1", { logicalParentUuid: "" }), { type: "progress", uuid: "p9", parentUuid: "b" }
]);
await forked("a uuid twice", [u("u1", null), a("a1", "u1"), u("u1", "a1"), a("a2", "u1")]);
await forked("a loop of progress", [{ type: "progress", uuid: "p", parentUuid: "q" }, { type: "progress", uuid: "q", parentUuid: "zz" }, u("u1", "q")]);

const titles = [];
const said = (content, x = {}) => u("u1", null, { message: { role: "user", content }, ...x });
const next = u("u2", "u1", { message: { role: "user", content: "second" } });
for (const entries of [
  [said("a"), { type: "custom-title", customTitle: "A" }, { type: "custom-title", customTitle: "B" }], [said("a"), { type: "custom-title", customTitle: "A" }, { type: "custom-title", customTitle: "" }], [said("a"), { type: "ai-title", aiTitle: "AI" }],
  [said("a"), { type: "custom-title", customTitle: "A" }, { type: "ai-title", aiTitle: "AI" }], [said("a", { toolUseResult: { customTitle: "N" } })], [said("a"), { type: "custom-title", customTitle: 5 }], [said("a"), { type: "last-prompt", lastPrompt: "LP" }, { type: "summary", summary: "SUM" }],
  [said("a"), { type: "custom-title", customTitle: 'q"b\\ü\n' }],
  ...[
    "x".repeat(200), "x".repeat(201), `${"x".repeat(195)}      yyyy   z`, `hello ${"😀".repeat(120)}`, `${"x".repeat(199)}😀😀`, " a\nb\n c ", "\r\na\r\nb\t", "", "  ", "<command-name>/foo</command-name>", "<command-name></command-name>", "<command-message>m</command-message>\n<command-name>/foo</command-name>\n<command-args>a b</command-args>",
    "<bash-input>ls -la</bash-input>", "pre <bash-input>x</bash-input> post", "<bash-input></bash-input>", "<bash-input>a\nb</bash-input>", "<bash-input>x", `<bash-input>${"y".repeat(210)}</bash-input>`, "<bash-input> x  </bash-input>", "<bash-input>1</bash-input><command-name>/2</command-name>", "<command-name>a b </command-name>", `<command-name>/${"y".repeat(210)}</command-name>`, "<local-command-stdout>x", "<session-start-hook>x", "<tick>x", "<goal>x", "<foo-bar>x", "<foo_1 a=b>x", "<Foo>x", "<1>x", "< foo>x", "<foo", "<foo/>x", "</foo>x", "  <foo>x", "a <foo>x",
    "[Request interrupted by user]", "[Request interrupted by user for tool use]", "[Request interrupted by user", "<ide_opened_file>x</ide_opened_file> hi", "Caveat: x", "/foo bar", [{ type: "image" }, { type: "text", text: "" }, { type: "text", text: "T2" }], [{ type: "tool_result", content: "x" }, { type: "text", text: "T2" }], [{ type: "text", text: 'say "tool_result"' }],
    [{ type: "text", text: "<foo>x" }, { type: "text", text: "T3" }], [null, "x", { type: "text", text: 5 }], null, 5, "\ufeff bom", "\u00a0nbsp\u3000", "\u2028x\u2029"
  ].flatMap((content) => [[said(content)], [said(content), next]]),
  [said("m", { isMeta: true }), next], [said("m", { isCompactSummary: true }), next], [{ ...said("m"), message: undefined }, next], [{ ...said("m"), message: "str" }, next], [said("m", { isSidechain: true }), next], [{ ...said("quote"), type: "assistant", x: { type: "user" } }, next],
  [said("<command-name>/one</command-name>"), u("u2", "u1", { message: { role: "user", content: "<command-name>/two</command-name>" } })]
]) {
  const got = await forkStore(entries);
  titles.push({ entries, title: got.appended[1][2].at(-1).customTitle });
}

// ---- project keys
const keys = [];
for (const path of ["/a/b c", "/a/é", "/a/e\u0301", "/a/_.-Z9", "/", `/x/${"y".repeat(197)}`, `/x/${"y".repeat(198)}`, `/x/${"y".repeat(300)}`, `/x/${"é😀".repeat(100)}`, "/a/../b", "/a//b/", "/😀"]) {
  let key;
  await sdk.getSessionMessages(S, { dir: path, sessionStore: { load: async (k) => ((key = k), null), append: async () => {} } });
  keys.push([path, key]);
}

// ---- the disk: `$ROOT` is the scene's directory, `$KEY(path)` that path's project key
const disk = [];
const keyOf = async (path) => {
  let key;
  await sdk.getSessionMessages(S, { dir: path, sessionStore: { load: async (k) => ((key = k), null), append: async () => {} } });
  return key.projectKey;
};
const scene = async (name, { dirs = [], links = [], git = [], files = [], home = false }, ops) => {
  const root = fs.realpathSync(fs.mkdtempSync(`${os.tmpdir()}/oracle-`));
  const real = async (text) => {
    text = text.replaceAll("$ROOT", root);
    for (const m of [...text.matchAll(/\$KEY(\d*)\(([^)]*)\)/g)]) text = text.replace(m[0], m[1] ? (await keyOf(m[2])).slice(0, Number(m[1])) : await keyOf(m[2]));
    return text;
  };
  const config = home ? `${root}/.claude` : `${root}/cfg`;
  if (home) delete process.env.CLAUDE_CONFIG_DIR;
  else process.env.CLAUDE_CONFIG_DIR = config;
  process.env.HOME = root;
  for (const d of dirs) fs.mkdirSync(await real(d), { recursive: true });
  for (const args of git) execFileSync("git", await Promise.all(args.map(real)), { stdio: "pipe" });
  for (const [target, path] of links) fs.symlinkSync(await real(target), await real(path));
  for (const [path, ...parts] of files) {
    const at = `${config}/${await real(path)}`;
    fs.mkdirSync(at.slice(0, at.lastIndexOf("/")), { recursive: true });
    const data = await Promise.all(parts.map(async (p) => (typeof p === "string" ? Buffer.from(await real(p)) : p.hex ? Buffer.from(p.hex, "hex") : Buffer.from(p.repeat.repeat(p.times)))));
    fs.writeFileSync(at, Buffer.concat(data));
  }
  const got = [];
  const shown = async (value) => {
    let text = JSON.stringify(normal(value) ?? null);
    for (const [path] of files) for (const m of path.matchAll(/\$KEY\(([^)]*)\)/g)) text = text.replaceAll(await real(m[0]), m[0]);
    for (const d of dirs) text = text.replaceAll(`"${await real(`$KEY(${d})`)}"`, `"$KEY(${d})"`);
    return JSON.parse(text.replaceAll(root, "$ROOT").replaceAll(root.replaceAll("/", "-"), "$DASHED"));
  };
  for (const [op, options = {}, id = S] of ops) {
    const o = { ...options };
    if (o.dir) o.dir = await real(o.dir);
    const before = new Set(fs.existsSync(config) ? fs.readdirSync(config, { recursive: true }) : []);
    const result = await attempt(async () => {
      if (op === "read") return (await sdk.getSessionMessages(id, o)).map((m) => m.uuid).join(" ");
      if (op === "fork" || op === "title") {
        await sdk.forkSession(id, o);
        const made = fs.readdirSync(config, { recursive: true }).filter((f) => !before.has(f));
        const out = made.map((f) => [f, (fs.statSync(`${config}/${f}`).mode & 0o777).toString(8), fs.readFileSync(`${config}/${f}`, "utf8").split("\n").map((l) => (l === "" ? "" : JSON.parse(l)))]);
        for (const f of made) fs.rmSync(`${config}/${f}`);
        return op === "title" ? out[0][2].at(-2).customTitle : out;
      }
      const batches = [];
      await sdk.importSessionToStore(id, { append: async (key, entries) => void batches.push([key, op === "sizes" ? entries.length : entries]), load: async () => null }, o);
      return batches;
    });
    got.push([op, options, ...(id !== S ? [id] : [S]), await shown(result)]);
  }
  disk.push({ name, dirs, links, git, files, home, got });
  fs.rmSync(root, { recursive: true });
};
const lines = (entries) => entries.map((e) => (typeof e === "string" ? e : JSON.stringify(e))).join("\n") + "\n";
const at = (path, id = S) => `projects/$KEY(${path})/${id}.jsonl`;
const w = "$ROOT/work";
await scene("found", { dirs: [w], links: [[w, "$ROOT/link"]], files: [[at(w), lines(["", "not json", "[1]", "5", "null", `  ${JSON.stringify(u("u1", null, { z: "\u2028" }))} \r`, a("a1", "u1")]), JSON.stringify(u("u2", "a1"))]] }, [
  ["read", { dir: w }], ["read", { dir: "$ROOT/link" }], ["read"], ["read", { dir: "$ROOT" }], ["read", {}, "bad"], ["read", { dir: w }, S2], ["fork", { dir: w, title: "t" }], ["fork", { dir: "$ROOT/link" }], ["fork", { dir: w, upToMessageId: "bad" }], ["fork", {}, "bad"], ["fork", { dir: w }, S2], ["fork", {}, S2], ["fork"],
  ["import", { dir: w }], ["import", { dir: w }, "bad"], ["import", { dir: w }, S2], ["import", { dir: "$ROOT/link" }]
]);
await scene("nothing there", { dirs: [w] }, [["read"], ["read", { dir: w }], ["fork"], ["import"]]);
await scene("the home directory", { home: true, dirs: [w], files: [[at(w), lines(base())]] }, [["read", { dir: w }], ["read"]]);
await scene("empty files", { dirs: [w], files: [["projects/-aaa/" + S + ".jsonl", ""], ["projects/-bbb/" + S + ".jsonl", lines([u("b1", null)])], ["projects/file", "x"], [at(w), ""]] }, [["read"], ["read", { dir: w }], ["fork", { dir: w }], ["import", { dir: w }]]);
await scene("a blank file", { dirs: [w], files: [[at(w), "\n"]] }, [["read", { dir: w }], ["fork", { dir: w }], ["import", { dir: w }]]);
await scene("a byte order mark and a broken byte", { dirs: [w], files: [[at(w), "\ufeff", lines([u("u1", null)]), '{"type":"user","uuid":"u2","parentUuid":"u1","message":{"content":"a', { hex: "ff" }, 'b"}}\n']] }, [["read", { dir: w }], ["fork", { dir: w }], ["import", { dir: w }]]);
await scene("worktrees", {
  dirs: ["$ROOT/w/sub"], git: [["-C", "$ROOT/w", "init", "-q"], ["-C", "$ROOT/w", "-c", "user.name=a", "-c", "user.email=a@example.invalid", "commit", "-q", "--allow-empty", "-m", "x"], ["-C", "$ROOT/w", "worktree", "add", "-q", "$ROOT/w2"]],
  files: [[at("$ROOT/w"), lines([u("u1", null)])], [at("$ROOT/w2"), ""], [at("$ROOT/w", S2), lines([u("u2", null)])], [at("$ROOT/w2", S2), "\n"]]
}, [["read", { dir: "$ROOT/w2" }], ["read", { dir: "$ROOT/w/sub" }], ["import", { dir: "$ROOT/w2" }], ["fork", { dir: "$ROOT/w2" }], ["read", { dir: "$ROOT/w2" }, S2]]);
const long = `$ROOT/${"d".repeat(120)}/${"e".repeat(120)}`;
const other = (n, id = S) => `projects/$KEY201(${long})${n}/${id}.jsonl`;
for (const [name, entries] of Object.entries({
  "its cwd": [u("u1", null, { cwd: long })], "no cwd": [u("u1", null)], "another cwd": [u("u1", null, { cwd: "/zzz" })], "moved here": [u("u1", null, { cwd: "/zzz" }), { type: "relocated", relocatedCwd: long }], "moved away": [u("u1", null, { cwd: long }), { type: "relocated", relocatedCwd: "/z" }],
  "a later cwd": [u("u1", null), u("u2", "u1", { cwd: long })], "a nested cwd": [u("u1", null, { x: { cwd: long } })], "a second cwd": [u("u1", null, { cwd: "/z" }), u("u2", "u1", { cwd: long })], "relocatedCwd elsewhere": [u("u1", null, { cwd: long, relocatedCwd: "/z" })]
})) await scene(`a long path, another hash, ${name}`, { dirs: [long], files: [[other("zz9"), lines(entries)]] }, [["read", { dir: long }], ...(name === "its cwd" ? [["import", { dir: long }]] : [])]);
await scene("a long path, a long first line", { dirs: [long], files: [[other("zz9"), '{"type":"user","uuid":"u1","z":"', { repeat: "x", times: 70000 }, `","cwd":"${long}"}\n`]] }, [["read", { dir: long }]]);
await scene("a long path, known by another session", { dirs: [long], files: [[other("zz9"), lines([u("u1", null)])], [other("zz9", S2), lines([u("q", null, { cwd: long })])]] }, [["read", { dir: long }]]);
await scene("a long path, its own directory", { dirs: [long], files: [[at(long), lines([u("exact", null)])], [other("zz9"), lines([u("u1", null, { cwd: long })])]] }, [["read", { dir: long }]]);
await scene("a long path, its own directory without the session", { dirs: [long], files: [[at(long, S2), lines([u("exact", null)])], [other("zz9"), lines([u("u1", null, { cwd: long })])]] }, [["read", { dir: long }]]);
await scene("a long path, several", { dirs: [long], files: [[other("aa"), lines([u("1", null, { cwd: "/z" })])], [other("bb"), lines([u("2", null, { cwd: long })])]] }, [["read", { dir: long }]]);
const fill = (n) => ['{"type":"user","uuid":"', `f${n}`, '","parentUuid":"u1","message":{"content":"', `f${n}`, '"},"x":"', { repeat: "z", times: 30000 }, '"}\n'];
const named = (key, value) => JSON.stringify({ type: key === "customTitle" ? "custom-title" : "ai-title", [key]: value }) + "\n";
const first = lines([u("u1", null)]);
const quiet = [["title", { dir: w }]];
for (const [name, ...parts] of [
  ["nested", lines([u("u1", null, { toolUseResult: { customTitle: "N" } })])], ["escaped", first, named("customTitle", 'a"b\\ü\n')], ["both", first, named("aiTitle", "AI"), named("customTitle", "C"), named("aiTitle", "AI2")], ["emptied", first, named("customTitle", "C"), named("customTitle", "")],
  ["in the middle", first, ...fill(1), ...fill(2), ...fill(3), named("customTitle", "MID"), ...fill(4), ...fill(5), ...fill(6)], ["at the head", first, named("customTitle", "HEAD"), ...fill(1), ...fill(2), ...fill(3), named("aiTitle", "TAIL")],
  ["a prompt past the head", lines([u("u1", null, { isMeta: true })]), ...fill(1), ...fill(2), ...fill(3), lines([u("u9", "u1")])], ["spaced", first, '{"type": "custom-title", "customTitle": "SP"}\n'], ["counted in bytes", '{"type":"user","uuid":"u1","message":{"content":"', { repeat: "é", times: 33000 }, '"}}\n', named("customTitle", "X")],
  ["cut", first, '{"type":"custom-title","customTitle":"never ends'], ["cut by the head", first, ...fill(1), ...fill(2), '{"type":"custom-title","customTitle":"', { repeat: "t", times: 9000 }, '"}\n', ...fill(3), ...fill(4), ...fill(5)]
]) await scene(`title, ${name}`, { dirs: [w], files: [[at(w), ...parts]] }, name.startsWith("cut by") ? [["read", { dir: w }], ...quiet] : quiet);
const MiB5 = 5 * 1024 * 1024;
const cut = [u("u1", null), a("a1", "u1"), cb("b", {}), sum(), u("u4", "a1")];
for (const extra of [0, 1]) {
  const text = lines(cut);
  await scene(`${extra ? "over" : "at"} five megabytes`, { dirs: [w], files: [[at(w), { repeat: " ", times: MiB5 + extra - text.length - 1 }, "\n", text]] }, [["read", { dir: w }]]);
}
const kept = [u("u1", null), a("a1", "u1"), u("u2", "a1")];
for (const [name, entries, end = "\n"] of [
  ["kept, then not", [...kept, cb("b", M("s", "u2")), sum(), u("u3", "s"), cb("b2", {}), sum("s2", "b2"), u("u4", "u3")]], ["not kept, then kept", [...kept, cb("b", {}), sum(), u("u3", "s"), cb("b2", M("s2", "u3")), sum("s2", "b2"), u("u4", "s2")]], ["kept, but goes on from before", [...kept, cb("b", {}), sum(), cb("b2", G("s", "s2", "s")), sum("s2", "b2"), u("u4", "a1")]],
  ["null", [...kept, cb("b", { preservedMessages: null }), u("u4", "a1")]], ["empty segment", [...kept, cb("b", { preservedSegment: {} }), u("u4", "a1")]], ["no metadata", [...kept, cb("b"), u("u4", "a1")]], ["quoted", [...kept, u("t", "u2", { message: { content: '"subtype":"compact_boundary"' } }), u("u4", "a1")]],
  ["a user's", [...kept, u("t", "u2", { subtype: "compact_boundary" }), u("u4", "a1")]], ["spaced", [...kept, ' {"type": "system", "subtype": "compact_boundary"}', u("u4", "a1")]], ["broken", [...kept, '{"type":"system","subtype":"compact_boundary"', u("u4", "a1")]], ["the last line, unended", [...kept, cb("b", {})], ""], ["the last line", [...kept, cb("b", {})]],
  ["late", [...kept, { type: "system", uuid: "b", z: "q".repeat(210), subtype: "compact_boundary" }, u("u4", "a1")]], ["too late", [...kept, { type: "system", uuid: "b", z: "q".repeat(211), subtype: "compact_boundary" }, u("u4", "a1")]], ["late in bytes", [...kept, { type: "system", uuid: "b", z: "é".repeat(106), subtype: "compact_boundary" }, u("u4", "a1")]]
]) await scene(`big, ${name}`, { dirs: [w], files: [[at(w), { repeat: " ", times: MiB5 }, "\n", lines(entries).slice(0, -1) + end]] }, [["read", { dir: w }], ...(name === "null" ? [["fork", { dir: w, title: "t" }]] : [])]);
await scene("subagents", {
  dirs: [w], files: [[at(w), lines([u("u1", null)])], [`projects/$KEY(${w})/${S}/subagents/agent-x.jsonl`, lines([u("x", null)])], [`projects/$KEY(${w})/${S}/subagents/agent-x.meta.json`, '{"agentType":"q","type":"z"}'], [`projects/$KEY(${w})/${S}/subagents/agent-z.jsonl`, lines([u("z", null)])], [`projects/$KEY(${w})/${S}/subagents/agent-z.meta.json`, "[1"], [`projects/$KEY(${w})/${S}/subagents/w/r/agent-y.jsonl`, lines([u("y", null)])], [`projects/$KEY(${w})/${S}/subagents/notes.txt`, "x"], [`projects/$KEY(${w})/${S}/tool-results/a.jsonl`, "{}\n"]]
}, [["import", { dir: w }], ["import", { dir: w, includeSubagents: false }]]);
await scene("batches", { dirs: [w], files: [[at(w), ...[{ repeat: '{"type":"user"}\n', times: 1100 }]]] }, [undefined, 1000, 0, -1, 1.5].map((batchSize) => ["sizes", { dir: w, batchSize }]));
await scene("batches by size", { dirs: [w], files: [[at(w), ...Array.from({ length: 20 }, (_, i) => [`{"type":"user","uuid":"${i}","x":"`, { repeat: "é", times: 100000 }, '"}\n']).flat()]] }, [["sizes", { dir: w }]]);
await scene("lines", { dirs: [w], files: [[at(w), lines(["bad{", "[1]", "5", "", "  ", ' {"type":"a"} \r', '{"type":"b","x":"\u2028"}', "null"])]] }, [["import", { dir: w }]]);

writeGolden("transcripts", { read, fuzz, fork, titles, keys, disk });
