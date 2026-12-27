// Writes corpus.json: real YAML from the daemon's own generators, MIT packages in node_modules and an MIT skills repo.
// node --import tsx collect.mjs [skills repo]   (from apps/daemon, so that tsx resolves)
import { readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { basename, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = fileURLToPath(new URL(".", import.meta.url));
const repo = join(here, "../../../../../..");
const src = (p) => import(pathToFileURL(join(repo, "apps/daemon/src", p)).href);
const seen = new Set();
const corpus = [];
const add = (name, text) => {
  const h = createHash("md5").update(text).digest("hex");
  if (seen.has(h) || !text.isWellFormed()) return;
  seen.add(h);
  corpus.push({ name, src: text });
};

const wf = await src("boxes/github/workflow-template.ts");
add("daemon/blacksmith-workflow", wf.blacksmithWorkflowTemplate());
// The first jobs of it; the rest is the same shapes again.
add("daemon/blacksmith-device-cache", wf.blacksmithDeviceCacheWorkflowTemplate().slice(0, 16000).replace(/[^\n]*$/, ""));
const { buildBootstrap } = await src("boxes/bootstrap/bootstrap.ts");
const boot = buildBootstrap({
  boxId: "box-0123456789ab", daemonUrl: "https://orq.example.com:8443/base/", bootstrapToken: "obt_test-TOKEN.value_0123456789abcdef",
  tailscaleAuthKey: null, container: false
});
// The base64 payloads are cut: their length adds nothing.
add("daemon/cloud-init", boot.cloudInit.replace(/[A-Za-z0-9+/=]{2000,}/g, (m) => m.slice(0, 1200)));
const mykg = await src("knowledge/linking/mykg-config.ts");
add("daemon/mykg-config", mykg.renderMykgConfig({ concurrency: 4, model: "sonnet" }));
add("repo/pnpm-workspace", readFileSync(join(repo, "pnpm-workspace.yaml"), "utf8"));
add("repo/pnpm-lock-head", readFileSync(join(repo, "pnpm-lock.yaml"), "utf8").split("\n").slice(0, 160).join("\n") + "\n");

function* walk(dir, depth = 0) {
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    const p = join(dir, e.name);
    if (e.isDirectory() && e.name !== ".git" && depth < 12) yield* walk(p, depth + 1);
    else if (e.isFile()) yield p;
  }
}
let budget = 60_000;
for (const pkg of readdirSync(join(repo, "node_modules/.pnpm")).sort()) {
  const at = join(repo, "node_modules/.pnpm", pkg, "node_modules", pkg.replace(/@[^@]*$/, "").replace("+", "/"));
  let files;
  try { files = [...walk(at)]; } catch { continue; }
  for (const f of files.sort()) {
    if (!/\.ya?ml$/.test(f)) continue;
    const size = statSync(f).size;
    if (size > 5000 || size > budget) continue;
    const before = corpus.length;
    add(`${pkg}/${basename(f)}`, readFileSync(f, "utf8"));
    if (corpus.length > before) budget -= size;
  }
}
const skills = process.argv[2];
if (skills) {
  for (const f of [...walk(skills)].sort()) {
    const text = f.endsWith(".md") ? /^---\r?\n([\s\S]*?)^---\s*$/m.exec(readFileSync(f, "utf8")) : null;
    if (text && text.index === 0) add(`skills/${f.slice(skills.length + 1)}`, text[1]);
  }
}
writeFileSync(join(here, "corpus.json"), JSON.stringify(corpus, null, 1) + "\n");
console.log(corpus.length, "documents");
