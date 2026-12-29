/**
 * Agent Profiles — a profile's portable `.zip` and a new profile made
 * from one (the library's "Import profile from file").
 *
 * ## The format (`SESSION_PROFILE_EXPORT_FORMAT`, version 1)
 *
 *   orquester-export.json   {format, version, exportedAt, secrets}: the marker an import requires
 *   profile.json            the profile's manifest as stored — fields, settings, items with their
 *                           scopes; an MCP server's env / header KEYS only (`envKeys`, `headerKeys`)
 *   instructions.md         when the profile has instructions
 *   skills/<itemId>/…       each skill's directory
 *   commands/<itemId>.md    each command
 *   plugins/<itemId>/…      each plugin's cached files
 *
 * **Secrets are never exported**: `secrets.json` is not in the zip and the manifest never holds a
 * value. A profile made from an export keeps its MCP servers' keys without values: each is skipped
 * at launch ("The value of KEY is missing") until its values are entered again, and the import's
 * notes name them. Items the daemon cannot read are left out of an export.
 *
 * **Credential-looking values are redacted** ({@link redactExportManifest}) — fields the profile
 * keeps verbatim, where users put tokens anyway: an MCP server's `url`, `command`, `args` and
 * `advanced` settings, and a hook's `command`. Heuristics (each value becomes `REDACTED`):
 *   - a URL's userinfo (`https://user:pw@host` → `https://REDACTED@host`) and the value of every
 *     query parameter with a credential name (`?api_key=…&team=eng` keeps `team`);
 *   - a credential-named flag's value: `--token=…`, `--token …` (the next argument / word);
 *   - a credential-named variable assignment, also in quotes, in a flag's value or after one of
 *     `( ; , & | ?`: `GITHUB_TOKEN=…`, `-e "GITHUB_TOKEN=…"`, `--env=GITHUB_TOKEN=…`, `A=1,GITHUB_TOKEN=…`;
 *   - a credential-named key of JSON text: `'{"token":"…"}'`;
 *   - the password of `-u user:…`, `--user user:…` and `--proxy-user user:…`;
 *   - `Bearer …` / `Basic …` / `Token …`, and a credential-named header `X-Api-Key: …`;
 *   - in `advanced`, the string value of every credential-named key (each string of its list), and
 *     the entry after a credential-named flag in a list.
 * In one argument, or one quoted word of a command line, such a value runs to the end, spaces
 * included; in a script (after `-c`) it is one shell word, its quoted and bare parts together.
 * A credential name contains token, secret, password/passwd/pwd, api-key/apikey, access-key,
 * private-key, auth (not "author"), credential or signature, or is `key`/`sig` or ends in `-key`/
 * `_key`/`.key`. The marker lists what was redacted (`redacted`), and an import says so in its
 * notes: those values must be entered again.
 *
 * ## Reading one back — strictly
 * The upload is extracted with the importer's zip rules (`agent-profile/import/zip.ts`: no
 * absolute paths, `..`, symlinks or encrypted entries), with room for the largest profile an export
 * holds. Then anything unexpected refuses the WHOLE file (400 `IMPORT_FAILED`): another top-level
 * entry (a `secrets.json` included), a missing or foreign marker, a manifest that is not version 1
 * or has an item that does not read, an invalid scope or name, two items clashing, a skill without
 * a readable `SKILL.md`, a command file that does not parse, an empty plugin, or a file under
 * `skills/`, `commands/` or `plugins/` that belongs to no item.
 */

import { lstat, mkdir, mkdtemp, readFile, readdir, rm } from "node:fs/promises";
import { join } from "node:path";
import {
  headChars,
  PROFILE_HOOK_EVENTS,
  SESSION_PROFILE_DESCRIPTION_MAX,
  SESSION_PROFILE_EXPORT_FORMAT,
  SESSION_PROFILE_EXPORT_VERSION,
  SESSION_PROFILE_ICON_MAX,
  SESSION_PROFILE_NAME_MAX,
  isValidCommandName,
  isValidMcpServerName,
  isValidSkillName,
  sessionProfileScopeProblem
} from "@orquester/api";
import {
  parseSessionProfileManifest,
  serializeSessionProfileManifest,
  type SessionProfileItemEntry,
  type SessionProfileItemRecord,
  type SessionProfileManifestFile
} from "@orquester/config";
import { profileErrors } from "../agent-profile/errors.ts";
import { parseMarkdownDocument } from "../agent-profile/infra/frontmatter.ts";
import { extractZip } from "../agent-profile/import/zip.ts";
import { buildZip, type ZipEntry } from "./files.ts";
import { profileLayout, PROFILE_INSTRUCTIONS_FILE, PROFILE_MANIFEST_FILE, PROFILE_SKILL_FILE } from "./layout.ts";
import { wireScope } from "./resolve.ts";
import { EXPORT_MAX_BYTES, scopesOverlap, type SessionProfileExportContent } from "./store.ts";

