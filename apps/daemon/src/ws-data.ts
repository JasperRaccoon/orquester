/** What the daemon's WebSocket ends read alike: a received message's bytes and the `?token=` of the upgrade. */

import type { RawData } from "ws";

export function toBuffer(data: RawData): Buffer {
  if (Buffer.isBuffer(data)) return data;
  return Array.isArray(data) ? Buffer.concat(data) : Buffer.from(data);
}

/** The `token` of a parsed query string, when it is one string. */
export function tokenOf(query: unknown): string | undefined {
  const token = (query as { token?: unknown } | undefined)?.token;
  return typeof token === "string" ? token : undefined;
}
