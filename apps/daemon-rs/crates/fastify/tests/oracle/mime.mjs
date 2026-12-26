// The types `@fastify/send` answers with (`mime` 3), as `extension type` lines: node mime.mjs > ../../src/mime.txt
import { createRequire } from "node:module";
import { dirname } from "node:path";
import { fileURLToPath } from "node:url";
const here = dirname(fileURLToPath(import.meta.url));
const daemon = createRequire(`${here}/../../../../../daemon/package.json`);
const fastifyStatic = createRequire(daemon.resolve("@fastify/static"));
const send = createRequire(fastifyStatic.resolve("@fastify/send"));
const mime = send("mime");
for (const ext of Object.keys(mime._types).sort()) console.log(`${ext} ${mime._types[ext]}`);
