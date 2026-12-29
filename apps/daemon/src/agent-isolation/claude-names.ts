/**
 * Agent isolation — what Claude Code calls the skills, commands, plugins and
 * project MCP servers it finds on disk. A profile chat passes the
 * SDK `skills` allow-list, which hides every skill or command NOT on it from
 * the model, so the launcher must name everything a profile chat is meant to
 * keep: the profile's plugins' entries and the project's own `.claude/`
 * skills and commands. And it runs with `strictMcpConfig`, which drops the
 * project's `.mcp.json` and every plugin's MCP servers, so those are read here
 * and passed back explicitly.
 *
 * Rules observed on Claude Code 2.1.285 with no model call (SDK
 * `getContextUsage()` / `supportedCommands()` / `mcpServerStatus()`), the
 * skill names re-checked on 2.1.307 against the `skills` allow-list itself:
 * - A skill folder's name — what the allow-list matches — is its DIRECTORY
 *   name; its frontmatter `name` is only what `getContextUsage()` and
 *   `supportedCommands()` display (an allow-list naming it hides the skill).
 *   A plugin's skills follow {@link claudePluginSkillName}, under the
 *   plugin's name ({@link claudePluginNameOf}).
 * - A command is its file stem, subdirectories joined by `:` (`git/x.md` →
 *   `git:x`); a plugin's is `<plugin>:<that>`.
 * - A plugin's `plugin.json` `skills` paths ADD to `skills/`; its `commands`
 *   paths REPLACE `commands/` (a file path is one command named by its stem).
 * - Project skills and commands come from `.claude/` of the cwd and every
 *   ancestor below the user's home (the home itself is the user scope), up to
 *   the root of the cwd's git checkout (2.1.354). For a linked worktree whose
 *   root has no `.claude/skills`, the main checkout's is read as well; the same
 *   goes for `.claude/commands`, each on its own.
 * - Project `.mcp.json` files are read from the cwd up to `/` (the home
 *   included); the nearest definition of a name wins. In an SDK session they
 *   load without an approval prompt, minus `disabledMcpjsonServers`.
 *
 * Where the files are read: this machine by default. A box project's files live in its box (the
 * host directory is an empty stub), so the project walks — {@link claudeProjectEntryNames},
 * {@link claudeProjectMcpServers}, and {@link readJsonObject} of a project file — take the box's
 * `ProjectFs` (`boxes/remote/fs/project-fs.ts`, host paths in, mapped to box paths) for those.
 *
 * No dynamic `import()`: the agent host imports this module.
 */

import { basename, dirname, isAbsolute, join, resolve, sep } from "node:path";
import { isRecord } from "@orquester/config/json";
import { parseMarkdownDocument } from "../agent-profile/infra/frontmatter.ts";
import { HostProjectFs, type ProjectFs, type ProjectFsDirEntry } from "../boxes/remote/fs/project-fs.ts";
import { isInside } from "../path-probes.ts";

type Doc = Record<string, unknown>;

/** The reads this module makes, against HOST paths: this machine's files, or a box project's. */
export type ClaudeNamesFs = Pick<ProjectFs, "stat" | "readdir" | "read"> & {
  /**
   * The host path of what a file in the host directory `dir` calls `path` (absolute, or relative
   * to `dir`), null when it is outside the box's mapping. Absent: the names are host paths.
   */
  resolvePointer?(dir: string, path: string): string | null;
};

const HOST_FS: ClaudeNamesFs = new HostProjectFs();

/** Directory entries, sorted; `[]` when missing or not a directory. */
async function entries(dir: string, fs: ClaudeNamesFs): Promise<ProjectFsDirEntry[]> {
  try {
    return (await fs.readdir(dir)).sort((a, b) => a.name.localeCompare(b.name));
  } catch {
    return [];
  }
}

/** What `path` is, symlinks followed; null when nothing (readable) is there. */
async function kindOf(path: string, fs: ClaudeNamesFs): Promise<string | null> {
  return fs.stat(path).then(
    (st) => st?.kind ?? null,
    () => null
  );
}

async function isDir(path: string, fs: ClaudeNamesFs): Promise<boolean> {
  return (await kindOf(path, fs)) === "dir";
}

async function isFile(path: string, fs: ClaudeNamesFs): Promise<boolean> {
  return (await kindOf(path, fs)) === "file";
}

/**
 * The most bytes read from one file here. These are config files (`.mcp.json`, `SKILL.md`,
 * `~/.claude.json`), far below it; a larger one is treated as unreadable.
 */
