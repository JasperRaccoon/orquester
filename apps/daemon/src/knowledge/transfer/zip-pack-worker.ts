/**
 * The zip writer's worker (`zip-writer.ts` `ZipFileWriter.addMany` starts one per call): reads and
 * deflates the files {@link BATCH} at a time (zlib runs on libuv's pool, so a batch deflates in
 * parallel), then writes the batch's records into the zip at the next offsets in one write, in the
 * order given. Answers the new offset and the central directory records; the main thread only
 * writes the end of the zip. It runs with tsx registered (`ts-worker.ts`) and imports only
 * `zip-writer.ts`, `zip-records.ts` and Node built-ins.
 */

import { open, readFile } from "node:fs/promises";
import { promisify } from "node:util";
import { deflateRaw } from "node:zlib";
import { parentPort } from "node:worker_threads";

import { zipEntryRecords } from "../../zip-records.ts";
import { END_RECORDS_MAX, type ZipPackReply, type ZipPackRequest } from "./zip-writer.ts";

const port = parentPort;
if (!port) throw new Error("zip-pack-worker.ts runs only as a worker thread");

const deflate = promisify(deflateRaw);
/** Files read and deflated at once. */
const BATCH = 16;

class TooLarge extends Error {}

async function pack(request: ZipPackRequest): Promise<Extract<ZipPackReply, { ok: true }>> {
  const file = await open(request.path, "r+");
  let offset = request.offset;
  let centralBytes = request.centralBytes;
  const centrals: Buffer[] = [];
  try {
    for (let start = 0; start < request.items.length; start += BATCH) {
      const prepared = await Promise.all(
        request.items.slice(start, start + BATCH).map(async (item) => {
          let data: Buffer;
          if ("data" in item) {
            data = Buffer.from(item.data.buffer, item.data.byteOffset, item.data.byteLength);
          } else {
            try {
              data = await readFile(item.path);
            } catch (error) {
              // Gone since it was listed: as if it had never been there.
              if ((error as NodeJS.ErrnoException).code === "ENOENT") return null;
              throw error;
            }
          }
          const deflated = data.length > 0 ? await deflate(data, { level: request.level }) : data;
          return { name: item.name, data, deflated };
        })
      );
      const records: Buffer[] = [];
      let written = 0;
      for (const entry of prepared) {
        if (!entry) continue;
        const { record, central } = zipEntryRecords(entry.name, entry.data, entry.deflated, offset + written, request.stamp);
        // The end records are counted too: the finished file never passes the limit.
        if (offset + written + record.length + centralBytes + central.length + END_RECORDS_MAX > request.maxBytes) throw new TooLarge();
        records.push(record);
        centrals.push(central);
        written += record.length;
        centralBytes += central.length;
      }
      if (written > 0) {
        const batch = Buffer.concat(records);
        await file.write(batch, 0, batch.length, offset);
        offset += written;
      }
    }
  } finally {
    await file.close();
  }
  // An ArrayBuffer of its own (a small concat may sit in Buffer's shared pool), so it can be transferred.
  const all = new Uint8Array(centralBytes - request.centralBytes);
  let at = 0;
  for (const central of centrals) {
    all.set(central, at);
    at += central.length;
  }
  return { ok: true, offset, centrals: all, entries: centrals.length };
}

port.once("message", (request: ZipPackRequest) => {
  pack(request).then(
    (reply) => port.postMessage(reply, [reply.centrals.buffer as ArrayBuffer]),
    (error: unknown) =>
      port.postMessage({
        ok: false,
        tooLarge: error instanceof TooLarge,
        error: error instanceof Error ? error.message : String(error)
      } satisfies ZipPackReply)
  );
});
