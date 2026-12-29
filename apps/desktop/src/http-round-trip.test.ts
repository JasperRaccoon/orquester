import assert from "node:assert/strict";
import { once } from "node:events";
import http from "node:http";
import type { AddressInfo } from "node:net";
import { test, type TestContext } from "node:test";

import { roundTrip } from "./http-round-trip";

async function serve(t: TestContext, handle: http.RequestListener): Promise<string> {
  const server = http.createServer(handle);
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => {
    server.closeAllConnections();
    server.close();
  });
  return `http://127.0.0.1:${(server.address() as AddressInfo).port}/`;
}

test("a round trip sends the body and answers the status and the exact bytes", async (t) => {
  const url = await serve(t, (req, res) => {
    res.writeHead(404);
    req.pipe(res);
  });
  const sent = new Uint8Array([0, 255, 128, 10]);
  const response = await roundTrip(http.request(url, { method: "POST" }), sent);
  assert.deepEqual([response.status, response.ok, new Uint8Array(response.body)], [404, false, sent]);
});

test("a response cut mid-body rejects", async (t) => {
  const url = await serve(t, (_req, res) => {
    res.writeHead(200, { "content-length": "100" });
    res.write("x", () => res.destroy());
  });
  await assert.rejects(roundTrip(http.request(url)), /closed before the whole response arrived/);
});

test("a request aborted mid-body rejects", async (t) => {
  const url = await serve(t, (_req, res) => {
    res.writeHead(200, { "content-length": "100" });
    res.write("x");
  });
  const req = http.request(url);
  req.on("response", (res) => res.once("data", () => req.destroy()));
  await assert.rejects(roundTrip(req), /closed before the whole response arrived/);
});
