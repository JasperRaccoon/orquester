/** Wire bytes an X server sends, for the X11 and automation tests. */

/** A 32-byte-header reply: bytes 8…31 from `fields`, then `extra` (length in 4-byte units at 4). */
export function replyFixture(sequence: number, byte1 = 0, fields: Buffer = Buffer.alloc(0), extra: Buffer = Buffer.alloc(0)): Buffer {
  const buf = Buffer.alloc(32 + extra.length);
  buf.writeUInt8(1, 0);
  buf.writeUInt8(byte1, 1);
  buf.writeUInt16LE(sequence & 0xffff, 2);
  buf.writeUInt32LE(extra.length / 4, 4);
  fields.copy(buf, 8);
  extra.copy(buf, 32);
  return buf;
}