const MAX_CLAUDE_FILE_BYTES = 64 * 1024 * 1024;

async function readText(file: string, fs: ClaudeNamesFs): Promise<string> {
  const bytes = await fs.read(file, { length: MAX_CLAUDE_FILE_BYTES + 1 });
  if (bytes.length > MAX_CLAUDE_FILE_BYTES) throw new Error(`${file} is larger than ${MAX_CLAUDE_FILE_BYTES} bytes`);
  return bytes.toString("utf8");
}

/** The `name` of a markdown file's frontmatter, when it is a non-empty string. */
async function frontmatterName(file: string, fs: ClaudeNamesFs): Promise<string | undefined> {
  try {
    const { frontmatter } = parseMarkdownDocument(await readText(file, fs));
    const name = frontmatter.name;
    return typeof name === "string" && name.trim().length > 0 ? name.trim() : undefined;
  } catch {
    return undefined;
  }
}

/** A JSON object file, or `null` when it is missing, unreadable or not an object. */
export async function readJsonObject(file: string, fs: ClaudeNamesFs = HOST_FS): Promise<Doc | null> {
  try {
    const value: unknown = JSON.parse(await readText(file, fs));
    return isRecord(value) ? value : null;
  } catch {
    return null;
  }
}

/**
 * Claude Code refuses to load a plugin whose name is empty or holds `@`, `:`, whitespace, a path
 * separator or an invisible/control character (its manifest validation). Dots are fine:
 * `my.plugin:skill` loads and dispatches as written.
 */
export function isValidClaudePluginName(name: string): boolean {
  return name.length > 0 && !/[@:\s/\\\p{Cc}\p{Cf}]/u.test(name);
}

/**
 * The name Claude Code loads a plugin under: its manifest's `name`, else `fallback` — the
 * directory's name for a plugin loaded by path (a profile's copy, `plugins/<itemId>`), the
 * registry id's plugin part for an installed one. `null` when that name is one the CLI refuses
 * ({@link isValidClaudePluginName}): the plugin does not load, so it names nothing.
 */
export function claudePluginNameOf(manifest: Doc | null | undefined, fallback: string): string | null {
  const declared = manifest?.name;
  const name = typeof declared === "string" ? declared : fallback;
  return isValidClaudePluginName(name) ? name : null;
}

/**
 * A plugin skill's name as Claude Code's loader gives it (2.1.278 and 2.1.307 alike), the one the
 * `skills` allow-list matches and `/name` dispatches: `<plugin>:<entry>`, where `entry` is
 * - a skill FOLDER's directory name — its frontmatter `name` is display only; or
 * - for a skill root that is itself one `SKILL.md` (a declared path, the plugin root), its
 *   frontmatter `name` (`declaredName`) minus a `<plugin>:` prefix, else its directory name;
 *
 * every character outside `[a-zA-Z0-9_-]` replaced by `-`. The plugin name is kept as written.
 */
export function claudePluginSkillName(pluginName: string, directoryName: string, declaredName?: string): string {
  const declared = declaredName?.trim() ?? "";
  const unprefixed = declared.startsWith(`${pluginName}:`) ? declared.slice(pluginName.length + 1) : declared;
  return `${pluginName}:${(unprefixed || directoryName).replace(/[^a-zA-Z0-9_-]/g, "-")}`;
}

/** The skill folders directly under `root` (symlinked directories followed), by directory name. */
export async function claudeSkillNamesIn(root: string, fs: ClaudeNamesFs = HOST_FS): Promise<string[]> {
  const names: string[] = [];
  for (const dirent of await entries(root, fs)) {
    if (dirent.name.startsWith(".")) continue;
    if (await isFile(join(root, dirent.name, "SKILL.md"), fs)) names.push(dirent.name);
  }
  return names;
}

/** Every `*.md` under `root`, at any depth (symlinks followed), as Claude names the command. */
export async function claudeCommandNamesIn(root: string, depthLimit = 8, fs: ClaudeNamesFs = HOST_FS): Promise<string[]> {
  const names: string[] = [];
  const visit = async (dir: string, prefix: string[], depth: number): Promise<void> => {
    for (const dirent of await entries(dir, fs)) {
      if (dirent.name.startsWith(".")) continue;
      const path = join(dir, dirent.name);
      if (await isDir(path, fs)) {
        if (depth < depthLimit) await visit(path, [...prefix, dirent.name], depth + 1);
        continue;
      }
      if (dirent.name.endsWith(".md") && dirent.name.length > ".md".length && (await isFile(path, fs))) {
        names.push([...prefix, dirent.name.slice(0, -".md".length)].join(":"));
      }
    }
  };
  await visit(root, [], 0);
  return names;
}

