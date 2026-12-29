import type { ClientRequest, IncomingHttpHeaders, OutgoingHttpHeaders } from "node:http";

/**
 * A bridged request body: JSON as a string, or an upload's raw bytes as the
 * ArrayBuffer the renderer cloned over IPC (Electron may deliver it as a
 * Uint8Array on the main side — both are accepted).
 */
export type BridgeBody = string | ArrayBuffer | Uint8Array;

export interface BytesResponse {
  status: number;
  ok: boolean;
  headers: IncomingHttpHeaders;
  body: ArrayBuffer;
}

/** Wire form of a bridged body — a binary body is wrapped without copying. */
function bodyToWire(body: BridgeBody): string | Buffer {
  if (typeof body === "string") return body;
  return ArrayBuffer.isView(body) ? Buffer.from(body.buffer, body.byteOffset, body.byteLength) : Buffer.from(body);
}

/**
 * A binary body is sent with an explicit Content-Length (JSON is chunked): the
 * daemon refuses an over-cap upload from the header alone, before reading a
 * single byte of it.
 */
export function headersForBody(headers: OutgoingHttpHeaders | undefined, body: BridgeBody | undefined): OutgoingHttpHeaders {
  const base = headers || {};
  if (body === undefined || typeof body === "string") return base;
  return { ...base, "content-length": String(body.byteLength) };
}

/** Send `body` (if any) on `req` and collect the whole answer; rejects when the request fails or its answer is cut. */
export function roundTrip(req: ClientRequest, body?: BridgeBody): Promise<BytesResponse> {
  return new Promise((resolve, reject) => {
    req.on("error", reject);
    req.on("response", (res) => {
      const chunks: Buffer[] = [];
      res.on("data", (chunk: Buffer) => chunks.push(chunk));
      res.on("end", () => {
        const status = res.statusCode ?? 0;
        const bytes = Buffer.concat(chunks);
        resolve({
          status,
          ok: status >= 200 && status < 300,
          headers: res.headers,
          body: bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer
        });
      });
      // A response cut mid-body, or a request destroyed there, emits only `close`; after `end` this changes nothing.
      res.on("close", () => reject(new Error("The connection closed before the whole response arrived.")));
    });
    if (body !== undefined) {
      const wire = bodyToWire(body);
      if (wire.length > 0) req.write(wire);
    }
    req.end();
  });
}
