// Projects and files both sides start from: byte for byte the same, with fixed commit dates and mtimes.
import { execFileSync } from "node:child_process";
import { chmodSync, mkdirSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

const WHEN = new Date("2024-05-06T07:08:09Z");

/** Writes `files` (path → text, Buffer or `{ link }` / `{ text, mode }`) below `dir`, all with one mtime. */
export function writeFiles(dir, files) {
  for (const [name, value] of Object.entries(files)) {
    const path = join(dir, name);
    mkdirSync(dirname(path), { recursive: true });
    const spec = typeof value === "string" || Buffer.isBuffer(value) ? { text: value } : value;
    if (spec.link !== undefined) { symlinkSync(spec.link, path); continue; }
    writeFileSync(path, spec.text);
    if (spec.mode) chmodSync(path, spec.mode);
    utimesSync(path, WHEN, WHEN);
  }
}

export function git(d, cwd, ...args) {
  const env = {
    HOME: d.world.home, PATH: d.world.bin, GIT_CONFIG_NOSYSTEM: "1", GIT_TERMINAL_PROMPT: "0", LANG: "C.UTF-8", TZ: "UTC",
    GIT_AUTHOR_DATE: "2024-05-06T07:08:09Z", GIT_COMMITTER_DATE: "2024-05-06T07:08:09Z"
  };
  return execFileSync(join(d.world.bin, "git"), args, { cwd, env, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });
}

export const PROJECT_FILES = {
  "README.md": "# Demo\n\nA project with a needle in it.\n",
  "src/main.ts": "export function main(): string {\n  return \"needle\";\n}\n",
  "src/útil ñ.txt": "acentos: áéíóú ñ 漢字 🙂\nNEEDLE again\n",
  "src/deep/a/b/c.txt": "deep\n",
  "run.sh": { text: "#!/bin/sh\necho hi\n", mode: 0o755 },
  "data.bin": Buffer.from(Array.from({ length: 512 }, (_, i) => i % 256)),
  ".gitignore": "ignored/\n*.log\n",
  "ignored/secret.txt": "needle in an ignored file\n",
  "debug.log": "needle in a log\n"
};

/** `<workspaces>/<workspace>/<project>` with files and, unless `repo: false`, two commits on main. */
export function seedProject(d, { workspace = "acme", project = "demo", files = PROJECT_FILES, repo = true } = {}) {
  const dir = join(d.workspaces, workspace, project);
  writeFiles(dir, files);
  if (repo) {
    git(d, dir, "init", "-q");
    git(d, dir, "add", ".");
    git(d, dir, "commit", "-q", "-m", "first commit");
    writeFiles(dir, { "README.md": "# Demo\n\nA project with a needle in it.\n\nSecond line.\n" });
    git(d, dir, "commit", "-q", "-am", "second commit\n\nWith a body.");
  }
  return dir;
}

export const q = (value) => encodeURIComponent(value);