export const EXPORT_MARKER_FILE = "orquester-export.json";

const MAX_TEXT_BYTES = 4 * 1024 * 1024;
/**
 * What an export may hold, so it can always be imported: the entries a zip's directory counts, and
 * the profile's files with the marker and the manifest.
 */
const ZIP_LIMITS = { maxEntries: 65_535, maxBytes: EXPORT_MAX_BYTES + 2 * MAX_TEXT_BYTES };
const TOP_LEVEL = new Set([EXPORT_MARKER_FILE, PROFILE_MANIFEST_FILE, PROFILE_INSTRUCTIONS_FILE, "skills", "commands", "plugins"]);

function refuse(message: string): never {
  throw profileErrors.importFailed(`The profile file was refused: ${message}`);
}

/** `Agent Profile name` → `agent-profile-name.agent-profile.zip`. */
export function exportFileName(name: string): string {
  const slug = name
    .normalize("NFKD")
    .replace(/[̀-ͯ]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 60);
  return `${slug || "profile"}.agent-profile.zip`;
}

// ---------------------------------------------------------------------------
// Redaction of credential-looking values (see the module header)
// ---------------------------------------------------------------------------

/** What replaces a redacted value. */
export const EXPORT_REDACTED = "REDACTED";

const CREDENTIAL_NAME =
  /token|secret|passw(?:or)?d|pwd|api[-_]?key|access[-_]?key|private[-_]?key|auth(?!or(?:s|ed)?$)|credential|signature|^key$|^sig$|[-_.]key$/i;

function credentialName(name: string): boolean {
  return CREDENTIAL_NAME.test(name.replace(/^-+/, ""));
}

