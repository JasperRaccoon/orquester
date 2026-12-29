/**
 * Claude's plugin bookkeeping, read-only: `plugins/installed_plugins.json`
 * (v2), `plugins/known_marketplaces.json`, each plugin's manifest and what it
 * ships. Installing, uninstalling and marketplace changes go through the
 * `claude plugin` CLI (the adapter), never through these files.
 */

import { readdir, readFile, rm, writeFile } from "node:fs/promises";
import { join, normalize, resolve } from "node:path";
import type { MarketplaceSource, ProfileItem } from "@orquester/api";
import { isRecord } from "@orquester/config/json";
import type { PluginFetchSource, PluginSourceLocation } from "../types.ts";
import { readTextIfExists } from "../../infra/index.ts";
import { exists, isInside } from "../../../path-probes.ts";
import { parseJsonText } from "./settings.ts";

/** One user-scope record of `installed_plugins.json`. */
export interface InstalledPlugin {
  /** `name@marketplace`. */
  id: string;
  name: string;
  marketplace: string;
  installPath: string;
  version?: string;
}

/**
 * The user-scope plugins of an `installed_plugins.json` text (global only —
 * project/local records are another scope). Throws an `Error` when the file
 * does not parse or is not the v2 shape.
 */
export function parseInstalledPlugins(text: string): InstalledPlugin[] {
  const doc = parseJsonText(text);
  if (!isRecord(doc) || !isRecord(doc.plugins)) {
    throw new Error('expected {"version": 2, "plugins": {…}}');
  }
  const out: InstalledPlugin[] = [];
  for (const [id, records] of Object.entries(doc.plugins)) {
    if (!Array.isArray(records)) continue;
    const record = records.find((r) => isRecord(r) && r.scope === "user" && typeof r.installPath === "string");
    if (!isRecord(record)) continue;
    const at = id.lastIndexOf("@");
    out.push({
      id,
      name: at > 0 ? id.slice(0, at) : id,
      marketplace: at > 0 ? id.slice(at + 1) : "",
      installPath: record.installPath as string,
      ...(typeof record.version === "string" ? { version: record.version } : {})
    });
  }
  return out.sort((a, b) => a.id.localeCompare(b.id));
}

/** One `known_marketplaces.json` entry. */
export interface KnownMarketplace {
  name: string;
  /** Claude's own source object (`{source: "github", repo}`, …). */
  source: Record<string, unknown>;
  installLocation?: string;
}

/** Throws an `Error` when the text does not parse or is not an object. */
export function parseKnownMarketplaces(text: string): KnownMarketplace[] {
  const doc = parseJsonText(text);
  if (!isRecord(doc)) {
    throw new Error("the top level is not a JSON object");
  }
  const out: KnownMarketplace[] = [];
  for (const [name, entry] of Object.entries(doc)) {
    if (!isRecord(entry)) continue;
    out.push({
      name,
      source: isRecord(entry.source) ? entry.source : {},
      ...(typeof entry.installLocation === "string" ? { installLocation: entry.installLocation } : {})
    });
  }
  return out.sort((a, b) => a.name.localeCompare(b.name));
}

/** Claude's marketplace source object as the wire's `MarketplaceSource`. */
export function toMarketplaceSource(source: Record<string, unknown>): MarketplaceSource {
  const ref = typeof source.ref === "string" ? { ref: source.ref } : {};
  switch (source.source) {
    case "github":
      return { type: "github", repo: String(source.repo ?? ""), ...ref };
    case "directory":
    case "file":
      return { type: "path", path: String(source.path ?? "") };
    default:
      // "git" and "url" (a hosted marketplace.json) both name a URL.
      return { type: "git", url: String(source.url ?? ""), ...ref };
  }
}

/**
 * The source argument `claude plugin marketplace add` parses (2.1.280):
 * `owner/repo[#ref]`, a git URL `[#ref]`, or an absolute path.
 */
