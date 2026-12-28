import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtemp, mkdir, writeFile, symlink, rm, rename } from "node:fs/promises";
import { existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import type { FsSearchResponse } from "@orquester/api";
import { onPath } from "./archive.ts";
import { searchProjectFiles as searchWithInstalledTools, listProjectFiles, FsSearchError } from "./search.ts";

// Each module owns its normal executable-discovery cache. The fallback module
// runs with a PATH holding only git (no ripgrep), exactly as on a host without rg.
const withoutRipgrep = await import(new URL("./search.ts?without-ripgrep", import.meta.url).href) as typeof import("./search.ts");

/** A PATH directory with a link to git and nothing else; set up in before(). */
let gitOnlyPath = "";

/** Run `call` with ripgrep off PATH (git stays reachable) until it settles. */
async function withoutRgOnPath<T>(call: () => Promise<T>): Promise<T> {
  const originalPath = process.env.PATH;
  process.env.PATH = gitOnlyPath;
  try {
    return await call();
  } finally {
    if (originalPath === undefined) delete process.env.PATH;
    else process.env.PATH = originalPath;
  }
}

type ListOptions = NonNullable<Parameters<typeof listProjectFiles>[2]>;
function listFiles(root: string, { engine, ...options }: ListOptions & { engine?: "node" | "rg" } = {}) {
  if (engine !== "node") return listProjectFiles(root, root, options);
  return withoutRgOnPath(() => withoutRipgrep.listProjectFiles(root, root, options));
}

type SearchOptions = Parameters<typeof searchWithInstalledTools>[2];
function searchProjectFiles(root: string, path: string, { engine, ...options }: SearchOptions & { engine?: "node" | "rg" }) {
  if (engine !== "node") return searchWithInstalledTools(root, path, options);
  return withoutRgOnPath(() => withoutRipgrep.searchProjectFiles(root, path, options));
}

// The whole fixture tree lives under `fsRoot`; the searched root is `fsRoot` itself
// (except the symlink-escape test, which searches a subdir). `outside` holds a file
// the in-tree symlink points at to prove the sandbox never leaks it.
let fsRoot = "";
let outsideDir = "";
let outsideFile = "";

const rgAvailable = onPath("rg");
const gitAvailable = onPath("git");
const isWin = process.platform === "win32";

async function write(rel: string, content: string): Promise<void> {
  const abs = join(fsRoot, rel);
  await mkdir(join(abs, ".."), { recursive: true });
  await writeFile(abs, content);
}

before(async () => {
  gitOnlyPath = await mkdtemp(join(tmpdir(), "orq-gitonly-"));
  const gitBinary = (process.env.PATH ?? "")
    .split(delimiter)
    .map((dir) => join(dir, "git"))
    .find((candidate) => existsSync(candidate));
  if (gitBinary) await symlink(gitBinary, join(gitOnlyPath, "git"));

  fsRoot = await mkdtemp(join(tmpdir(), "orq-search-"));
  outsideDir = await mkdtemp(join(tmpdir(), "orq-outside-"));
  outsideFile = join(outsideDir, "secret.txt");
  await writeFile(outsideFile, "cat secret cat\n");

  // ascii multi-match file: several `cat` hits, some as whole words, some not.
  await write("src/ascii.txt", "cat category scatter\nmy_cat and cat again\nno match here\n");
  // unicode: İstanbul (İ lowercases to two UTF-16 units), straße/STRASSE, CJK line.
  await write("src/unicode.txt", "prefix İstanbul city\nstraße lane\nSTRASSE road\n日本語 cat\n");
  // İ alone: `İ` folds to "i̇" (i + combining dot), so a folded needle "i" ends INSIDE
  // the expansion — the fold end-boundary map must snap the end to the code point end.
  await write("uni/istanbul.txt", "İstanbul\n");
  // CRLF file: matcher must strip the trailing \r from the reported line text.
  await write("src/crlf.txt", "alpha cat\r\nbeta cat\r\n");
  // long line (>300 chars) with the match near the very end.
  await write("src/long.txt", `${"x".repeat(320)}NEEDLE tail\n`);
  // binary file: an embedded NUL in the first 8 KiB must skip the whole file.
  await write("bin/binary.bin", "cat\x00cat\x00cat");
  // file just over 1 MiB: skipped by the size cap even though it contains the query.
  await write("big/huge.txt", `cat here\n${"a".repeat(1024 * 1024 + 16)}`);
  // vendored trees that must never be searched.
  await write("node_modules/dep/index.js", "cat in node_modules\n");
  await write(".git/config", "cat in git\n");
  // mixed-case sibling names in one dir: byte order (Banana < Zebra < apple < cherry)
  // differs from localeCompare order (apple < Banana < cherry < Zebra), so a small cap
  // picks a DIFFERENT member set unless both engines walk in the same (byte) order.
  await write("mixed/apple.txt", "cat one\n");
  await write("mixed/Banana.txt", "cat two\n");
  await write("mixed/cherry.txt", "cat three\n");
  await write("mixed/Zebra.txt", "cat four\n");
  // glob-filtering fixtures.
  await write("keep.ts", "cat typescript\n");
  await write("keep.js", "cat javascript\n");
  await write("keep.md", "cat markdown\n");
  await write("dist/generated.ts", "cat generated\n");

  // symlink inside the tree pointing OUT of the sandbox root.
  if (!isWin) {
    await symlink(outsideFile, join(fsRoot, "src", "escape.txt"));
  }
});

after(async () => {
  await rm(gitOnlyPath, { recursive: true, force: true });
  await rm(fsRoot, { recursive: true, force: true });
  await rm(outsideDir, { recursive: true, force: true });
});

type Opts = Parameters<typeof searchProjectFiles>[2];

/** Search the whole fixture with the node engine (always available). */
function node(query: string, extra: Partial<Opts> = {}): Promise<FsSearchResponse> {
  return searchProjectFiles(fsRoot, fsRoot, { query, engine: "node", ...extra });
}

/** Search the whole fixture with ripgrep (callers must gate on rgAvailable). */
function rg(query: string, extra: Partial<Opts> = {}): Promise<FsSearchResponse> {
  return searchProjectFiles(fsRoot, fsRoot, { query, engine: "rg", ...extra });
}

/** Find one file's result by relative path. */
function fileOf(res: FsSearchResponse, path: string) {
  return res.files.find((f) => f.path === path);
}

// --- literal offsets, column vs windowed start ---------------------------------

test("node: literal match reports full-line column and matchLength", async () => {
  const res = await node("category");
  const file = fileOf(res, "src/ascii.txt");
  assert.ok(file, "ascii.txt has a match");
  const m = file!.matches[0];
  assert.equal(m.line, 1);
  assert.equal(m.column, 4); // "cat " is 4 chars, then "category"
  assert.equal(m.matchLength, 8);
  assert.equal(m.start, 4); // short line → window start equals column
});

test("node: long line windows start/end but keeps true column", async () => {
  const res = await node("NEEDLE");
  const file = fileOf(res, "src/long.txt");
  assert.ok(file);
  const m = file!.matches[0];
  assert.equal(m.column, 320); // true offset in the full line
  assert.equal(m.matchLength, 6);
  assert.ok(m.start < m.column, "windowed start diverges below the true column on a long line");
  assert.ok(m.text.includes("NEEDLE"));
});

// --- unicode case-fold offset correctness --------------------------------------

test("node: İ case-fold maps hits back to original offsets", async () => {
  // İ lowercases to two UTF-16 units; a match after it must still report the ORIGINAL
  // column, not the folded one.
  const res = await node("city", { caseSensitive: false });
  const file = fileOf(res, "src/unicode.txt");
  assert.ok(file);
  const m = file!.matches[0];
  const line = "prefix İstanbul city";
  assert.equal(m.column, line.indexOf("city"));
  assert.equal(m.matchLength, 4);
  assert.equal(m.text.slice(m.start, m.start + m.matchLength), "city");
});

test("node: İstanbul folds to itself and reports its true length", async () => {
  // `İ` lowercases to `i̇` (two units), so it does NOT fold to plain ASCII `i` — the
  // uppercase form folds identically and matches. matchLength must be the ORIGINAL
  // "İstanbul" length (8), proving the fold offset map is inverted correctly.
  const res = await node("İSTANBUL", { caseSensitive: false });
  const file = fileOf(res, "src/unicode.txt");
  assert.ok(file);
  const m = file!.matches[0];
  const line = "prefix İstanbul city";
  assert.equal(m.column, line.indexOf("İstanbul"));
  assert.equal(m.matchLength, "İstanbul".length);
  assert.equal(m.text.slice(m.start, m.start + m.matchLength), "İstanbul");
});

test("node: case-insensitive 'i' against İ yields a non-empty, correctly-sliced match", async () => {
  // Regression (fold end-boundary): `İ` folds to "i̇" (two units); a folded needle "i"
  // ends inside that expansion. Mapping the END through the code-point-end table must
  // report length 1 sliced back to the original "İ", not a zero-length highlight.
  const res = await node("i", { caseSensitive: false });
  const file = fileOf(res, "uni/istanbul.txt");
  assert.ok(file, "istanbul.txt matched");
  const m = file!.matches.find((x) => x.column === 0);
  assert.ok(m, "a match anchored at the İ (column 0)");
  assert.ok(m!.matchLength >= 1, "match is non-empty");
  assert.equal(m!.text.slice(m!.start, m!.start + m!.matchLength), "İ");
});

test("node: case-insensitive folds ASCII case", async () => {
  const res = await node("strasse", { caseSensitive: false });
  const file = fileOf(res, "src/unicode.txt");
  assert.ok(file);
  // The lowercase query must match the uppercase text (line 3).
  assert.ok(file!.matches.some((m) => m.line === 3));
});

// --- Default text search --------------------------------------------------------

test("node: default search normalizes CRLF and excludes binary, oversized, vendored and symlinked files", async () => {
  const res = await node("cat");
  const file = fileOf(res, "src/crlf.txt");
  assert.ok(file);
  for (const m of file.matches) {
    assert.ok(!m.text.endsWith("\r"), "trailing \\r stripped");
  }
  assert.equal(file.matches[0].text, "alpha cat");
  for (const path of ["bin/binary.bin", "big/huge.txt", "node_modules/dep/index.js", ".git/config"]) {
    assert.equal(fileOf(res, path), undefined, path);
  }
  if (!isWin) {
    assert.equal(fileOf(res, "src/escape.txt"), undefined);
    assert.doesNotMatch(JSON.stringify(res.files), /cat secret cat/, "an escaping symlink cannot leak its target's matches");
  }
});

// --- whole-word boundaries -----------------------------------------------------

test("node: whole-word excludes category/scatter but keeps cat and my_cat-adjacent", async () => {
  const res = await node("cat", { wholeWord: true });
  const file = fileOf(res, "src/ascii.txt");
  assert.ok(file);
  // Line 1 "cat category scatter": only the leading standalone "cat" is a whole word.
  const line1 = file!.matches.filter((m) => m.line === 1);
  assert.equal(line1.length, 1);
  assert.equal(line1[0].column, 0);
});

test("node: underscore counts as a word char (my_cat is not a whole-word cat)", async () => {
  const res = await node("cat", { wholeWord: true });
  const file = fileOf(res, "src/ascii.txt");
  assert.ok(file);
  // Line 2 "my_cat and cat again": my_cat is excluded; the standalone cat matches.
  const line2 = file!.matches.filter((m) => m.line === 2);
  assert.equal(line2.length, 1);
  assert.equal(line2[0].column, "my_cat and ".length);
});

test("node: without whole-word every occurrence matches", async () => {
  const res = await node("cat", { wholeWord: false });
  const file = fileOf(res, "src/ascii.txt");
  assert.ok(file);
  // cat, category, scatter, my_cat, cat = 5 hits across lines 1-2.
  assert.equal(file!.matches.filter((m) => m.line <= 2).length, 5);
});

// --- include / exclude globs ---------------------------------------------------

test("node: include limits the searched files", async () => {
  const res = await node("cat", { include: "*.ts" });
  const paths = res.files.map((f) => f.path).sort();
  assert.deepEqual(paths, ["dist/generated.ts", "keep.ts"]);
});

test("node: exclude removes matched files", async () => {
  const res = await node("cat", { include: "*.ts", exclude: "dist" });
  assert.deepEqual(res.files.map((f) => f.path), ["keep.ts"]);
});

test("node: unbalanced brace is INVALID_GLOB on the include field", async () => {
  await assert.rejects(
    () => node("cat", { include: "*.{ts,tsx" }),
    (err: unknown) => {
      assert.ok((err instanceof FsSearchError || err instanceof withoutRipgrep.FsSearchError));
      assert.equal(err.status, 400);
      assert.equal(err.code, "INVALID_GLOB");
      assert.equal(err.field, "include");
      return true;
    }
  );
});

test("node: over-cap term count is INVALID_GLOB on the exclude field", async () => {
  const raw = Array.from({ length: 65 }, (_, i) => `f${i}.ts`).join(",");
  await assert.rejects(
    () => node("cat", { exclude: raw }),
    (err: unknown) => {
      assert.ok((err instanceof FsSearchError || err instanceof withoutRipgrep.FsSearchError));
      assert.equal(err.code, "INVALID_GLOB");
      assert.equal(err.field, "exclude");
      return true;
    }
  );
});

// --- regex mode ----------------------------------------------------------------

test("node: regex mode is refused without ripgrep", async () => {
  await assert.rejects(
    () => node("c.t", { regex: true }),
    (err: unknown) => {
      assert.ok((err instanceof FsSearchError || err instanceof withoutRipgrep.FsSearchError));
      assert.equal(err.code, "REGEX_UNSUPPORTED");
      assert.equal(err.field, "query");
      return true;
    }
  );
});

// --- abort ---------------------------------------------------------------------

test("node: a pre-aborted signal rejects with REQUEST_ABORTED", async () => {
  const controller = new AbortController();
  controller.abort();
  await assert.rejects(
    () => node("cat", { signal: controller.signal }),
    (err: unknown) => {
      assert.ok((err instanceof FsSearchError || err instanceof withoutRipgrep.FsSearchError));
      assert.equal(err.status, 499);
      assert.equal(err.code, "REQUEST_ABORTED");
      return true;
    }
  );
});

test("node: an abort fired mid-search never returns a success payload", async () => {
  // The signal is aborted AFTER the search has launched (parked on the first readdir),
  // exercising the in-walk / post-scan / post-allSettled abort re-checks — a request
  // cancelled mid-flight must reject with 499, never resolve with partial results.
  const controller = new AbortController();
  const promise = node("cat", { signal: controller.signal });
  controller.abort();
  await assert.rejects(promise, (err: unknown) => {
    assert.ok((err instanceof FsSearchError || err instanceof withoutRipgrep.FsSearchError));
    assert.equal(err.status, 499);
    assert.equal(err.code, "REQUEST_ABORTED");
    return true;
  });
});

test("both engines: no empty file at the cap and totalMatches respects it", async () => {
  // The 500-vs-501 boundary divergence was a zero-match file emitted just past the cap.
  // Neither engine may emit an empty file, and any truncated file must carry matches.
  const engines: Array<(q: string, e?: Partial<Opts>) => Promise<FsSearchResponse>> = rgAvailable
    ? [node, rg]
    : [node];
  for (const cap of [1, 2, 3, 4, 7]) {
    for (const eng of engines) {
      const res = await eng("cat", { maxResults: cap });
      assert.ok(res.totalMatches <= cap, `${res.tool} totalMatches ${res.totalMatches} <= ${cap}`);
      for (const f of res.files) {
        assert.ok(f.matches.length > 0, `${res.tool} emitted an empty file ${f.path}`);
      }
      const summed = res.files.reduce((n, f) => n + f.matches.length, 0);
      assert.equal(summed, res.totalMatches, `${res.tool} summed matches equal totalMatches`);
    }
  }
});

test("node: empty query is rejected", async () => {
  await assert.rejects(
    () => searchProjectFiles(fsRoot, fsRoot, { query: "", engine: "node" }),
    (err: unknown) => (err instanceof FsSearchError || err instanceof withoutRipgrep.FsSearchError) && err.code === "INVALID_REQUEST"
  );
});

// --- symlink cycles / duplicate traversal --------------------------------------

test("node: a symlink cycle (self -> .) is not followed and terminates fast", { skip: isWin }, async () => {
  // A self-referential directory link would re-walk the root forever (until the file
  // cap) if followed. Skipping all symlinks means the tree is walked exactly once.
  const dir = await mkdtemp(join(tmpdir(), "orq-cycle-"));
  try {
    await mkdir(join(dir, "docs"), { recursive: true });
    await writeFile(join(dir, "docs", "a.txt"), "needle here\n");
    await symlink(".", join(dir, "self"));

    const list = await listProjectFiles(dir, dir, {});
    assert.deepEqual(list.files.map((f) => f.path), ["docs/a.txt"]); // exactly one entry
    assert.equal(list.truncated, false);

    const res = await searchProjectFiles(dir, dir, { query: "needle", engine: "node" });
    assert.equal(res.totalMatches, 1);
    assert.deepEqual(res.files.map((f) => f.path), ["docs/a.txt"]);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("rg: skips symlink cycles and duplicate directory links", { skip: !rgAvailable || isWin }, async () => {
  const dir = await mkdtemp(join(tmpdir(), "orq-symparity-"));
  try {
    await mkdir(join(dir, "docs"), { recursive: true });
    await writeFile(join(dir, "docs", "a.txt"), "needle here\n");
    await symlink(".", join(dir, "self"));
    await symlink(join(dir, "docs"), join(dir, "docs-link"));

    const result = await searchProjectFiles(dir, dir, { query: "needle", engine: "rg" });
    assert.deepEqual(result.files.map((f) => f.path), ["docs/a.txt"]);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

// --- deterministic near-cap aggregation ----------------------------------------

test("node: near-cap results select the fixed path-order prefix; rg keeps the budget", async () => {
  // ~40 matching files, a cap small enough to truncate mid-set. With completion-order
  // commit, which files land under the cap raced across the concurrency window; the
  // reorder buffer must make the boundary (files + matches) identical every run.
  const dir = await mkdtemp(join(tmpdir(), "orq-determ-"));
  try {
    for (let i = 0; i < 40; i += 1) {
      const rel = join(`d${String(i).padStart(2, "0")}`, `f${i}.txt`);
      const abs = join(dir, rel);
      await mkdir(join(abs, ".."), { recursive: true });
      await writeFile(abs, "alpha marker beta\nmarker again\n"); // 2 matches per file
    }
    const expected = [
      ["d00/f0.txt", 2], ["d01/f1.txt", 2], ["d02/f2.txt", 2], ["d03/f3.txt", 2],
      ["d04/f4.txt", 2], ["d05/f5.txt", 2], ["d06/f6.txt", 2], ["d07/f7.txt", 1]
    ];
    for (let run = 0; run < 3; run += 1) {
      const result = await searchProjectFiles(dir, dir, { query: "marker", engine: "node", maxResults: 15 });
      assert.equal(result.limitHit, true);
      assert.equal(result.totalMatches, 15);
      assert.deepEqual(result.files.map((file) => [file.path, file.matches.length]), expected, `node run ${run}`);
    }
    if (rgAvailable) {
      // rg walks in parallel, so WHICH files fill the cap may vary; the budget may not.
      const result = await searchProjectFiles(dir, dir, { query: "marker", engine: "rg", maxResults: 15 });
      assert.equal(result.limitHit, true);
      assert.equal(result.totalMatches, 15);
      assert.equal(result.files.reduce((n, file) => n + file.matches.length, 0), 15);
      assert.equal(new Set(result.files.map((file) => file.path)).size, result.files.length, "no file twice");
      assert.ok(result.files.every((file) => /^d\d\d\/f\d+\.txt$/.test(file.path) && file.matches.length <= 2));
      const paths = result.files.map((file) => file.path);
      assert.deepEqual(paths, [...paths].sort((a, b) => a.localeCompare(b)), "sorted by path");
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

// --- ripgrep-specific + engine parity ------------------------------------------

test("rg: regex mode matches", { skip: !rgAvailable }, async () => {
  const res = await rg("c.t", { regex: true });
  assert.ok(res.tool === "rg");
  assert.ok(fileOf(res, "src/ascii.txt"));
});

test("rg: a bad regex is a 400", { skip: !rgAvailable }, async () => {
  await assert.rejects(
    () => rg("(unclosed", { regex: true }),
    (err: unknown) => {
      assert.ok((err instanceof FsSearchError || err instanceof withoutRipgrep.FsSearchError));
      assert.equal(err.status, 400);
      return true;
    }
  );
});

test("both engines: an unreadable file or directory is skipped, the other matches are kept", { skip: isWin || process.getuid?.() === 0 }, async () => {
  const dir = await mkdtemp(join(tmpdir(), "orq-unreadable-"));
  try {
    await writeFile(join(dir, "a.txt"), "needle here\n");
    // rg prints the path in its complaint: "glob" in it must not read as a bad glob.
    await writeFile(join(dir, "glob.txt"), "needle hidden\n", { mode: 0o000 });
    await mkdir(join(dir, "locked"), { mode: 0o000 });
    for (const engine of engineList()) {
      const found = await searchProjectFiles(dir, dir, { query: "needle", engine });
      assert.deepEqual(found.files.map((f) => f.path), ["a.txt"], engine);
      const none = await searchProjectFiles(dir, dir, { query: "absent", engine });
      assert.deepEqual([none.files, none.totalMatches], [[], 0], engine);
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("rg: whole-word matches the node engine", { skip: !rgAvailable }, async () => {
  const res = await rg("cat", { wholeWord: true });
  const file = fileOf(res, "src/ascii.txt");
  assert.ok(file);
  assert.deepEqual(file!.matches.map((match) => [match.line, match.column]), [[1, 0], [2, 11]]);
});

test("rg: node_modules and .git stay excluded", { skip: !rgAvailable }, async () => {
  const res = await rg("cat");
  assert.equal(fileOf(res, "node_modules/dep/index.js"), undefined);
  assert.equal(fileOf(res, ".git/config"), undefined);
});

test("rg: include glob limits files like the node engine", { skip: !rgAvailable }, async () => {
  const res = await rg("cat", { include: "*.ts" });
  assert.deepEqual(res.files.map((f) => f.path).sort(), ["dist/generated.ts", "keep.ts"]);
});

test("rg: byte offsets become character offsets for a unicode line", { skip: !rgAvailable }, async () => {
  const result = await rg("city");
  const match = fileOf(result, "src/unicode.txt")!.matches[0];
  assert.equal(match.column, 16);
  assert.equal(match.matchLength, 4);
});

// --- rg cap determinism + node parity (finding #1) -----------------------------

test("node: a capped mixed-case dir selects the byte-order prefix; rg keeps the budget", async () => {
  // apple/Banana/cherry/Zebra each match once. Byte order (Banana < Zebra < apple <
  // cherry) differs from localeCompare (apple < Banana < cherry < Zebra), so at a small
  // cap the two orders would pick a DIFFERENT member set. Both walkers now sort by bytes
  // (matching rg's `--sort path`), so the capped file set must be identical across engines.
  const mixed = join(fsRoot, "mixed");
  const cap = 2;
  const n = await searchProjectFiles(fsRoot, mixed, { query: "cat", engine: "node", maxResults: cap });
  assert.equal(n.limitHit, true);
  assert.deepEqual(
    n.files.map((f) => f.path),
    ["Banana.txt", "Zebra.txt"],
    "node caps the byte-order prefix"
  );
  if (rgAvailable) {
    // rg searches in parallel: the capped members may differ, the budget may not.
    const r = await searchProjectFiles(fsRoot, mixed, { query: "cat", engine: "rg", maxResults: cap });
    assert.equal(r.totalMatches, 2);
    assert.equal(r.limitHit, true);
    for (const f of r.files) assert.ok(["apple.txt", "Banana.txt", "cherry.txt", "Zebra.txt"].includes(f.path));
  }
});

// --- rg glob parity: literal brackets + field on parse failure (finding #4) -----

test("both engines: a literal [ ] in an include matches a literal filename, not a class", async () => {
  // Our glob grammar has no `[]` classes — `file[1].ts` means the literal filename. rg
  // treats `[1]` as a character class; without escaping it would match `file1.ts` instead.
  const dir = await mkdtemp(join(tmpdir(), "orq-bracket-"));
  try {
    await writeFile(join(dir, "file[1].ts"), "cat literal\n");
    await writeFile(join(dir, "file1.ts"), "cat class-would-match\n");
    await writeFile(join(dir, "fileX.ts"), "cat other\n");
    const engines: Array<"node" | "rg"> = rgAvailable ? ["node", "rg"] : ["node"];
    for (const engine of engines) {
      // includeIgnored hands the include glob to rg itself (escaping); otherwise Node matches it.
      for (const includeIgnored of [false, true]) {
        const res = await searchProjectFiles(dir, dir, { query: "cat", engine, include: "file[1].ts", includeIgnored });
        assert.deepEqual(res.files.map((f) => f.path), ["file[1].ts"], `${engine} matched only the literal`);
      }
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("rg: a glob the node parser accepts but rg rejects is INVALID_GLOB carrying the field", { skip: !rgAvailable }, async () => {
  // A trailing backslash is a literal path char to our grammar but a dangling escape to
  // rg; it slips past the node parser and fails inside rg, exercising the stderr→field
  // mapping. The error must attribute the offending glob back to include vs exclude.
  await assert.rejects(
    () => rg("cat", { include: "foo\\" }),
    (err: unknown) => {
      assert.ok((err instanceof FsSearchError || err instanceof withoutRipgrep.FsSearchError));
      assert.equal(err.status, 400);
      assert.equal(err.code, "INVALID_GLOB");
      assert.equal(err.field, "include");
      return true;
    }
  );
  await assert.rejects(
    () => rg("cat", { exclude: "bar\\" }),
    (err: unknown) => {
      assert.ok((err instanceof FsSearchError || err instanceof withoutRipgrep.FsSearchError));
      assert.equal(err.code, "INVALID_GLOB");
      assert.equal(err.field, "exclude");
      return true;
    }
  );
});

// --- gitignore: hidden by default, included on request -------------------------

/**
 * A git work tree with ignored files, a non-ignored node_modules, and a tracked
 * directory later swapped for a symlink that leads outside the root.
 */
async function makeGitFixture(): Promise<{ dir: string; outside: string }> {
  const dir = await mkdtemp(join(tmpdir(), "orq-gitignore-"));
  const outside = await mkdtemp(join(tmpdir(), "orq-gitignore-out-"));
  const put = async (rel: string, content: string) => {
    await mkdir(join(dir, rel, ".."), { recursive: true });
    await writeFile(join(dir, rel), content);
  };
  await put(".gitignore", "ignored.txt\nbuild/\n");
  await put("kept.txt", "needle kept\n");
  await put("sub/deep.txt", "needle deep\n");
  await put("ignored.txt", "needle ignored\n");
  await put("build/out.txt", "needle build\n");
  await put("node_modules/dep/index.txt", "needle vendored\n");
  await put("swapped/a.txt", "needle swapped\n");
  await writeFile(join(outside, "a.txt"), "needle outside\n");
  execFileSync("git", ["init", "-q"], { cwd: dir });
  execFileSync("git", ["add", "-A"], { cwd: dir });
  // The index still lists swapped/a.txt, but the directory now leads outside the root.
  await rename(join(dir, "swapped"), join(dir, "swapped-orig"));
  await symlink(outside, join(dir, "swapped"));
  await rm(join(dir, "swapped-orig"), { recursive: true, force: true });
  return { dir, outside };
}

const engineList = (): Array<"node" | "rg"> => (rgAvailable ? ["node", "rg"] : ["node"]);

test("both engines: gitignored files are hidden by default and searched with includeIgnored", { skip: !gitAvailable || isWin }, async () => {
  const { dir, outside } = await makeGitFixture();
  try {
    for (const engine of engineList()) {
      const hidden = await searchProjectFiles(dir, dir, { query: "needle", engine });
      assert.deepEqual(hidden.files.map((f) => f.path), ["kept.txt", "sub/deep.txt"], `${engine} hides ignored`);

      const all = await searchProjectFiles(dir, dir, { query: "needle", engine, includeIgnored: true });
      assert.deepEqual(
        all.files.map((f) => f.path),
        ["build/out.txt", "ignored.txt", "kept.txt", "sub/deep.txt"],
        `${engine} includes ignored, never node_modules or the symlinked directory`
      );
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
    await rm(outside, { recursive: true, force: true });
  }
});

test("both engines: an include glob never re-includes a gitignored file", { skip: !gitAvailable || isWin }, async () => {
  // rg treats a positive -g as an override of ignore rules; the include must not leak
  // `ignored.txt` back into a search that hides ignored files.
  const { dir, outside } = await makeGitFixture();
  try {
    for (const engine of engineList()) {
      const res = await searchProjectFiles(dir, dir, { query: "needle", engine, include: "*.txt" });
      assert.deepEqual(res.files.map((f) => f.path), ["kept.txt", "sub/deep.txt"], engine);
      const sub = await searchProjectFiles(dir, dir, { query: "needle", engine, include: "sub", exclude: "kept.txt" });
      assert.deepEqual(sub.files.map((f) => f.path), ["sub/deep.txt"], engine);
      const all = await searchProjectFiles(dir, dir, { query: "needle", engine, include: "*.txt", includeIgnored: true });
      assert.deepEqual(all.files.map((f) => f.path), ["build/out.txt", "ignored.txt", "kept.txt", "sub/deep.txt"], engine);
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
    await rm(outside, { recursive: true, force: true });
  }
});

test("both engines: the file listing hides gitignored files unless includeIgnored", { skip: !gitAvailable || isWin }, async () => {
  const { dir, outside } = await makeGitFixture();
  try {
    for (const engine of engineList()) {
      const hidden = await listFiles(dir, { engine });
      assert.deepEqual(hidden.files.map((f) => f.path), [".gitignore", "kept.txt", "sub/deep.txt"], `${engine} hides ignored`);
      assert.equal(hidden.truncated, false);
      assert.equal(hidden.files.find((f) => f.path === "kept.txt")?.size, "needle kept\n".length);

      const all = await listFiles(dir, { engine, includeIgnored: true });
      assert.deepEqual(
        all.files.map((f) => f.path),
        [".gitignore", "build/out.txt", "ignored.txt", "kept.txt", "sub/deep.txt"],
        `${engine} lists ignored, never .git, node_modules or the symlinked directory`
      );
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
    await rm(outside, { recursive: true, force: true });
  }
});

test("both engines: a capped listing keeps the shallowest files", async () => {
  const dir = await mkdtemp(join(tmpdir(), "orq-listcap-"));
  try {
    for (const rel of ["z-top.txt", "a/b/c/deep1.txt", "a/b/c/deep2.txt", "mid/m.txt", "b-top.txt", "a/b/two.txt"]) {
      await mkdir(join(dir, rel, ".."), { recursive: true });
      await writeFile(join(dir, rel), "x\n");
    }
    for (const engine of engineList()) {
      const res = await listFiles(dir, { engine, maxFiles: 3 });
      assert.deepEqual(res.files.map((f) => f.path), ["b-top.txt", "mid/m.txt", "z-top.txt"], engine);
      assert.equal(res.truncated, true, engine);

      const exact = await listFiles(dir, { engine, maxFiles: 6 });
      assert.equal(exact.files.length, 6, engine);
      assert.equal(exact.truncated, false, engine);
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("both engines: listing skips symlinks, .git and node_modules outside a git repo", { skip: isWin }, async () => {
  const dir = await mkdtemp(join(tmpdir(), "orq-listplain-"));
  try {
    await mkdir(join(dir, "src"), { recursive: true });
    await mkdir(join(dir, ".git"), { recursive: true });
    await mkdir(join(dir, "node_modules", "dep"), { recursive: true });
    await writeFile(join(dir, "src", "a.ts"), "a\n");
    await writeFile(join(dir, ".hidden"), "h\n");
    await writeFile(join(dir, ".git", "config"), "c\n");
    await writeFile(join(dir, "node_modules", "dep", "i.js"), "i\n");
    await symlink(join(dir, "src", "a.ts"), join(dir, "link.ts"));
    for (const engine of engineList()) {
      const res = await listFiles(dir, { engine });
      assert.deepEqual(res.files.map((f) => f.path), [".hidden", "src/a.ts"], engine);
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("listing: a pre-aborted signal rejects with REQUEST_ABORTED", async () => {
  const controller = new AbortController();
  controller.abort();
  for (const engine of engineList()) {
    await assert.rejects(
      () => listFiles(fsRoot, { engine, signal: controller.signal }),
      (err: unknown) => {
        assert.ok(err instanceof FsSearchError || err instanceof withoutRipgrep.FsSearchError);
        assert.equal(err.status, 499);
        assert.equal(err.code, "REQUEST_ABORTED");
        return true;
      }
    );
  }
});