const URL_IN_TEXT = /\b[a-z][a-z0-9+.-]*:\/\/[^\s"'<>]+/gi;
/** `"name": "value"` or `"name": 123`, in either quotes. */
const JSON_ENTRY = /(["'])([^"'\\]+)\1(\s*:\s*)(?:(["'])(?:\\[\s\S]|(?!\4)[^\\])*\4|-?\d[\d.eE+-]*)/g;
/** A shell word: a run of quoted and bare parts (a quote that is never closed is a bare character). */
const SHELL_WORD = /(?:(?!\\\r?\n)(?:"(?:\\[\s\S]|[^"\\])*"|'[^']*'|\\[\s\S]|\S))+/g;
/** The shell operators a bare word ends with (`TOKEN="…"; run`): never part of a value. */
const WORD_END = /(?<=[^;)&|])[;)&|]+$/;
/** What separates two words of one command: blanks and continued lines. */
const WORD_GAP = /^(?:[ \t]|\\\r?\n)+$/;
const QUOTED_PART = /(\\[\s\S])|"((?:\\[\s\S]|[^"\\])*)"|'([^']*)'/g;
/** A name with a value, at the start of a bare word or after one of its separators. */
const BARE_NAME = /(?<=^|[=(;,&|?])(-{0,2}[\w.-]+)=(?!REDACTED(?:[&;#]|$))(?=[\s\S])/g;
/** `curl`'s `user:password` flags, also behind other short ones (`-su`). */
const USER_FLAG = /^(?:-\w*[uU]|--user|--proxy-user)$/;
const USER_IN_WORD = /^(-[uU]|--(?:proxy-)?user=)(?=["']?[^\s:"']*:)/;
/** `sh -c`, `bash -lc`: the next word is a script. */
const SCRIPT_FLAG = /^-\w*c$/;
/** Quoted text inside quoted text deeper than this is redacted whole. */
const MAX_QUOTE_DEPTH = 8;

function redactUrl(url: string): string {
  return url
    .replace(/^([a-z][a-z0-9+.-]*:\/\/)[^/?#@\s]+@/i, `$1${EXPORT_REDACTED}@`)
    .replace(/([?&;])([^=&#;\s]+)=([^&#;\s]*)/g, (whole, sep: string, name: string) =>
      credentialName(decodeURIComponentSafe(name)) ? `${sep}${name}=${EXPORT_REDACTED}` : whole
    );
}

function decodeURIComponentSafe(text: string): string {
  try {
    return decodeURIComponent(text);
  } catch {
    return text;
  }
}

/** The name a whole word gives a value to, up to that value: `--flag=`, `NAME=`, `Header: ` (with its `Bearer `). */
const NAMED_VALUE = /^(-{0,2}[\w.-]+)(?:=(?=[\s\S])|:(?![ \t]*\/)[ \t]*(?:(?:Bearer|Basic|Token)[ \t]+)?(?=\S))/;

/** A whole word (one argument, one quoted shell word): the value of a credential name runs to its end. */
function redactWord(word: string): string {
  const match = NAMED_VALUE.exec(word);
  if (match === null) return word;
  const [head, name] = match as unknown as [string, string];
  if (credentialName(name)) return `${head}${EXPORT_REDACTED}`;
  return name.startsWith("-") ? `${head}${redactWord(word.slice(head.length))}` : word;
}

/** `user:password` (or the same quoted), its password replaced; anything else as it is. */
function redactUserPassword(word: string): string {
  return word.replace(/^((["']?)[^:]*:)(?!\/\/)[\s\S]*[^"'][\s\S]*$/, (_whole, head: string, quote: string) => `${head}${EXPORT_REDACTED}${quote}`);
}

/** `word` as the value of the flag before it; null when that flag says nothing about it. */
function redactFlagValue(flag: string, word: string): string | null {
  if (USER_FLAG.test(flag)) {
    const redacted = redactUserPassword(word);
    return redacted === word ? null : redacted;
  }
  return /^--?[\w.-]+$/.test(flag) && credentialName(flag) && !word.startsWith("-") ? EXPORT_REDACTED : null;
}

/** One shell word: a credential name's value runs to its end; else its quoted parts by the text rules. */
function redactShellWord(word: string, script: boolean, depth: number): string {
  const user = USER_IN_WORD.exec(word)?.[0];
  if (user !== undefined) return `${user}${redactUserPassword(word.slice(user.length))}`;
  const bare = word.replace(QUOTED_PART, (part) => " ".repeat(part.length));
  for (const match of bare.matchAll(BARE_NAME)) {
    if (credentialName(match[1]!)) return `${word.slice(0, match.index + match[0].length)}${EXPORT_REDACTED}`;
  }
  return word.replace(QUOTED_PART, (part, escaped: string | undefined, double: string | undefined, single: string | undefined) => {
    if (escaped !== undefined) return part;
    if (depth >= MAX_QUOTE_DEPTH) return EXPORT_REDACTED;
    const body = double !== undefined ? double.replace(/\\"/g, '"') : single!;
    const named = script ? body : redactWord(body);
    const redacted = named === body ? redactText(body, depth + 1) : named;
    return double !== undefined ? `"${redacted.replace(/"/g, '\\"')}"` : `'${redacted}'`;
  });
}

/** The text rules of the module header, over one argument or one shell command line. */
function redactText(text: string, depth = 0): string {
  const line = text
    .replace(JSON_ENTRY, (whole, quote: string, name: string, colon: string) =>
      credentialName(name) ? `${quote}${name}${quote}${colon}${quote}${EXPORT_REDACTED}${quote}` : whole
    )
    .replace(URL_IN_TEXT, (url) => redactUrl(url))
    .replace(/\b(Bearer|Basic|Token)[ \t]+(?!REDACTED\b)[^\s"']+/g, `$1 ${EXPORT_REDACTED}`)
    .replace(/(^|[\s"'])([\w-]+):[ \t]*(?!(?:Bearer|Basic|Token|REDACTED)\b)(?!\/)([^\s"']+)/g, (whole, lead: string, name: string) =>
      credentialName(name) ? `${lead}${name}: ${EXPORT_REDACTED}` : whole
    );
  let out = "";
  let at = 0;
  let previous = "";
  for (const { 0: word, index } of line.matchAll(SHELL_WORD)) {
    const gap = line.slice(at, index);
    const flag = WORD_GAP.test(gap) ? previous : "";
    const end = WORD_END.exec(word)?.[0] ?? "";
    const value = word.slice(0, word.length - end.length);
    out += gap + (redactFlagValue(flag, value) ?? redactShellWord(value, SCRIPT_FLAG.test(flag), depth)) + end;
    at = index + word.length;
    previous = word;
  }
  return out + line.slice(at);
}

/** An argument list (and a list in `advanced`): each argument's text rules, and the argument after a credential-named flag. */
function redactArgs(args: readonly unknown[]): unknown[] {
  return args.map((arg, index) => {
    if (typeof arg !== "string") return redactValue(arg, null);
    const before = args[index - 1];
    const flag = typeof before === "string" ? before : "";
    return redactFlagValue(flag, arg) ?? redactText(SCRIPT_FLAG.test(flag) ? arg : redactWord(arg));
  });
}

/** `advanced` settings: credential-named keys' strings, and the text rules on every string. */
function redactValue(value: unknown, key: string | null): unknown {
  if (typeof value === "string") return key !== null && credentialName(key) ? EXPORT_REDACTED : redactText(redactWord(value));
  if (Array.isArray(value)) return key !== null && credentialName(key) ? value.map((entry) => redactValue(entry, key)) : redactArgs(value);
  if (value !== null && typeof value === "object") {
    return Object.fromEntries(Object.entries(value as Record<string, unknown>).map(([name, entry]) => [name, redactValue(entry, name)]));
  }
  return value;
}

/**
 * The manifest an export carries: every readable item with its credential-looking values
 * replaced (see the module header), and one line per redacted field (`MCP server "x": its URL`).
 * The stored profile is not touched.
 */
export function redactExportManifest(file: SessionProfileManifestFile): { manifest: SessionProfileManifestFile; redacted: string[] } {
  const redacted: string[] = [];
  const items = file.items.map((entry): SessionProfileItemEntry => {
    if (!entry.ok) return entry;
    const record = entry.record;
    if (record.kind === "mcp") {
      const mcp = { ...record.mcp };
      const labels: string[] = [];
      if (mcp.url !== undefined) {
        const next = redactText(mcp.url);
        if (next !== mcp.url) labels.push("its URL");
        mcp.url = next;
      }
      if (mcp.command !== undefined) {
        const next = redactText(mcp.command);
        if (next !== mcp.command) labels.push("its command");
        mcp.command = next;
      }
      if (mcp.args !== undefined) {
        const next = redactArgs(mcp.args) as string[];
        if (JSON.stringify(next) !== JSON.stringify(mcp.args)) labels.push("its arguments");
        mcp.args = next;
      }
      if (mcp.advanced !== undefined) {
        const next = redactValue(mcp.advanced, null) as typeof mcp.advanced;
        if (JSON.stringify(next) !== JSON.stringify(mcp.advanced)) labels.push("its advanced settings");
        mcp.advanced = next;
      }
      for (const label of labels) redacted.push(`MCP server "${record.name}": ${label}`);
      return labels.length === 0 ? entry : { ok: true, record: { ...record, mcp } };
    }
    if (record.kind === "hook") {
      const command = redactText(record.hook.command);
      if (command === record.hook.command) return entry;
      redacted.push(`hook "${record.name}": its command`);
      return { ok: true, record: { ...record, hook: { ...record.hook, command } } };
    }
    return entry;
  });
  return { manifest: { manifest: file.manifest, items }, redacted };
}

/** The export `.zip` of `content` (see the module header). */
export function buildProfileExport(content: SessionProfileExportContent, now: Date): Buffer {
  const { manifest, redacted } = redactExportManifest(content.manifest);
  const marker = {
    format: SESSION_PROFILE_EXPORT_FORMAT,
    version: SESSION_PROFILE_EXPORT_VERSION,
    exportedAt: now.toISOString(),
    secrets: "MCP env and header values are not exported: enter them again after importing.",
    ...(redacted.length > 0 ? { redacted } : {})
  };
  const entries: ZipEntry[] = [
    { path: EXPORT_MARKER_FILE, data: Buffer.from(`${JSON.stringify(marker, null, 2)}\n`, "utf8"), mode: 0o644 },
    { path: PROFILE_MANIFEST_FILE, data: Buffer.from(serializeSessionProfileManifest(manifest), "utf8"), mode: 0o644 },
    ...content.files
  ];
  if (entries.length > ZIP_LIMITS.maxEntries) throw profileErrors.importFailed("The profile holds too many files to export.");
  return buildZip(entries, now);
}

/** What {@link readProfileExport} answers; `dispose()` removes the extracted tree (idempotent). */
export interface ReadProfileExport {
  dir: string;
  manifest: SessionProfileManifestFile;
  notes: string[];
  dispose(): Promise<void>;
}

/** Extracts and validates an export `.zip` (see the module header) under `workDir`. */
export async function readProfileExport(zipPath: string, workDir: string): Promise<ReadProfileExport> {
  await mkdir(workDir, { recursive: true, mode: 0o700 });
  const root = await mkdtemp(join(workDir, "profile-import-"));
  const dispose = () => rm(root, { recursive: true, force: true }).catch(() => undefined);
  try {
    const dir = join(root, "tree");
    await mkdir(dir, { mode: 0o700 });
    await extractZip(zipPath, dir, ZIP_LIMITS);
    const { manifest, redacted } = await validateExport(dir);
    const notes: string[] = [];
    if (redacted.length > 0) {
      notes.push(`Credential-looking values were replaced with ${EXPORT_REDACTED} in this export: ${redacted.join("; ")}. Enter the real values again.`);
    }
    const needSecrets = manifest.items
      .flatMap((entry) => (entry.ok && entry.record.kind === "mcp" ? [entry.record] : []))
      .filter((record) => record.kind === "mcp" && ((record.mcp.envKeys?.length ?? 0) > 0 || (record.mcp.headerKeys?.length ?? 0) > 0))
      .map((record) => record.name);
    if (needSecrets.length > 0) {
      notes.push(
        `Secret values are never exported: enter them again for ${needSecrets.map((name) => `"${name}"`).join(", ")} (until then ${
          needSecrets.length === 1 ? "it is" : "they are"
        } skipped).`
      );
    }
    return { dir, manifest, notes, dispose };
  } catch (error) {
    await dispose();
    throw error;
  }
}

async function kindAt(path: string): Promise<"file" | "dir" | null> {
  const st = await lstat(path).catch(() => null);
  if (st === null) return null;
  if (st.isDirectory()) return "dir";
  if (st.isFile()) return "file";
  return refuse("it holds something that is not a file or folder.");
}

async function readText(path: string, shown: string): Promise<string> {
  if ((await kindAt(path)) !== "file") refuse(`${shown} is missing.`);
  const st = await lstat(path);
  if (st.size > MAX_TEXT_BYTES) refuse(`${shown} is too large.`);
  return readFile(path, "utf8");
}

async function validateExport(dir: string): Promise<{ manifest: SessionProfileManifestFile; redacted: string[] }> {
  for (const name of await readdir(dir)) {
    if (!TOP_LEVEL.has(name)) refuse(`"${headChars(name, 80)}" is not part of an Agent Profile export.`);
  }
  let marker: unknown;
  try {
    marker = JSON.parse(await readText(join(dir, EXPORT_MARKER_FILE), EXPORT_MARKER_FILE));
  } catch (error) {
    if (error instanceof SyntaxError) refuse(`${EXPORT_MARKER_FILE} is not JSON.`);
    throw error;
  }
  const record = marker !== null && typeof marker === "object" ? (marker as Record<string, unknown>) : {};
  if (record.format !== SESSION_PROFILE_EXPORT_FORMAT) refuse("it is not an Agent Profile export.");
  if (record.version !== SESSION_PROFILE_EXPORT_VERSION) refuse(`it is a version ${headChars(String(record.version), 20)} export; this build reads version ${SESSION_PROFILE_EXPORT_VERSION}.`);
  const redacted = Array.isArray(record.redacted)
    ? record.redacted.filter((line): line is string => typeof line === "string").slice(0, 200).map((line) => headChars(line, 200))
    : [];

  let manifest: SessionProfileManifestFile;
  try {
    manifest = parseSessionProfileManifest(JSON.parse(await readText(join(dir, PROFILE_MANIFEST_FILE), PROFILE_MANIFEST_FILE)));
  } catch (error) {
    if (error instanceof Error && !(error instanceof SyntaxError) && "code" in error) throw error;
    refuse(`${PROFILE_MANIFEST_FILE} does not read (${error instanceof Error ? headChars(error.message, 200) : "unknown"}).`);
  }
  const { name, description, icon } = manifest.manifest;
  if (name.trim() === "" || name.length > SESSION_PROFILE_NAME_MAX) refuse("its profile name is empty or too long.");
  if (description.length > SESSION_PROFILE_DESCRIPTION_MAX) refuse("its description is too long.");
  if (icon !== undefined && icon.length > SESSION_PROFILE_ICON_MAX) refuse("its icon is too long.");
  const layout = profileLayout(dir);
  const records: SessionProfileItemRecord[] = [];
  for (const [index, entry] of manifest.items.entries()) {
    if (!entry.ok) refuse(`item ${index + 1} does not read (${headChars(entry.error, 200)}).`);
    records.push(entry.record);
  }
  for (const record of records) {
    const scope = wireScope(record.agents);
    const problem = sessionProfileScopeProblem(record.kind, scope);
    if (scope === null || problem !== null) refuse(`the ${record.kind} "${record.name}" has an invalid agent scope${problem ? `: ${problem}` : "."}`);
    const clash = records.some(
      (other) =>
        other !== record &&
        other.kind === record.kind &&
        record.kind !== "hook" &&
        other.name === record.name &&
        scopesOverlap(other.agents, record.agents)
    );
    if (clash) refuse(`two ${record.kind} items are named "${record.name}".`);
    switch (record.kind) {
      case "skill": {
        if (!isValidSkillName(record.name)) refuse(`"${record.name}" is not a valid skill name.`);
        const text = await readText(layout.skillFile(record.id), `skills/${record.id}/${PROFILE_SKILL_FILE}`);
        parseDocument(text, `the skill "${record.name}"`);
        break;
      }
      case "command":
        if (!isValidCommandName(record.name)) refuse(`"${record.name}" is not a valid command name.`);
        parseDocument(await readText(layout.commandFile(record.id), `commands/${record.id}.md`), `the command "${record.name}"`);
        break;
      case "mcp":
        if (!isValidMcpServerName(record.name)) refuse(`"${record.name}" is not a valid MCP server name.`);
        break;
      case "hook": {
        const agent = (scope as string[])[0] as keyof typeof PROFILE_HOOK_EVENTS;
        if (!(PROFILE_HOOK_EVENTS[agent] ?? []).includes(record.hook.event)) refuse(`"${record.hook.event}" is not a hook event of ${agent}.`);
        break;
      }
      case "plugin": {
        const cache = layout.pluginCacheDir(record.id);
        if ((await kindAt(cache)) !== "dir" || (await readdir(cache)).length === 0) refuse(`the plugin "${record.name}" has no files.`);
        break;
      }
    }
  }
  const owned = (kind: SessionProfileItemRecord["kind"], name: string) =>
    records.some((record) => record.kind === kind && (kind === "command" ? `${record.id}.md` === name : record.id === name));
  for (const [folder, kind] of [
    ["skills", "skill"],
    ["commands", "command"],
    ["plugins", "plugin"]
  ] as const) {
    const where = join(dir, folder);
    const found = await kindAt(where);
    if (found === null) continue;
    if (found !== "dir") refuse(`${folder} is not a folder.`);
    for (const name of await readdir(where)) {
      if (!owned(kind, name)) refuse(`${folder}/${headChars(name, 80)} belongs to no ${kind} of the profile.`);
      const expected = kind === "command" ? "file" : "dir";
      if ((await kindAt(join(where, name))) !== expected) refuse(`${folder}/${headChars(name, 80)} is not a ${expected === "dir" ? "folder" : "file"}.`);
    }
  }
  if ((await kindAt(join(dir, PROFILE_INSTRUCTIONS_FILE))) !== null) await readText(join(dir, PROFILE_INSTRUCTIONS_FILE), PROFILE_INSTRUCTIONS_FILE);
  return { manifest, redacted };
}

function parseDocument(text: string, shown: string): void {
  try {
    parseMarkdownDocument(text);
  } catch (error) {
    refuse(`${shown} does not parse (${error instanceof Error ? headChars(error.message, 200) : "unknown"}).`);
  }
}
