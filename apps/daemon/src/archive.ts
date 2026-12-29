/**
 * Archive content listing for the file browser's preview. Shells out to a host
 * archive tool (7-Zip, libarchive's bsdtar or GNU tar, see {@link pickArchiveTool})
 * to list entries WITHOUT extracting. No tool / unreadable format -> { supported: false }.
 *
 * The tool is spawned with an argument array (no shell), and the archive path is
 * already sandbox-validated by the caller (assertInsideFsRoot), so there is no
 * command-injection or path-escape surface here.
 */
import { execFile } from "node:child_process";
import { accessSync, constants } from "node:fs";
import { delimiter } from "node:path";
import { promisify } from "node:util";
import type { ArchiveEntry, FsArchiveResponse } from "@orquester/api";

const run = promisify(execFile);

/** Max entries returned; protects the client from a pathological archive. */
export const MAX_ENTRIES = 5000;
/** Backstop so an encrypted/corrupt archive that prompts can't hang the daemon. */
export const TOOL_TIMEOUT_MS = 15_000;

/** An archive tool that can list entries, and the arguments and output format it has. `tar`: GNU tar. */
export interface ArchiveTool {
  bin: string;
  kind: "7z" | "bsdtar" | "tar";
}

/** The listing tools a host or box has. */
export interface ArchiveTools {
  /** `7z`, `7zz` or `7za`, or null. */
  sevenZip: string | null;
  bsdtar: string | null;
  /** GNU tar, as `tar`. */
  gnuTar: boolean;
}

let resolvedTools: ArchiveTools | undefined;

export function onPath(bin: string): boolean {
  const dirs = (process.env.PATH ?? "").split(delimiter).filter(Boolean);
  const exts = process.platform === "win32" ? [".EXE", ".CMD", ".BAT", ""] : [""];
  for (const dir of dirs) {
    for (const ext of exts) {
      try {
        accessSync(`${dir}/${bin}${ext}`, process.platform === "win32" ? constants.F_OK : constants.X_OK);
        return true;
      } catch {
        /* keep looking */
      }
    }
  }
  return false;
}

/** The host's archive tools, looked up on PATH once and cached. */
function hostTools(): ArchiveTools {
  return (resolvedTools ??= {
    sevenZip: ["7z", "7zz", "7za"].find((bin) => onPath(bin)) ?? null,
    bsdtar: onPath("bsdtar") ? "bsdtar" : null,
    gnuTar: process.platform === "linux" && onPath("tar")
  });
}

/**
 * The tool that lists the archive at `path`: 7-Zip, then bsdtar. 7-Zip sees only the inner `.tar` of
 * a compressed tar, so there it comes last, after bsdtar and GNU tar.
 */
export function pickArchiveTool(path: string, tools: ArchiveTools): ArchiveTool | null {
  const sevenZip: ArchiveTool | null = tools.sevenZip ? { bin: tools.sevenZip, kind: "7z" } : null;
  const bsdtar: ArchiveTool | null = tools.bsdtar ? { bin: tools.bsdtar, kind: "bsdtar" } : null;
  if (/\.(?:tgz|tar\.(?:gz|bz2|xz))$/i.test(path)) return bsdtar ?? (tools.gnuTar ? { bin: "tar", kind: "tar" } : sevenZip);
  return sevenZip ?? bsdtar;
}

/** The arguments that make a tool of `kind` list the archive at `path`. */
export function archiveListArgs(kind: ArchiveTool["kind"], path: string): string[] {
  // -slt: technical listing; -p: empty password (don't prompt); --: end switches.
  if (kind === "7z") return ["l", "-slt", "-p", "--", path];
  return kind === "tar" ? ["--quoting-style=literal", "-tvf", path] : ["-tvf", path];
}

/** The variables that give the tool a UTF-8 locale: without one bsdtar fails on an archive with non-ASCII UTF-8 names. */
export function archiveListEnv(macos: boolean): Record<string, string> {
  // (LC_ALL, when set, would win over LC_CTYPE.)
  return { LC_ALL: "", LC_CTYPE: macos ? "en_US.UTF-8" : "C.UTF-8" };
}