export function marketplaceSourceArg(source: MarketplaceSource): string {
  switch (source.type) {
    case "github":
      return source.ref ? `${source.repo}#${source.ref}` : source.repo;
    case "git":
      return source.ref ? `${source.url}#${source.ref}` : source.url;
    case "path":
      return source.path;
  }
}

/** A marketplace's catalogue: `<installLocation>/.claude-plugin/marketplace.json` `plugins[]`. */
export async function readMarketplaceCatalog(
  installLocation: string
): Promise<{ name: string; description?: string; version?: string }[]> {
  const text = await readFile(join(installLocation, ".claude-plugin", "marketplace.json"), "utf8");
  const doc: unknown = JSON.parse(text);
  if (!isRecord(doc) || !Array.isArray(doc.plugins)) {
    throw new Error("marketplace.json has no plugins list");
  }
  const out: { name: string; description?: string; version?: string }[] = [];
  for (const entry of doc.plugins) {
    if (!isRecord(entry) || typeof entry.name !== "string") continue;
    out.push({
      name: entry.name,
      ...(typeof entry.description === "string" ? { description: entry.description } : {}),
      ...(typeof entry.version === "string" ? { version: entry.version } : {})
    });
  }
  return out;
}

/** `<installPath>/.claude-plugin/plugin.json`; `null` when missing or unreadable. */
export async function readPluginManifest(installPath: string): Promise<Record<string, unknown> | null> {
  try {
    const text = await readTextIfExists(join(installPath, ".claude-plugin", "plugin.json"));
    if (text === null) return null;
    const doc: unknown = JSON.parse(text);
    return isRecord(doc) ? doc : null;
  } catch {
    return null;
  }
}

/**
 * The MCP servers a plugin ships: `<installPath>/.mcp.json` (either
 * `{mcpServers: {…}}` or the servers map itself) plus an inline
 * `mcpServers` object in the manifest. Unreadable files contribute nothing.
 */
export async function readPluginMcpServers(
  installPath: string,
  manifest: Record<string, unknown> | null
): Promise<Record<string, Record<string, unknown>>> {
  const servers: Record<string, Record<string, unknown>> = {};
  const add = (map: unknown): void => {
    if (!isRecord(map)) return;
    for (const [name, def] of Object.entries(map)) {
      if (isRecord(def) && (typeof def.command === "string" || typeof def.url === "string")) {
        servers[name] = def;
      }
    }
  };
  try {
    const text = await readTextIfExists(join(installPath, ".mcp.json"));
    if (text !== null) {
      const doc: unknown = JSON.parse(text);
      add(isRecord(doc) && isRecord(doc.mcpServers) ? doc.mcpServers : doc);
    }
  } catch {
    // A plugin's broken file is the plugin's problem; nothing to list.
  }
  add(manifest?.mcpServers);
  return servers;
}

async function countMarkdown(dir: string): Promise<number> {
  try {
    return (await readdir(dir)).filter((name) => name.endsWith(".md")).length;
  } catch {
    return 0;
  }
}

async function countHookHandlers(installPath: string): Promise<number> {
  try {
    const text = await readTextIfExists(join(installPath, "hooks", "hooks.json"));
    if (text === null) return 0;
    const doc: unknown = JSON.parse(text);
    const hooks = isRecord(doc) && isRecord(doc.hooks) ? doc.hooks : null;
    if (hooks === null) return 0;
    let count = 0;
    for (const groups of Object.values(hooks)) {
      if (!Array.isArray(groups)) continue;
      for (const group of groups) {
        if (isRecord(group) && Array.isArray(group.hooks)) count += group.hooks.length;
      }
    }
    return count;
  } catch {
    return 0;
  }
}

export type PluginProvides = Partial<Record<"skills" | "commands" | "hooks" | "mcpServers" | "agents", number>>;

/**
 * What a plugin ships: the skill, command and MCP counts the caller already
 * scanned, plus its agents and hook handlers counted from its directory. Zero
 * counts are left out.
 */
