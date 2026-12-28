import assert from "node:assert/strict";
import { mock, test } from "node:test";

import { ApiClient, ApiError, WorkflowApiError } from "./api-client.ts";
import type { StreamHandlers, TransportRequest } from "./transporter.ts";

test("WorkflowApiError reads an INVALID_INPUT refusal's input errors, entry by entry", () => {
  const body = {
    error: {
      code: "INVALID_INPUT",
      message: "The input does not fit",
      inputErrors: [{ input: "env", message: "input `env` is required" }, { message: "whole input" }, { input: 3, message: "kept without input" }, { input: "x" }, "junk", null]
    }
  };
  const error = new WorkflowApiError(400, "POST", "/api/workflows/w/run", {}, body);
  assert.equal(error.code, "INVALID_INPUT");
  assert.deepEqual(error.inputErrors, [{ input: "env", message: "input `env` is required" }, { message: "whole input" }, { message: "kept without input" }]);
  assert.deepEqual(new WorkflowApiError(400, "POST", "/x", {}, { error: { code: "INVALID_WORKFLOW", message: "x" } }).inputErrors, []);
});

test("storage downloads hide the path from URL filters and keep the daemon's refusal", async () => {
  const path = "/srv/ads/banner_300x250.jpg";
  const sent: TransportRequest[] = [];
  const refusal = { code: "STORAGE_FORBIDDEN", message: "It is a secret." };
  const transporter = (kind: string) => ({
    kind,
    request: async () => {
      throw new Error("not under test");
    },
    requestBytes: async (req: TransportRequest) => {
      sent.push(req);
      return { status: 403, ok: false, data: new TextEncoder().encode(JSON.stringify(refusal)).buffer as ArrayBuffer };
    },
    openStream: () => ({ close() {} })
  });

  const web = new ApiClient({ id: "c", endpoint: "http://daemon", password: "" } as never, transporter("http") as never);
  const url = web.buildStorageDownloadUrl(path)!;
  assert.ok(!decodeURIComponent(url).includes("banner"), url);

  const desktop = new ApiClient({ id: "c", endpoint: "", password: "" } as never, transporter("unix") as never);
  await assert.rejects(desktop.downloadStorageBytes(path), (error: unknown) => {
    assert.ok(error instanceof ApiError);
    assert.deepEqual(error.body, refusal);
    return true;
  });
  assert.ok(!JSON.stringify(sent[0]!.query).includes("banner"));
});

test("a file preview and the logs read as bytes show the daemon's own refusal", async () => {
  const message = "File exceeds the 100 MB preview limit.";
  const api = new ApiClient({ id: "c", endpoint: "http://daemon", password: "" } as never, {
    kind: "http",
    requestBytes: async () => ({
      status: 413,
      ok: false,
      data: new TextEncoder().encode(JSON.stringify({ code: "FS_TOO_LARGE", message })).buffer as ArrayBuffer
    })
  } as never);
  for (const read of [api.readFileBytes("/big"), api.boxSetupLog("b"), api.desktopAppLog("d", "a")]) {
    await assert.rejects(read, (error: unknown) => error instanceof ApiError && error.serverMessage === message);
  }
});

test("a daemon event the app fails to apply is logged and the next ones still arrive", () => {
  const logged = mock.method(console, "error", () => undefined);
  try {
    const api = new ApiClient({ id: "c", endpoint: "http://daemon", password: "" } as never, {
      kind: "http",
      openStream: (_path: string, handlers: StreamHandlers) => {
        handlers.onData('{"id":"1"}\nnot json\n{"id":"2"}\n');
        return { close() {} };
      }
    } as never);
    const failure = new Error("bad event");
    const seen: string[] = [];
    api.openEvents((event) => {
      seen.push(event.id);
      if (event.id === "1") throw failure;
    });
    assert.deepEqual(seen, ["1", "2"]);
    assert.equal(logged.mock.callCount(), 1);
    assert.ok((logged.mock.calls[0]!.arguments as unknown[]).includes(failure));
  } finally {
    logged.mock.restore();
  }
});
