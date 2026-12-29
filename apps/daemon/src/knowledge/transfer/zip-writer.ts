/**
 * Knowledge Graph plugin — the graph
 * file's zip writer.
 *
 * A graph is tens of files per entry, so its file passes what the Agent Profile export's in-memory
 * writer (`session-profiles/files.ts` `buildZip`) can hold: this one appends each file to the zip
 * on disk as it is added (one file in memory at a time) and writes the zip64 end records when there
 * are more than 65,535 entries, which `yauzl` (the importer's reader) reads.
 *
 * Its ceiling is `maxBytes` for the whole zip, far below 4 GiB (an import takes at most the shared
 * upload limit), so no entry needs a zip64 size or offset and none is written. Past it,
 * {@link ZipFileWriter.add} throws {@link ZipTooLargeError}.
 *
 * Regular files only (deflated at {@link ZIP_DEFLATE_LEVEL}; stored when that is not smaller), UTF-8
 * names, mode 0644; parent directories are implied.
 *
 * **Many files at once off the event loop** ({@link ZipFileWriter.addMany}): a graph's file is tens
 * of thousands of files, and one by one each needs several turns of the daemon's event loop, so a
 * busy daemon took half an hour for what disk and zlib do in seconds. `addMany` hands the list to a
 * worker thread (`zip-pack-worker.ts`) that reads and deflates them several at a time and writes
 * their records straight into the zip, in order; only the central directory comes back.
 */

import { open, type FileHandle } from "node:fs/promises";
import { promisify } from "node:util";
import { deflateRaw } from "node:zlib";

import { startTsWorker } from "../../ts-worker.ts";
import { dosDateTime, zipEntryRecords, type ZipStamp } from "../../zip-records.ts";

const deflate = promisify(deflateRaw);

/** zlib's level for every entry: JSON and Markdown deflate nearly as small as at the default 6, several times faster. */
export const ZIP_DEFLATE_LEVEL = 3;

/** One file for {@link ZipFileWriter.addMany}: its name in the zip, and its bytes or the path to read them from. */
export type ZipItem = { name: string; path: string } | { name: string; data: Uint8Array };

/** Main thread -> `zip-pack-worker.ts`: append `items` to the zip at `path` from `offset`. */
export interface ZipPackRequest {
  path: string;
  offset: number;
  /** The central directory's size so far (the ceiling counts it). */
  centralBytes: number;
  maxBytes: number;
  stamp: ZipStamp;
  level: number;
  items: ZipItem[];
}

/** `zip-pack-worker.ts` -> main thread. `centrals`: the added entries' central records, in order. A file gone meanwhile is skipped. */
export type ZipPackReply = { ok: true; offset: number; centrals: Uint8Array; entries: number } | { ok: false; tooLarge: boolean; error: string };

/** A worker's answer to its one request, or how it ended without one; the worker is then ended. `name`: the worker, for the message. */
export async function askWorker<Reply>(module: URL, request: unknown, name: string): Promise<Reply> {
  const worker = startTsWorker(module);
  try {
    return await new Promise<Reply>((resolve, reject) => {
      worker.once("message", resolve);
      worker.once("error", reject);
      worker.once("exit", (code) => reject(new Error(`The ${name} worker stopped (exit ${code}).`)));
      worker.postMessage(request);
    });
  } finally {
    void worker.terminate();
  }
}

async function packInWorker(request: ZipPackRequest): Promise<Extract<ZipPackReply, { ok: true }>> {
  const reply = await askWorker<ZipPackReply>(new URL("./zip-pack-worker.ts", import.meta.url), request, "zip");
  if (reply.ok) return reply;
  throw reply.tooLarge ? new ZipTooLargeError(request.maxBytes) : new Error(reply.error);
}

/** Writes all of `data` at `position`: one write may take only a part of it (a nearly full disk) without an error. */
export async function writeAllAt(file: FileHandle, data: Buffer, position: number): Promise<void> {
  for (let done = 0; done < data.length; ) done += (await file.write(data, done, data.length - done, position + done)).bytesWritten;
}

/** The 4 GiB the format's plain (non-zip64) sizes and offsets hold; `maxBytes` is capped below it. */
const PLAIN_LIMIT = 0xffff_ffff;
const PLAIN_ENTRIES = 0xffff;

export class ZipTooLargeError extends Error {
  constructor(readonly maxBytes: number) {
    super(`The zip would be larger than ${maxBytes} bytes.`);
    this.name = "ZipTooLargeError";
  }
}

export class ZipFileWriter {
  private readonly centrals: Buffer[] = [];
  private readonly names = new Set<string>();
  private centralBytes = 0;
  private offset = 0;
  private entries = 0;
  private closed = false;

  private constructor(
    private readonly file: FileHandle,
    private readonly path: string,
    private readonly maxBytes: number,
    private readonly stamp: ZipStamp
  ) {}

