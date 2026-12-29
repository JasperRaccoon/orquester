/** The agent host's unix-socket API as a test calls it. */

import { request } from "node:http";

/** One JSON call with the host's bearer; an empty answer's body is null. */
export function callHost(
  host: { socketPath: string; token: string },
  method: string,
  path: string,
  body?: unknown
): Promise<{ status: number; body: unknown }> {
  return new Promise((resolve, reject) => {
    const payload = body === undefined ? undefined : JSON.stringify(body);
    const req = request(
      {
        socketPath: host.socketPath,
        method,
        path,
        headers: {
          authorization: `Bearer ${host.token}`,
          ...(payload !== undefined
            ? { "content-type": "application/json", "content-length": Buffer.byteLength(payload) }
            : {})
        }
      },
      (response) => {
        const chunks: Buffer[] = [];
        response.on("data", (chunk: Buffer) => chunks.push(chunk));
        response.on("end", () => {
          const text = Buffer.concat(chunks).toString("utf8");
          resolve({ status: response.statusCode ?? 0, body: text.length > 0 ? (JSON.parse(text) as unknown) : null });
        });
      }
    );
    req.on("error", reject);
    req.end(payload);
  });
}