/** `string | string[]` manifest paths, relative to `root` and kept inside it. */
function manifestPaths(root: string, value: unknown): string[] {
  const list = typeof value === "string" ? [value] : Array.isArray(value) ? value.filter((v): v is string => typeof v === "string") : [];
  const out: string[] = [];
  for (const entry of list) {
    if (isAbsolute(entry)) continue;
    const path = resolve(root, entry);
    if (isInside(root, path)) out.push(path);
  }
  return out;
}

/** A plugin's `.claude-plugin/plugin.json` (`{}` when missing or unreadable). */
export async function readClaudePluginManifest(root: string): Promise<Doc> {
  return (await readJsonObject(join(root, ".claude-plugin", "plugin.json"))) ?? {};
}

/**
 * Every skill and command id of the plugin at `root` (`<plugin>:<entry>`), in
 * the order Claude lists them: commands, then skills. What the `skills`
 * allow-list must carry for the plugin to keep them.
 */
export async function claudePluginEntryIds(root: string, pluginName: string, manifest?: Doc): Promise<string[]> {
  const plugin = manifest ?? (await readClaudePluginManifest(root));
  const commandNames: string[] = [];
  const commandPaths = manifestPaths(root, plugin.commands);
  if (commandPaths.length === 0 && plugin.commands === undefined) commandPaths.push(join(root, "commands"));
  for (const path of commandPaths) {
    if (await isDir(path, HOST_FS)) {
      commandNames.push(...(await claudeCommandNamesIn(path)));
    } else if (path.endsWith(".md") && (await isFile(path, HOST_FS))) {
      commandNames.push(path.slice(path.lastIndexOf(sep) + 1, -".md".length));
    }
  }
  if (isRecord(plugin.commands)) {
    // The object form names its commands itself.
    commandNames.push(...Object.keys(plugin.commands));
  }
  const skillIds: string[] = [];
  const declared = manifestPaths(root, plugin.skills);
  const defaultDir = join(root, "skills");
  const skillRoots = [
    ...((await isDir(defaultDir, HOST_FS)) ? [defaultDir] : []),
    ...declared,
    // A plugin that is itself one skill and declares none (as `skills.ts` lists it).
    ...(plugin.skills === undefined && !(await isDir(defaultDir, HOST_FS)) ? [root] : [])
  ];
  for (const path of skillRoots) {
    const file = join(path, "SKILL.md");
    if (await isFile(file, HOST_FS)) {
      const directoryName = path.slice(path.lastIndexOf(sep) + 1);
      skillIds.push(claudePluginSkillName(pluginName, directoryName, await frontmatterName(file, HOST_FS)));
    } else {
      for (const folder of await claudeSkillNamesIn(path)) skillIds.push(claudePluginSkillName(pluginName, folder));
    }
  }
  return unique([...commandNames.map((name) => `${pluginName}:${name}`), ...skillIds]);
}

/**
 * `cwd` and each ancestor, nearest first, up to the root of its git checkout and always
 * stopping BELOW `home` (whose `.claude` is the user scope).
 */
async function claudeProjectDirs(cwd: string, home: string, fs: ClaudeNamesFs): Promise<string[]> {
  const dirs: string[] = [];
  const stop = resolve(home);
  for (let dir = resolve(cwd); dir !== stop; dir = dirname(dir)) {
    dirs.push(dir);
    if (dirname(dir) === dir || (await kindOf(join(dir, ".git"), fs)) !== null) break;
  }
  return dirs;
}

/** A small file's trimmed text; `""` when it does not read. */
async function trimmedText(file: string, fs: ClaudeNamesFs): Promise<string> {
  return (await readText(file, fs).catch(() => "")).trim();
}

/** Whether both paths lead to one existing file: by identity, by name where the box tells none. */
async function isSameFile(a: string, b: string, fs: ClaudeNamesFs): Promise<boolean> {
  const [one, other] = await Promise.all([a, b].map((path) => fs.stat(path).catch(() => null)));
  if (!one || !other) return false;
  return one.identity !== null && other.identity !== null ? one.identity === other.identity : a === b;
}

// Adapted from T3 Code (MIT): apps/server/src/provider/Drivers/ClaudeSkills.ts
/**
 * The main checkout of the git checkout at `root`: `root` itself, unless it is a linked worktree
 * (a `.git` FILE pointing at `<common>/worktrees/<name>`, whose `gitdir` backlink comes back to it).
 * `fs`: where the checkout is (a box project's box).
 */