export async function pluginProvides(
  installPath: string,
  scanned: { skills: number; commands: number; mcpServers: number }
): Promise<PluginProvides> {
  const counts: PluginProvides = {
    ...scanned,
    agents: await countMarkdown(join(installPath, "agents")),
    hooks: await countHookHandlers(installPath)
  };
  for (const key of Object.keys(counts) as (keyof PluginProvides)[]) {
    if (!counts[key]) delete counts[key];
  }
  return counts;
}

/** `superpowers@claude-plugins-official` → `superpowers` (Claude lists plugins by id). */
export function pluginName(item: ProfileItem): string {
  const marketplace = item.meta?.marketplace;
  return marketplace && item.name.endsWith(`@${marketplace}`) ? item.name.slice(0, -marketplace.length - 1) : item.name;
}

/** The `plugin.json` fields of a catalogue entry that change what the plugin does. */
const ENTRY_FIELDS = ["commands", "agents", "skills", "hooks", "mcpServers", "lspServers", "outputStyles", "workflows", "userConfig", "channels"];

const listOf = (value: unknown): unknown[] => (value === undefined ? [] : Array.isArray(value) ? value : [value]);
const pathsOf = (value: unknown): string[] => listOf(value).filter((path) => typeof path === "string");

/**
 * Whether only the skills a catalogue entry lists load, and not the plugin's other `skills/`: so it is
 * for a plugin that is the marketplace's root, whose `skills/` several entries share.
 */
function listsItsSkills(entry: Record<string, unknown>): boolean {
  const skills = pathsOf(entry.skills).map((path) => normalize(`${path}/`));
  const isRoot = typeof entry.source === "string" && entry.source.split(/[\\/]/).every((part) => part === "" || part === ".");
  return isRoot && skills.length > 0 && !skills.includes("./") && !skills.includes("skills/");
}

/** {@link ENTRY_FIELDS} of a catalogue entry with its `strict` and {@link listsItsSkills}; undefined when it declares none. */
function entryManifest(entry: Record<string, unknown>): Record<string, unknown> | undefined {
  const declared = ENTRY_FIELDS.filter((field) => entry[field] !== undefined && entry[field] !== null);
  if (declared.length === 0) return undefined;
  return {
    ...Object.fromEntries(declared.map((field) => [field, entry[field]])),
    ...(typeof entry.strict === "boolean" ? { strict: entry.strict } : {}),
    ...(listsItsSkills(entry) ? { onlyListedSkills: true } : {})
  };
}

/** What Claude loads for a path field its manifest leaves out, as that field would name it (`skills/` is always scanned). */
async function defaultPaths(dir: string, field: string): Promise<string[]> {
  const folder = field === "outputStyles" ? "output-styles" : field;
  const names = field === "skills" ? [] : (await readdir(join(dir, folder)).catch(() => [])).sort();
  // `agents` takes files only.
  if (field === "agents") return names.filter((name) => name.endsWith(".md")).map((name) => `./agents/${name}`);
  return names.length > 0 ? [`./${folder}/`] : [];
}

/** `hooks` (by event) without the events of `replaced`. */
function withoutEvents(hooks: Record<string, unknown>, replaced: Record<string, unknown>): Record<string, unknown> {
  return Object.fromEntries(Object.entries(hooks).filter(([event]) => !Object.hasOwn(replaced, event)));
}

/**
 * The manifest of the plugin in `dir` with its catalogue `entry`, as Claude combines them: the entry
 * is the manifest when the plugin has none; else its paths are added to the manifest's and its
 * hooks replace the manifest's of the same event. Null when the plugin's own `manifest` stands: the
 * entry declares nothing Claude adds, or is `strict: false` (Claude refuses the two together).
 */
