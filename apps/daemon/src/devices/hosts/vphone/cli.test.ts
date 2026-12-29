import assert from "node:assert/strict";
import test from "node:test";

import { runInBox } from "./cli.ts";
import { FakeMacLink } from "./testing.ts";

test("a character split over two chunks of one stream reaches onLine whole, whatever the other stream prints between", async (t) => {
  const mac = new FakeMacLink();
  t.after(() => mac.close());
  const lines: string[] = [];
  let ready!: () => void;
  const started = new Promise<void>((resolve) => (ready = resolve));
  const run = runInBox(mac, "vphone-cli", ["vm", "launch", "orq-a"], {
    onLine: (line) => {
      lines.push(line);
      if (line.startsWith("[api] send it as")) ready();
    }
  });
  await started;
  lines.length = 0;

  const { stdout, stderr } = mac.launches[0]!;
  stdout.write(Buffer.from([0x61, 0xe2, 0x80]));
  stderr.write("warning\n");
  stdout.write(Buffer.from([0xa6, 0x0a, 0x62]));
  mac.launches[0]!.finish(0, null);
  assert.equal((await run).exitCode, 0);
  assert.deepEqual(lines, ["warning", "a\u2026", "b"]);
});