export async function claudeMainCheckout(root: string, fs: ClaudeNamesFs = HOST_FS): Promise<string> {
  const pointed = (dir: string, path: string): string | null => (fs.resolvePointer ? fs.resolvePointer(dir, path) : resolve(dir, path));
  const gitFile = await trimmedText(join(root, ".git"), fs);
  if (!gitFile.startsWith("gitdir:")) return root;
  const gitDirectory = pointed(root, gitFile.slice("gitdir:".length).trim());
  if (gitDirectory === null) return root;
  const commonFile = await trimmedText(join(gitDirectory, "commondir"), fs);
  const worktreeFile = await trimmedText(join(gitDirectory, "gitdir"), fs);
  if (!commonFile || !worktreeFile) return root;
  const commonDirectory = pointed(gitDirectory, commonFile);
  const backlink = pointed(gitDirectory, worktreeFile);
  if (commonDirectory === null || backlink === null) return root;
  if (dirname(gitDirectory) !== join(commonDirectory, "worktrees") || !(await isSameFile(backlink, join(root, ".git"), fs))) return root;
  return basename(commonDirectory) === ".git" ? dirname(commonDirectory) : commonDirectory;
}

/**
 * The `.claude/<kind>` directories a session in `cwd` loads as project scope, nearest first: those
 * of its {@link claudeProjectDirs}, then the main checkout's when the cwd's checkout is a linked
 * worktree whose root has none.
 */
export async function claudeProjectEntryDirs(
  cwd: string,
  home: string,
  kind: "skills" | "commands",
  fs: ClaudeNamesFs = HOST_FS
): Promise<string[]> {
  const dirs = await claudeProjectDirs(cwd, home, fs);
  const root = dirs.at(-1);
  if (root !== undefined && !(await isDir(join(root, ".claude", kind), fs))) {
    const main = await claudeMainCheckout(root, fs);
    if (main !== root) dirs.push(main);
  }
  return dirs.map((dir) => join(dir, ".claude", kind));
}

/**
 * The project's own skill and command names, as Claude would list them for
 * a session in `cwd`: those of its {@link claudeProjectEntryDirs}.
 * `fs`: where the project's files are (a box project's box).
 */
export async function claudeProjectEntryNames(cwd: string, home: string, fs: ClaudeNamesFs = HOST_FS): Promise<string[]> {
  const names: string[] = [];
  for (const dir of await claudeProjectEntryDirs(cwd, home, "commands", fs)) {
    names.push(...(await claudeCommandNamesIn(dir, undefined, fs)));
  }
  for (const dir of await claudeProjectEntryDirs(cwd, home, "skills", fs)) {
    names.push(...(await claudeSkillNamesIn(dir, fs)));
  }
  return unique(names);
}

/**
 * The servers of every `.mcp.json` from `cwd` up to `/`, the nearest
 * definition of a name winning — what a Global chat loads as project scope.
 * `fs`: where the project's files are (a box project's box).
 */
export async function claudeProjectMcpServers(cwd: string, fs: ClaudeNamesFs = HOST_FS): Promise<Record<string, Doc>> {
  const found: Record<string, Doc> = {};
  for (let dir = resolve(cwd); ; dir = dirname(dir)) {
    const servers = mcpServersOf(await readJsonObject(join(dir, ".mcp.json"), fs));
    for (const [name, def] of Object.entries(servers)) {
      if (!Object.hasOwn(found, name)) found[name] = def;
    }
    if (dirname(dir) === dir) break;
  }
  return found;
}

/** `{ mcpServers: { … } }` (or a bare map) → its object-valued entries. */
export function mcpServersOf(doc: Doc | null): Record<string, Doc> {
  if (doc === null) return {};
  const map = isRecord(doc.mcpServers) ? doc.mcpServers : doc;
  const out: Record<string, Doc> = {};
  for (const [name, def] of Object.entries(map)) {
    if (isRecord(def)) out[name] = def;
  }
  return out;
}

/** `installed_plugins.json`'s plugin ids (`name@marketplace`) under a Claude config dir. */
export async function claudeInstalledPluginIds(configDir: string): Promise<string[]> {
  const doc = await readJsonObject(join(configDir, "plugins", "installed_plugins.json"));
  if (doc === null) return [];
  const plugins = isRecord(doc.plugins) ? doc.plugins : doc;
  return Object.keys(plugins).filter((id) => id.includes("@"));
}

function unique(values: string[]): string[] {
  return [...new Set(values)];
}
