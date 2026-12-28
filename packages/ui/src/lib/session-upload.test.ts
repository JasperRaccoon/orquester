import assert from "node:assert/strict";
import { it } from "node:test";

import type { ApiClient } from "./api-client";
import { MAX_UPLOAD_BYTES, uploadFilesToSession, type UploadStatus } from "./session-upload.ts";

it("a batch with a file over the cap uploads the others and ends saying what it skipped", async () => {
  const inputs: string[] = [];
  const api = {
    uploadSessionFile: async (_id: string, file: { name: string }) => ({ path: `/up/${file.name}` }),
    sendSessionInput: async (_id: string, data: string) => void inputs.push(data)
  } as unknown as ApiClient;
  const files = [
    { name: "big.bin", size: MAX_UPLOAD_BYTES + 1 },
    { name: "small.txt", size: 3 }
  ] as File[];
  let shown: UploadStatus | null = null;
  await uploadFilesToSession(api, "s1", files, { onStatus: (status) => (shown = status) });
  assert.equal(inputs.length, 1);
  assert.match(inputs[0]!, /\/up\/small\.txt/);
  assert.equal((shown as UploadStatus | null)?.kind, "skipped");
});
