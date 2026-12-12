// Run from the built target release as root. The Caddyfile can serve unrelated sites.
// Only take over a single-host block whose directives come from a shipped Orquester template.
// stdout is reserved for the backup path that remote-update.sh will restore on rollback.
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { chmodSync, chownSync, linkSync, lstatSync, readFileSync, renameSync, unlinkSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { parseEnv } from "node:util";

const [file, envFile, domain, liveCommit] = process.argv.slice(2);
const templatePath = "deploy/Caddyfile";
const placeholder = "orquester.example.com";

function publicHost() {
  if (domain) return domain;
  // Self-update has no SSH target. Never source the rest of the daemon's environment.
  const origin = parseEnv(readFileSync(envFile, "utf8")).ORQUESTER_PUBLIC_URL;
  return /^https:\/\/([a-z0-9.-]+)(?::443)?\/?$/i.exec(origin)?.[1];
}

// Match the template's outer braces at column zero. Leave aliases, snippets and ambiguous
// matches for the operator. Indented closing braces belong to the nested header blocks.
function site(text, host) {
  const pattern = new RegExp(`^${host.replaceAll(".", "\\.")}[ \\t]+\\{[ \\t]*\\r?\\n([\\s\\S]*?)^\\}[ \\t]*$`, "gmi");
  const matches = [...text.matchAll(pattern)];
  if (matches.length !== 1) return;
  const [match] = matches;
  const before = text.slice(0, match.index).replace(/#.*$/gm, "").trimEnd();
  if (before.endsWith(",")) return;
  const body = match[1];
  const start = match.index + match[0].indexOf("\n") + 1;
  const directives = body.split("\n").map(line => line.trim()).filter(line => line && !line.startsWith("#")).join("\n");
  return { start, body, directives };
}

function knownTemplate(current) {
  // A host can lag by several releases, including when both the live and target release
  // already contain the fix. Only consult history when the effective directives differ.
  const git = (...args) => execFileSync("git", args, { encoding: "utf8", stdio: "pipe" });
  const commits = git("log", "--format=%H", "--diff-filter=AM", "HEAD", liveCommit, "--", templatePath);
  for (const sha of commits.trim().split("\n").filter(Boolean)) {
    const prior = site(git("show", `${sha}:${templatePath}`), placeholder);
    if (prior?.directives === current) return true;
  }
  return false;
}

function install(original, updated, stat) {
  // Validate alongside the real file so relative imports resolve in the same directory.
  const tmp = join(dirname(file), `.orq-${randomUUID()}`);
  const backup = `${tmp}.bak`;
  writeFileSync(tmp, updated, { flag: "wx", mode: 0o600 });
  try {
    chownSync(tmp, stat.uid, stat.gid);
    chmodSync(tmp, stat.mode & 0o777);
    execFileSync("caddy", ["validate", "--config", tmp, "--adapter", "caddyfile"], { stdio: "pipe" });
    if (lstatSync(file).ino !== stat.ino || readFileSync(file, "utf8") !== original) {
      console.error("[caddy] Caddyfile changed during validation. No changes applied.");
      throw new Error("Concurrent edit");
    }
    linkSync(file, backup);
    renameSync(tmp, file);
  } catch (error) {
    unlinkSync(tmp);
    throw error;
  }
  try {
    execFileSync("systemctl", ["reload", "caddy"], { stdio: "pipe" });
  } catch (error) {
    renameSync(backup, file);
    throw error;
  }
  console.log(backup);
}

function main() {
  const stat = lstatSync(file, { throwIfNoEntry: false });
  if (!stat) return;
  const host = publicHost();
  if (!stat.isFile() || !host || !/^[a-z0-9.-]+$/i.test(host))
    return console.warn("[caddy] WARNING: no regular Caddyfile or public domain. Check the proxy manually.");

  const original = readFileSync(file, "utf8");
  const block = site(original, host);
  const target = site(readFileSync(templatePath, "utf8"), placeholder);
  if (!target) throw new Error("Missing template site");
  if (block?.directives === target.directives) return;
  if (!block || !knownTemplate(block.directives)) {
    console.warn("[caddy] WARNING: custom or missing Orquester site. Left unchanged. Review deploy/Caddyfile manually.");
    return;
  }
  const updated = original.slice(0, block.start) + target.body + original.slice(block.start + block.body.length);
  install(original, updated, stat);
}

try {
  main();
} catch (error) {
  // Caddy's diagnostics can include private configuration values.
  console.error(`[caddy] ERROR: ${error.path ?? "configuration update"} failed. Check the Caddyfile and Caddy service logs.`);
  process.exitCode = 1;
}
