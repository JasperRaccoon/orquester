import assert from "node:assert/strict";
import { describe, it } from "node:test";

import { FetchHttpClient } from "./http-client";

/** A fetch answering `chunks` as a streamed body, with `length` as its Content-Length (none when null). */
function streaming(chunks: Uint8Array[], length: number | null): typeof fetch {
  return (async () =>
    new Response(
      new ReadableStream<Uint8Array>({
        start(controller) {
          for (const chunk of chunks) controller.enqueue(chunk);
          controller.close();
        }
      }),
      { status: 200, headers: length === null ? {} : { "content-length": String(length) } }
    )) as typeof fetch;
}

describe("FetchHttpClient.sendBytes", () => {
  it("reports a download chunk by chunk against its Content-Length, and the bytes arrive whole", async () => {
    const chunks = [new Uint8Array([1, 2, 3]), new Uint8Array([4, 5]), new Uint8Array([6])];
    const seen: Array<[number, number | null]> = [];
    const response = await new FetchHttpClient(streaming(chunks, 6)).sendBytes({ url: "http://d/x", method: "GET", onDownloadProgress: (received, total) => seen.push([received, total]) });
    assert.deepEqual([...new Uint8Array(await response.bytes())], [1, 2, 3, 4, 5, 6]);
    assert.deepEqual(seen, [
      [0, 6],
      [3, 6],
      [5, 6],
      [6, 6]
    ]);
  });

  it("reports the bytes so far with no total when the server sends no length", async () => {
    const seen: Array<[number, number | null]> = [];
    const response = await new FetchHttpClient(streaming([new Uint8Array([7, 8])], null)).sendBytes({ url: "http://d/x", method: "GET", onDownloadProgress: (received, total) => seen.push([received, total]) });
    assert.equal((await response.bytes()).byteLength, 2);
    assert.deepEqual(seen.at(-1), [2, null]);
  });
});
