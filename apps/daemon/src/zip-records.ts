/** One entry's records in a `.zip`, for the in-memory writer (`session-profiles/files.ts`) and the one on disk (`knowledge/transfer/zip-writer.ts`). */

import { crc32 } from "node:zlib";
import { excerpt } from "./error-text.ts";

/** The DOS date and time every entry carries. */
export interface ZipStamp {
  time: number;
  date: number;
}

/** MS-DOS time and date of `when` (local time, 2-second resolution; the format holds the years 1980 to 2107). */
export function dosDateTime(when: Date): ZipStamp {
  const year = Math.min(Math.max(when.getFullYear(), 1980), 2107);
  return {
    time: (when.getHours() << 11) | (when.getMinutes() << 5) | (when.getSeconds() >> 1),
    date: ((year - 1980) << 9) | ((when.getMonth() + 1) << 5) | when.getDate()
  };
}

/**
 * One entry's records: the local one (header, name, body) written at `offset`, and the central
 * directory one (header, name). `deflated`: `data` deflated (stored instead when not smaller). A
 * regular file with the permission bits of `mode`.
 */
export function zipEntryRecords(name: string, data: Buffer, deflated: Buffer, offset: number, stamp: ZipStamp, mode = 0o644): { record: Buffer; central: Buffer } {
  const nameBytes = Buffer.from(name, "utf8");
  if (nameBytes.length > 0xffff) throw new Error(`"${excerpt(name, 80)}" is too long a name for a zip.`);
  const stored = deflated.length >= data.length;
  const body = stored ? data : deflated;
  const method = stored ? 0 : 8;
  const crc = crc32(data) >>> 0;

  const local = Buffer.alloc(30);
  local.writeUInt32LE(0x04034b50, 0);
  local.writeUInt16LE(20, 4);
  local.writeUInt16LE(0x0800, 6); // UTF-8 names
  local.writeUInt16LE(method, 8);
  local.writeUInt16LE(stamp.time, 10);
  local.writeUInt16LE(stamp.date, 12);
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
  central.writeUInt16LE(stamp.time, 12);
  central.writeUInt16LE(stamp.date, 14);
  central.writeUInt32LE(crc, 16);
  central.writeUInt32LE(body.length, 20);
  central.writeUInt32LE(data.length, 24);
  central.writeUInt16LE(nameBytes.length, 28);
  central.writeUInt16LE(0, 30);
  central.writeUInt16LE(0, 32);
  central.writeUInt16LE(0, 34);
  central.writeUInt16LE(0, 36);
  central.writeUInt32LE(((0o100000 | (mode & 0o777)) << 16) >>> 0, 38); // a regular file
  central.writeUInt32LE(offset, 42);
  return { record: Buffer.concat([local, nameBytes, body]), central: Buffer.concat([central, nameBytes]) };
}