export async function mergeEntryManifest(
  dir: string,
  manifest: Record<string, unknown> | undefined,
  entry: Record<string, unknown> = {}
): Promise<Record<string, unknown> | null> {
  const { strict, onlyListedSkills, ...fields } = entry;
  if (manifest === undefined) return fields;
  if (strict === false) return null;
  const merged = { ...manifest };
  for (const field of ["commands", "agents", "skills", "outputStyles"]) {
    const own = field === "skills" && onlyListedSkills === true ? undefined : manifest[field];
    const added = fields[field];
    if (added === undefined) continue;
    if (isRecord(own) && isRecord(added)) {
      merged[field] = { ...own, ...added };
      continue;
    }
    const kept = own === undefined ? await defaultPaths(dir, field) : listOf(own);
    // A map of commands cannot stand in a list with paths: the plugin's own stay.
    if (kept.length === 0) merged[field] = added;
    else if (!isRecord(own) && !isRecord(added)) merged[field] = [...new Set([...kept, ...listOf(added)])];
  }
  const hooks = fields.hooks;
  if (isRecord(hooks)) {
    const own = manifest.hooks;
    merged.hooks =
      own === undefined || isRecord(own)
        ? { ...own, ...hooks }
        : [...listOf(own).map((part) => (isRecord(part) ? withoutEvents(part, hooks) : part)), hooks];
  }
  return Object.keys(merged).some((field) => merged[field] !== manifest[field]) ? merged : null;
}

/**
 * Takes the skills an `onlyListedSkills` entry does not list out of `skills/` in `dir`, a copy of its
 * plugin: Claude always scans that folder of a plugin directory. The skills' other files stay, as a
 * listed skill may use them. With no listed path that exists, Claude loads the folder as it is.
 */
export async function removeUnlistedSkills(dir: string, entry: Record<string, unknown> = {}): Promise<void> {
  if (entry.onlyListedSkills !== true) return;
  const listed = pathsOf(entry.skills).map((path) => resolve(dir, path));
  if (!(await Promise.all(listed.map(exists))).includes(true)) return;
  for (const name of await readdir(join(dir, "skills")).catch(() => [])) {
    const skill = resolve(dir, "skills", name);
    if (!listed.includes(skill) && (await exists(join(skill, "SKILL.md")))) await rm(join(skill, "SKILL.md"));
  }
}

/**
 * Takes the events a catalogue `entry` declares hooks for out of the hook files of `dir`, a copy of its
 * plugin: `hooks/hooks.json` and those the plugin's own `manifest` names. Claude runs only the entry's
 * for them. Without a `manifest` the entry is the manifest, and Claude runs both.
 */
export async function removeReplacedHooks(
  dir: string,
  manifest: Record<string, unknown> | undefined,
  entry: Record<string, unknown> = {}
): Promise<void> {
  if (manifest === undefined || !isRecord(entry.hooks)) return;
  for (const file of new Set(["hooks/hooks.json", ...pathsOf(manifest.hooks)].map((path) => resolve(dir, path)))) {
    if (!isInside(resolve(dir), file)) continue;
    let doc: unknown;
    try {
      doc = JSON.parse(await readFile(file, "utf8"));
    } catch {
      // Claude loads no hooks from a file that is missing or does not parse.
      continue;
    }
    if (!isRecord(doc) || !isRecord(doc.hooks)) continue;
    const hooks = withoutEvents(doc.hooks, entry.hooks);
    if (Object.keys(hooks).length === Object.keys(doc.hooks).length) continue;
    await writeFile(file, `${JSON.stringify({ ...doc, hooks }, null, 2)}\n`);
  }
}

/**
 * Where `plugin` of a known marketplace lives before it is installed (approval-card previews):
 * the marketplace catalogue entry's `source` — a path inside the checkout (`./plugins/x`, or a
 * bare name under `metadata.pluginRoot`), else a source the CLI fetches at install (`github`,
 * `url`, `git-subdir`, …) — with
 * what the entry declares of the plugin itself. Throws an `Error` when the catalogue cannot be read or
 * does not list it.
 */
