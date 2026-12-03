/**
 * Knowledge Graph plugin — the graph file's zip writer (spec
 * docs/superpowers/specs/2026-12-03-knowledge-graph-export-import-design.md, "Constraints").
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
 * Regular files only (deflated; stored when that is not smaller), UTF-8 names, mode 0644; parent
 * directories are implied.
 */

import { open, type FileHandle } from "node:fs/promises";
import { promisify } from "node:util";
import { crc32, deflateRaw } from "node:zlib";

const deflate = promisify(deflateRaw);

/** The 4 GiB the format's plain (non-zip64) sizes and offsets hold; `maxBytes` is capped below it. */
const PLAIN_LIMIT = 0xffff_ffff;
const PLAIN_ENTRIES = 0xffff;

export class ZipTooLargeError extends Error {
  constructor(readonly maxBytes: number) {
    super(`The zip would be larger than ${maxBytes} bytes.`);
    this.name = "ZipTooLargeError";
  }
}

function dosDateTime(when: Date): { time: number; date: number } {
  const year = Math.min(Math.max(when.getFullYear(), 1980), 2107);
  return {
    time: (when.getHours() << 11) | (when.getMinutes() << 5) | (when.getSeconds() >> 1),
    date: ((year - 1980) << 9) | ((when.getMonth() + 1) << 5) | when.getDate()
  };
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
    private readonly maxBytes: number,
    private readonly stamp: { time: number; date: number }
  ) {}

  /** Creates `path` (it must not exist). `maxBytes`: the most the finished zip may weigh. */
  static async create(path: string, options: { maxBytes: number; when?: Date }): Promise<ZipFileWriter> {
    const file = await open(path, "wx", 0o600);
    return new ZipFileWriter(file, Math.min(options.maxBytes, PLAIN_LIMIT - 1), dosDateTime(options.when ?? new Date()));
  }

  /** Appends one file. `name` is its path in the zip (`a/b.txt`). */
  async add(name: string, data: Buffer): Promise<void> {
    if (this.closed) throw new Error("The zip is already finished.");
    if (this.names.has(name)) throw new Error(`The zip already holds "${name}".`);
    this.names.add(name);
    const nameBytes = Buffer.from(name, "utf8");
    if (nameBytes.length > 0xffff) throw new Error(`"${name.slice(0, 80)}…" is too long a name for a zip.`);
    const deflated = data.length > 0 ? await deflate(data) : data;
    const stored = deflated.length >= data.length;
    const body = stored ? data : deflated;
    const method = stored ? 0 : 8;
    const crc = crc32(data) >>> 0;

    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(0x0800, 6); // UTF-8 names
    local.writeUInt16LE(method, 8);
    local.writeUInt16LE(this.stamp.time, 10);
    local.writeUInt16LE(this.stamp.date, 12);
    local.writeUInt32LE(crc, 14);
    local.writeUInt32LE(body.length, 18);
    local.writeUInt32LE(data.length, 22);
    local.writeUInt16LE(nameBytes.length, 26);
    local.writeUInt16LE(0, 28);

    const central = Buffer.alloc(46);
    central.writeUInt32LE(0x02014b50, 0);
    central.writeUInt16LE((3 << 8) | 20, 4); // made by unix
    central.writeUInt16LE(20, 6);
    central.writeUInt16LE(0x0800, 8);
    central.writeUInt16LE(method, 10);
    central.writeUInt16LE(this.stamp.time, 12);
    central.writeUInt16LE(this.stamp.date, 14);
    central.writeUInt32LE(crc, 16);
    central.writeUInt32LE(body.length, 20);
    central.writeUInt32LE(data.length, 24);
    central.writeUInt16LE(nameBytes.length, 28);
    central.writeUInt16LE(0, 30);
    central.writeUInt16LE(0, 32);
    central.writeUInt16LE(0, 34);
    central.writeUInt16LE(0, 36);
    central.writeUInt32LE(((0o100000 | 0o644) << 16) >>> 0, 38); // a regular file
    central.writeUInt32LE(this.offset, 42);

    const record = Buffer.concat([local, nameBytes, body]);
    // The end records are counted too: the finished file never passes the limit.
    const tail = this.centralBytes + central.length + nameBytes.length + END_RECORDS_MAX;
    if (this.offset + record.length + tail > this.maxBytes) throw new ZipTooLargeError(this.maxBytes);
    await this.file.write(record, 0, record.length, this.offset);
    this.offset += record.length;
    this.centrals.push(central, nameBytes);
    this.centralBytes += central.length + nameBytes.length;
    this.entries += 1;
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
      await this.file.write(tail, 0, tail.length, this.offset);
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
const END_RECORDS_MAX = 22 + 56 + 20;