  /** Creates `path` (it must not exist). `maxBytes`: the most the finished zip may weigh. */
  static async create(path: string, options: { maxBytes: number; when?: Date }): Promise<ZipFileWriter> {
    const file = await open(path, "wx", 0o600);
    return new ZipFileWriter(file, path, Math.min(options.maxBytes, PLAIN_LIMIT - 1), dosDateTime(options.when ?? new Date()));
  }

  /** Appends one file. `name` is its path in the zip (`a/b.txt`). */
  async add(name: string, data: Buffer): Promise<void> {
    if (this.closed) throw new Error("The zip is already finished.");
    if (this.names.has(name)) throw new Error(`The zip already holds "${name}".`);
    this.names.add(name);
    const deflated = data.length > 0 ? await deflate(data, { level: ZIP_DEFLATE_LEVEL }) : data;
    const { record, central } = zipEntryRecords(name, data, deflated, this.offset, this.stamp);
    // The end records are counted too: the finished file never passes the limit.
    const tail = this.centralBytes + central.length + END_RECORDS_MAX;
    if (this.offset + record.length + tail > this.maxBytes) throw new ZipTooLargeError(this.maxBytes);
    await writeAllAt(this.file, record, this.offset);
    this.offset += record.length;
    this.centrals.push(central);
    this.centralBytes += central.length;
    this.entries += 1;
  }

  /**
   * Appends many files at once, in a worker thread (see the module header): read (a `path`) and
   * deflated several at a time, written in the order given. A `path` gone meanwhile is skipped.
   */
  async addMany(items: readonly ZipItem[]): Promise<void> {
    if (this.closed) throw new Error("The zip is already finished.");
    for (const item of items) {
      if (this.names.has(item.name)) throw new Error(`The zip already holds "${item.name}".`);
      this.names.add(item.name);
    }
    if (items.length === 0) return;
    const reply = await packInWorker({
      path: this.path,
      offset: this.offset,
      centralBytes: this.centralBytes,
      maxBytes: this.maxBytes,
      stamp: this.stamp,
      level: ZIP_DEFLATE_LEVEL,
      items: [...items]
    });
    const centrals = Buffer.from(reply.centrals.buffer, reply.centrals.byteOffset, reply.centrals.byteLength);
    this.offset = reply.offset;
    this.centrals.push(centrals);
    this.centralBytes += centrals.length;
    this.entries += reply.entries;
  }

  /** Writes the central directory and closes the file; answers its size. */
  async finish(): Promise<number> {
    if (this.closed) throw new Error("The zip is already finished.");
    this.closed = true;
    try {
      const directory = Buffer.concat(this.centrals);
      const directoryOffset = this.offset;
      const zip64 = this.entries > PLAIN_ENTRIES;
      const parts: Buffer[] = [directory];
      if (zip64) {
        const record = Buffer.alloc(56);
        record.writeUInt32LE(0x06064b50, 0);
        record.writeBigUInt64LE(44n, 4); // the size of the rest of this record
        record.writeUInt16LE((3 << 8) | 45, 12);
        record.writeUInt16LE(45, 14);
        record.writeUInt32LE(0, 16);
        record.writeUInt32LE(0, 20);
        record.writeBigUInt64LE(BigInt(this.entries), 24);
        record.writeBigUInt64LE(BigInt(this.entries), 32);
        record.writeBigUInt64LE(BigInt(directory.length), 40);
        record.writeBigUInt64LE(BigInt(directoryOffset), 48);
        const locator = Buffer.alloc(20);
        locator.writeUInt32LE(0x07064b50, 0);
        locator.writeUInt32LE(0, 4);
        locator.writeBigUInt64LE(BigInt(directoryOffset + directory.length), 8);
        locator.writeUInt32LE(1, 16);
        parts.push(record, locator);
      }
      const end = Buffer.alloc(22);
      end.writeUInt32LE(0x06054b50, 0);
      end.writeUInt16LE(0, 4);
      end.writeUInt16LE(0, 6);
      end.writeUInt16LE(zip64 ? PLAIN_ENTRIES : this.entries, 8);
      end.writeUInt16LE(zip64 ? PLAIN_ENTRIES : this.entries, 10);
      end.writeUInt32LE(directory.length, 12);
      end.writeUInt32LE(directoryOffset, 16);
      end.writeUInt16LE(0, 20);
      parts.push(end);
      const tail = Buffer.concat(parts);
      await writeAllAt(this.file, tail, this.offset);
      this.offset += tail.length;
      return this.offset;
    } finally {
      await this.file.close();
    }
  }

  /** Closes the file without finishing it (the caller removes it). */
  async abort(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    await this.file.close().catch(() => undefined);
  }
}

/** The end of central directory record, with the zip64 record and locator. */
export const END_RECORDS_MAX = 22 + 56 + 20;
