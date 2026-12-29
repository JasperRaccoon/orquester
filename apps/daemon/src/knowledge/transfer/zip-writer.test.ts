import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdtemp, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import yauzl from "yauzl";

import { ZipFileWriter, ZipTooLargeError } from "./zip-writer.ts";

async function scratch(t: TestContext): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), "kg-zip-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}

/** Every entry of a zip as yauzl (the importer's reader) reads it: name → content. */
async function read(path: string, wanted?: ReadonlySet<string>): Promise<{ count: number; files: Map<string, Buffer> }> {
  const zip = await yauzl.openPromise(path, { lazyEntries: true, autoClose: true, validateEntrySizes: true });
  const files = new Map<string, Buffer>();
  let count = 0;
  try {
    for await (const entry of zip.eachEntry()) {
      count += 1;
      if (wanted && !wanted.has(entry.fileName)) continue;
      const chunks: Buffer[] = [];
      for await (const chunk of await zip.openReadStreamPromise(entry)) chunks.push(chunk as Buffer);
      files.set(entry.fileName, Buffer.concat(chunks));
    }
  } finally {
    zip.close();
  }
  return { count, files };
}

test("a zip written file by file reads back whole: compressible, incompressible and empty files, nested and non-ASCII names", async (t) => {
  const path = join(await scratch(t), "out.zip");
  const zip = await ZipFileWriter.create(path, { maxBytes: 10 * 1024 * 1024 });
  const text = Buffer.from("the same line again\n".repeat(5000), "utf8");
  const noise = randomBytes(4096);
  await zip.add("entries/ke_aaaaaaaaaaaa.md", text);
  await zip.add("mykg/mykg_sessions/2026-10-27T03-33-47/output/nodes.jsonl", noise);
  await zip.add("vacío.json", Buffer.alloc(0));
  await assert.rejects(zip.add("vacío.json", Buffer.from("again")), /already holds/);
  const bytes = await zip.finish();
  assert.equal((await stat(path)).size, bytes);
  assert.ok(bytes < text.length / 10, "the text was deflated");
  const { files } = await read(path);
  assert.deepEqual([...files.keys()], ["entries/ke_aaaaaaaaaaaa.md", "mykg/mykg_sessions/2026-10-27T03-33-47/output/nodes.jsonl", "vacío.json"]);
  assert.ok(files.get("entries/ke_aaaaaaaaaaaa.md")!.equals(text));
  assert.ok(files.get("mykg/mykg_sessions/2026-10-27T03-33-47/output/nodes.jsonl")!.equals(noise));
  assert.equal(files.get("vacío.json")!.length, 0);
});

test("a zip of more files than the plain format counts (65,535) still reads back, last file included", async (t) => {
  const path = join(await scratch(t), "many.zip");
  const zip = await ZipFileWriter.create(path, { maxBytes: 64 * 1024 * 1024 });
  const total = 66_000;
  for (let i = 0; i < total; i += 1) await zip.add(`inbox/${i}.done`, i === total - 1 ? Buffer.from("last") : Buffer.alloc(0));
  await zip.finish();
  const last = `inbox/${total - 1}.done`;
  const { count, files } = await read(path, new Set([last]));
  assert.equal(count, total);
  assert.equal(files.get(last)!.toString("utf8"), "last");
});

test("a zip that would pass its ceiling refuses the file that takes it there, and the finished zip never weighs more", async (t) => {
  const dir = await scratch(t);
  const tight = await ZipFileWriter.create(join(dir, "tight.zip"), { maxBytes: 1200 });
  const noise = randomBytes(500);
  await tight.add("a.bin", noise);
  await assert.rejects(tight.add("b.bin", noise), (error) => error instanceof ZipTooLargeError && error.maxBytes === 1200);
  await tight.abort();
  // One file fits under the same ceiling, end records included.
  const fits = await ZipFileWriter.create(join(dir, "fits.zip"), { maxBytes: 1200 });
  await fits.add("a.bin", noise);
  assert.ok((await fits.finish()) <= 1200);
});

