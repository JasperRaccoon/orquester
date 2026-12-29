/**
 * Agent Profiles — the file helpers the imports, the plugin flow and the export share:
 *
 * - {@link measureTree}: walks a tree WITHOUT following a symlink and refuses one (and any
 *   socket, FIFO or device), and refuses a tree past its file or byte cap — run before anything
 *   is copied into a profile. A `.git` at the root is left out: it is the checkout's, not the item's;
 * - {@link normalizeProfileModes}: a copied tree's directories 0700 and files 0600 (0700 when the
 *   source was executable: a plugin's hook script must still run) — the profile layout's modes;
 * - {@link buildZip}: an in-memory `.zip` writer (deflate, UTF-8 names, unix modes) for the
 *   export; `agent-profile/import/zip.ts` reads it back with the importer's safety rules.
 */

import { deflateRawSync } from "node:zlib";
import { chmod, lstat, readdir } from "node:fs/promises";
import { join } from "node:path";
import { dosDateTime, zipEntryRecords } from "../zip-records.ts";
import { sessionProfileErrors as errors } from "./errors.ts";
import { PROFILE_DIR_MODE, PROFILE_FILE_MODE } from "./layout.ts";

export interface TreeCaps {
  maxFiles: number;
  maxBytes: number;
}

/** What a checkout's root holds besides the item: its history, and a config whose remote URL can carry a token. */
export const CHECKOUT_ENTRY = ".git";

/** What a skill copied into a profile may hold. */
export const SKILL_TREE_CAPS: TreeCaps = { maxFiles: 2000, maxBytes: 50 * 1024 * 1024 };
/** What a plugin copied into a profile's plugin cache may hold. */
export const PLUGIN_TREE_CAPS: TreeCaps = { maxFiles: 20_000, maxBytes: 200 * 1024 * 1024 };

/**
 * Walks `root` (a file or a directory, itself `lstat`ed — never followed). Throws 400
 * `INVALID_ITEM` naming `label` and the first symlink or special file, or the cap passed.
 */
export async function measureTree(root: string, caps: TreeCaps, label: string): Promise<void> {
  let files = 0;
  let bytes = 0;
  const visit = async (path: string, rel: string): Promise<void> => {
    const st = await lstat(path);
    if (st.isSymbolicLink()) throw errors.invalidItem(`${label}: "${rel || "."}" is a symlink; symlinks are not copied into a profile.`);
    if (st.isDirectory()) {
      for (const name of (await readdir(path)).sort()) {
        if (rel !== "" || name !== CHECKOUT_ENTRY) await visit(join(path, name), rel === "" ? name : `${rel}/${name}`);
      }
      return;
    }
    if (!st.isFile()) throw errors.invalidItem(`${label}: "${rel || "."}" is not a file or folder.`);
    files += 1;
    bytes += st.size;
    if (files > caps.maxFiles) throw errors.invalidItem(`${label} holds more than ${caps.maxFiles} files.`);
    if (bytes > caps.maxBytes) throw errors.invalidItem(`${label} is larger than ${Math.round(caps.maxBytes / 1024 / 1024)} MB.`);
  };
  await visit(root, "");
}

/** Directories 0700, files 0600 — 0700 when any execute bit was set. Never follows a symlink (there are none: see {@link measureTree}). */
export async function normalizeProfileModes(path: string): Promise<void> {
  const st = await lstat(path);
  if (st.isSymbolicLink()) return;
  if (st.isDirectory()) {
    await chmod(path, PROFILE_DIR_MODE);
    for (const name of await readdir(path)) await normalizeProfileModes(join(path, name));
    return;
  }
  if (st.isFile()) await chmod(path, st.mode & 0o111 ? PROFILE_DIR_MODE : PROFILE_FILE_MODE);
}

/** One file of a zip: a `/`-separated relative path, its bytes, its unix mode bits. */
export interface ZipEntry {
  path: string;
  data: Buffer;
  mode: number;
}

/** A `.zip` of `entries` (deflated; stored when that is not smaller). Regular files only; parents are implied. */
export function buildZip(entries: readonly ZipEntry[], when: Date = new Date()): Buffer {
  const stamp = dosDateTime(when);
  const records: Buffer[] = [];
  const centrals: Buffer[] = [];
  let offset = 0;
  for (const entry of entries) {
    const { record, central } = zipEntryRecords(entry.path, entry.data, deflateRawSync(entry.data), offset, stamp, entry.mode);
    records.push(record);
    centrals.push(central);
    offset += record.length;
  }
  const directory = Buffer.concat(centrals);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(entries.length, 8);
  end.writeUInt16LE(entries.length, 10);
  end.writeUInt32LE(directory.length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...records, directory, end]);
}
