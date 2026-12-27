// `node contend.mjs <file> <times>`: adds one to the number in <file> under proper-lockfile's lock, <times> times.
// `node contend.mjs <file> hold`: takes the lock, says so, and lets go of it when stdin ends.
// `node contend.mjs <file> errors`: what the failures of the real file system read as.
import { createRequire } from "node:module";
import { readFileSync, writeFileSync } from "node:fs";
const require = createRequire(new URL("../../../../../daemon/package.json", import.meta.url));
const { lock, unlock, check } = require("proper-lockfile");
const [file, what] = process.argv.slice(2);
if (what === "hold") {
  const release = await lock(file);
  console.log("held");
  for await (const _ of process.stdin);
  await release();
} else if (what === "errors") {
  const told = (p) => p.then((v) => typeof v, (e) => [e.message, e.code, e.file ?? null]);
  const none = `${file}.none`;
  console.log(JSON.stringify([
    await told(lock(none)), await told(lock(`${file}/x`, { realpath: false })), await told(lock(`${none}/x`, { realpath: false })), await told(unlock(none)), await told(unlock(file)),
    await told(check(none)), await told(check(`${file}/x`, { realpath: false })), await told(check(file)), await told(lock(file, { lockfilePath: file })),
  ]));
} else {
  for (let n = Number(what); n > 0; n--) {
    const release = await lock(file, { retries: { retries: 20000, minTimeout: 1, maxTimeout: 3 } });
    writeFileSync(file, String(Number(readFileSync(file, "utf8")) + 1));
    await release();
  }
}