/** The entries in what a tool of `kind` printed for {@link archiveListArgs}. */
export function parseArchiveListing(kind: ArchiveTool["kind"], stdout: string): ArchiveEntry[] {
  if (kind === "7z") return parse7z(stdout);
  if (kind === "tar") return parseTarListing(stdout, GNU_TAR_LINE);
  return parseTarListing(stdout, BSDTAR_LINE).map((entry) => ({ ...entry, name: unescapeBsdtar(entry.name) }));
}

/** Parse `7z l -slt` technical listing (blocks of "Key = Value" lines). */
function parse7z(stdout: string): ArchiveEntry[] {
  const entries: ArchiveEntry[] = [];
  for (const block of stdout.split(/\r?\n\r?\n/)) {
    const path = /^Path = (.+)$/m.exec(block)?.[1];
    if (!path) continue;
    // The header block before the file list has "Path = <the archive itself>";
    // it has no "Size"/"Folder"/"Attributes" file fields — skip blocks missing them.
    const sizeStr = /^Size = (\d+)$/m.exec(block)?.[1];
    const attr = /^Attributes = (.+)$/m.exec(block)?.[1];
    const folder = /^Folder = (.+)$/m.exec(block)?.[1];
    if (sizeStr === undefined && attr === undefined && folder === undefined) continue;
    const dir = (attr?.includes("D") ?? false) || folder === "+";
    entries.push({ name: path, size: sizeStr ? Number(sizeStr) : 0, dir });
  }
  return entries;
}

/** e.g. "drwxr-xr-x  0 user group   0 Jun 24 12:00 dir/name/" */
const BSDTAR_LINE = /^([\w-]{10})\s+\S+\s+\S+\s+\S+\s+(\d+)\s+\S+\s+\S+\s+\S+\s+(.+)$/;
/** e.g. "drwxr-xr-x user/group   0 2026-06-24 12:00 dir/name/" */
const GNU_TAR_LINE = /^([\w-]{10})\s+\S+\s+(\d+)\s+\S+\s+\S+\s+(.+)$/;

/** Parse a verbose tar listing whose lines match `format` (permissions, size, name). */
function parseTarListing(stdout: string, format: RegExp): ArchiveEntry[] {
  const entries: ArchiveEntry[] = [];
  for (const line of stdout.split(/\r?\n/)) {
    const m = format.exec(line);
    if (!m) continue;
    const [, perms, sizeStr, name] = m;
    entries.push({ name, size: Number(sizeStr), dir: perms.startsWith("d") || name.endsWith("/") });
  }
  return entries;
}

const BSDTAR_ESCAPES: Record<string, number> = { a: 7, b: 8, t: 9, n: 10, v: 11, f: 12, r: 13, "\\": 92 };

/** A name as stored: bsdtar prints backslashes, and the bytes its locale cannot print, as C escapes (`\303\251` for é). */
function unescapeBsdtar(name: string): string {
  return name.replace(/(?:\\(?:[0-3][0-7]{2}|[abtnvfr\\]))+/g, (run) => {
    const bytes = [...run.matchAll(/\\([0-7]{3}|.)/g)].map(([, code]) => BSDTAR_ESCAPES[code!] ?? parseInt(code!, 8));
    return Buffer.from(bytes).toString("utf8");
  });
}

export async function listArchiveEntries(absPath: string): Promise<FsArchiveResponse> {
  const tool = pickArchiveTool(absPath, hostTools());
  if (!tool) {
    return { supported: false, entries: [], truncated: false, reason: "No archive tool (7z/bsdtar) on PATH." };
  }
  try {
    const env = { ...process.env, ...archiveListEnv(process.platform === "darwin") };
    const opts = { maxBuffer: 32 * 1024 * 1024, timeout: TOOL_TIMEOUT_MS, env };
    const { stdout } = await run(tool.bin, archiveListArgs(tool.kind, absPath), opts);
    const entries = parseArchiveListing(tool.kind, stdout);
    const truncated = entries.length > MAX_ENTRIES;
    return {
      supported: true,
      entries: truncated ? entries.slice(0, MAX_ENTRIES) : entries,
      truncated,
      tool: tool.bin
    };
  } catch (error) {
    // Tool ran but couldn't read it (encrypted, corrupt, unknown format, timeout).
    return {
      supported: false,
      entries: [],
      truncated: false,
      tool: tool.bin,
      reason: error instanceof Error ? error.message.split("\n")[0] : "Cannot read archive."
    };
  }
}