export async function claudePluginSource(
  installLocation: string,
  plugin: string,
  catalogFile = join(".claude-plugin", "marketplace.json")
): Promise<Omit<PluginSourceLocation, "marketplaceDir">> {
  const doc: unknown = JSON.parse(await readFile(join(installLocation, catalogFile), "utf8"));
  if (!isRecord(doc) || !Array.isArray(doc.plugins)) throw new Error("marketplace.json has no plugins list");
  const entry = doc.plugins.find((candidate) => isRecord(candidate) && candidate.name === plugin);
  if (!isRecord(entry)) throw new Error(`the marketplace does not list ${plugin}`);
  const declared = entryManifest(entry);
  const head = { ...(typeof entry.version === "string" ? { version: entry.version } : {}), ...(declared ? { entry: declared } : {}) };
  const source = entry.source;
  if (typeof source === "string") {
    const pluginRoot = isRecord(doc.metadata) && typeof doc.metadata.pluginRoot === "string" ? doc.metadata.pluginRoot : "";
    const relative = source.startsWith("./") || source.startsWith("../") || pluginRoot === "" ? source : join(pluginRoot, source);
    const root = resolve(installLocation);
    const dir = resolve(root, relative);
    if (!isInside(root, dir)) throw new Error("the plugin's source lies outside the marketplace");
    return { ...head, source: { type: "local", dir } };
  }
  if (isRecord(source)) {
    const kind = typeof source.source === "string" ? source.source : "unknown";
    const where = [source.repo, source.url, source.path, source.ref].filter((part): part is string => typeof part === "string").join(" ");
    const fetch = claudePluginFetch(source);
    return { ...head, source: { type: "remote", description: `${kind}${where ? ` ${where}` : ""}`, ...(fetch ? { fetch } : {}) } };
  }
  throw new Error("the plugin has no source");
}

/**
 * A catalogue entry's object `source` as something a git clone fetches: `github` (`repo`),
 * `url` / `git` (a repository URL), `git-subdir` (`url` + `path`), each with an optional `ref`.
 * Anything else (`npm`, `pip`, …) is not a repository: `undefined`. The URL is checked by the
 * clone's own URL rules, not here.
 */
export function claudePluginFetch(source: Record<string, unknown>): PluginFetchSource | undefined {
  const ref = typeof source.ref === "string" && source.ref !== "" ? { ref: source.ref } : {};
  const path = typeof source.path === "string" && source.path !== "" ? { path: source.path.replace(/^\.\/+/, "").replace(/\/+$/, "") } : {};
  switch (source.source) {
    case "github":
      return typeof source.repo === "string" && /^[A-Za-z0-9_][A-Za-z0-9_.-]*\/[A-Za-z0-9_][A-Za-z0-9_.-]*$/.test(source.repo)
        ? { url: `https://github.com/${source.repo}.git`, ...ref }
        : undefined;
    case "url":
    case "git":
      return typeof source.url === "string" ? { url: source.url, ...ref } : undefined;
    case "git-subdir":
      return typeof source.url === "string" ? { url: source.url, ...ref, ...path } : undefined;
    default:
      return undefined;
  }
}

/** The catalogue files a marketplace checkout may carry, in the order they are tried (Claude's, then Grok's). */
const CATALOG_FILES = [join(".claude-plugin", "marketplace.json"), join(".grok-plugin", "marketplace.json")];

/**
 * {@link claudePluginSource} over whichever catalogue the checkout carries
 * (`.claude-plugin/marketplace.json`, else `.grok-plugin/marketplace.json`, same format). Throws
 * an `Error` when there is none or it does not list the plugin.
 */
export async function catalogPluginSource(
  root: string,
  plugin: string
): ReturnType<typeof claudePluginSource> {
  for (const file of CATALOG_FILES) {
    const text = await readTextIfExists(join(root, file)).catch(() => null);
    if (text === null) continue;
    return claudePluginSource(root, plugin, file);
  }
  throw new Error("the marketplace has no catalogue (.claude-plugin/marketplace.json)");
}