test("many files at once (read from disk or given) land between files added one by one, in order, and read back whole; a file gone meanwhile is skipped", async (t) => {
  const dir = await scratch(t);
  const path = join(dir, "batch.zip");
  const text = Buffer.from("una línea más\n".repeat(3000), "utf8");
  const noise = randomBytes(8192);
  await writeFile(join(dir, "text.md"), text);
  await writeFile(join(dir, "noise.bin"), noise);
  const zip = await ZipFileWriter.create(path, { maxBytes: 10 * 1024 * 1024 });
  await zip.add("first.json", Buffer.from("{}"));
  const many = Array.from({ length: 40 }, (_, i) => ({ name: `inbox/${String(i).padStart(2, "0")}.task.json`, data: Buffer.from(`{"task":${i}}`) }));
  await zip.addMany([
    { name: "entries/text.md", path: join(dir, "text.md") },
    { name: "gone.bin", path: join(dir, "not-there.bin") },
    { name: "noise.bin", path: join(dir, "noise.bin") },
    ...many,
    { name: "empty.json", data: new Uint8Array(0) }
  ]);
  await assert.rejects(zip.addMany([{ name: "noise.bin", data: Buffer.from("x") }]), /already holds/);
  await zip.add("orquester-export.json", Buffer.from("{\"last\":true}"));
  const bytes = await zip.finish();
  assert.equal((await stat(path)).size, bytes);
  const { files } = await read(path);
  assert.deepEqual([...files.keys()], ["first.json", "entries/text.md", "noise.bin", ...many.map((m) => m.name), "empty.json", "orquester-export.json"]);
  assert.ok(files.get("entries/text.md")!.equals(text));
  assert.ok(files.get("noise.bin")!.equals(noise));
  assert.equal(files.get("inbox/39.task.json")!.toString("utf8"), '{"task":39}');
  assert.equal(files.get("orquester-export.json")!.toString("utf8"), '{"last":true}');
});

test("many files at once refuse the one that would pass the ceiling", async (t) => {
  const dir = await scratch(t);
  const zip = await ZipFileWriter.create(join(dir, "tight.zip"), { maxBytes: 1200 });
  const noise = randomBytes(500);
  await assert.rejects(
    zip.addMany([
      { name: "a.bin", data: noise },
      { name: "b.bin", data: noise }
    ]),
    (error) => error instanceof ZipTooLargeError && error.maxBytes === 1200
  );
  await zip.abort();
});

test("a zip the disk has no room for fails wherever it is cut short: a file, many files at once, or the end records", async (t) => {
  // A process whose files may not grow past a few KiB: the write that crosses the limit is cut short without an error.
  const script = `import { randomBytes } from "node:crypto";
    import { ZipFileWriter } from ${JSON.stringify(new URL("./zip-writer.ts", import.meta.url).href)};
    const create = (name) => ZipFileWriter.create(process.argv[1] + "/" + name, { maxBytes: 1_000_000 });
    const failure = (write) => write.then(() => "written", (error) => error.message.split(":")[0]);
    const noise = randomBytes(10_000);
    const [one, many, end] = [await create("one.zip"), await create("many.zip"), await create("end.zip")];
    const answers = [await failure(one.add("a", noise)), await failure(many.addMany([{ name: "a", data: noise }]))];
    // Long names, so the end records alone cross the limit.
    for (let i = 10; i < 24; i += 1) await end.add(String(i).repeat(100), Buffer.alloc(0));
    console.log([...answers, await failure(end.finish())].join(" "));`;
  const dir = await scratch(t);
  const answer = await new Promise<string>((resolve, reject) => {
    execFile(
      "sh",
      ["-c", 'trap "" XFSZ; ulimit -f 12; exec "$0" --import tsx --input-type=module -e "$1" "$2"', process.execPath, script, dir],
      { env: { ...process.env, TSX_DISABLE_CACHE: "1" } },
      (error, stdout) => (error ? reject(error) : resolve(stdout.trim()))
    );
  });
  assert.equal(answer, "EFBIG EFBIG EFBIG");
});
