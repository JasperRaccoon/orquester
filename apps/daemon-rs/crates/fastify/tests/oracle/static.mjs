// What @fastify/static answers, for a tree of files and options both written in the golden file: node static.mjs
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, unlinkSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { Fastify, exchange, fastifyStatic, here } from "./apps.mjs";

const at = 1_700_000_000.5;
const tree = {
  "live/index.html": "<h1>live</h1>", "live/assets/app.js": "console.log('app')", "live/assets/style.css": "body{}",
  "live/data.json": '{"a":1}', "live/map.js.map": "{}", "live/noext": "plain", "live/pic.PNG": "png", "live/a b/ñ.txt": "spaced", "live/100%.txt": "percent", "live/empty.txt": "", "live/.hidden/file.txt": "hidden", "live/.env": "SECRET",
  "live/docs/index.html": "docs", "live/bare/file.txt": "in bare", "live/long.txt": "0123456789".repeat(30), "live/font.woff2": "font", "live/site.webmanifest": "{}", "live/x.mjs": "export{}", "live/.": null,
  "fallback/index.html": "<h1>old</h1>", "fallback/assets/old.js": "old()", "fallback/assets/app.js": "shadowed", "fallback/secret.txt": "not allowed", "outside.txt": "outside"
};
const setups = {
  plain: { roots: ["live"] },
  fallback: { roots: ["live", "fallback"], allowed: true, headers: true, page: true },
  // The last: `setHeaders`, between the look at a file and its opening, removes it from the first root.
  vanishing: { roots: ["live", "fallback"], headers: true, vanishes: true }
};
const paths = {
  plain: ["/", "/index.html", "/assets/app.js", "/assets/style.css", "/data.json", "/map.js.map", "/noext", "/pic.PNG", "/a%20b/%C3%B1.txt", "/100%25.txt", "/100%.txt", "/empty.txt", "/.hidden/file.txt", "/.env", "/docs", "/docs/", "/bare", "/bare/", "/none", "/none/", "/noext/x", "/../outside.txt", "/%2e%2e/outside.txt", "/..%2foutside.txt", "/a/..%5c..%5coutside.txt", "/%00", "/font.woff2", "/site.webmanifest", "/x.mjs", "//index.html", "/./index.html", "/assets/../index.html", "/index.html?q=1", `/${"n".repeat(300)}`, "/link.txt"],
  fallback: ["/", "/assets/app.js", "/assets/old.js", "/secret.txt", "/docs", "/deep/page", "/data.json"],
  vanishing: ["/assets/app.js", "/data.json"]
};
const more = {
  plain: ["Range: bytes=0-9", "Range: bytes=290-", "Range: bytes=-5", "Range: bytes=-500", "Range: bytes=300-", "Range: bytes=5-2", "Range: bytes=0-0,2-3", "Range: bytes=0-4,5-9", "Range: bytes=a-b", "Range: lines=0-1", "Range: bytes=0-1000", "Range:  bytes=1-1", "Range: bytes=1", "Range: bytes= 1 - 2 ", "Range: bytes=,", "Range: bytes=1-2,x", "Range: bytes=9999-,0-1",
    "If-None-Match: ETAG", "If-None-Match: \"x\", ETAG", "If-None-Match: *", "If-None-Match: \"x\"", "If-None-Match: STRONG", "If-None-Match: ETAG\r\nCache-Control: no-cache", "If-None-Match: \"x\"\r\nIf-Modified-Since: Fri, 01 Jan 2100 00:00:00 GMT",
    "If-Modified-Since: Tue, 14 Nov 2023 22:13:20 GMT", "If-Modified-Since: Tue, 14 Nov 2023 22:13:19 GMT", "If-Modified-Since: nonsense", "If-Match: \"x\"", "If-Match: ETAG", "If-Match: *", "If-Unmodified-Since: Tue, 14 Nov 2023 22:13:19 GMT", "If-Unmodified-Since: Tue, 14 Nov 2023 22:13:20 GMT", "If-Unmodified-Since: x",
    "Range: bytes=0-1\r\nIf-Range: ETAG", "Range: bytes=0-1\r\nIf-Range: \"x\"", "Range: bytes=0-1\r\nIf-Range: Tue, 14 Nov 2023 22:13:20 GMT", "Range: bytes=0-1\r\nIf-Range: Tue, 14 Nov 2023 22:13:19 GMT", "Range: bytes=0-1\r\nIf-Range: x"].map((h) => ["/long.txt", h])
};

const root = mkdtempSync(join(tmpdir(), "static-"));
delete tree["live/."];
for (const [file, text] of Object.entries(tree)) {
  mkdirSync(dirname(join(root, file)), { recursive: true });
  writeFileSync(join(root, file), text);
  utimesSync(join(root, file), at, at);
}
symlinkSync("../outside.txt", join(root, "live/link.txt"));

const golden = { at, tree, setups: {} };
for (const [name, setup] of Object.entries(setups)) {
  const app = Fastify();
  const roots = setup.roots.map((r) => join(root, r));
  app.register(fastifyStatic, {
    root: roots.length === 1 ? roots[0] : roots,
    ...(setup.allowed ? { allowedPath: (pathname, r) => r !== roots[1] || pathname.startsWith("/assets/") } : {}),
    ...(setup.headers ? { setHeaders: (res, path) => { if (setup.vanishes && path.startsWith(roots[0])) unlinkSync(path); if (path.includes("/assets/")) res.setHeader("cache-control", "immutable"); } } : {})
  });
  if (setup.page) {
    app.setNotFoundHandler((request, reply) => {
      if (request.method !== "GET" || request.url.startsWith("/secret")) return reply.code(404).send({ code: "NOT_FOUND" });
      return reply.sendFile("index.html");
    });
  }
  await app.listen({ host: "127.0.0.1", port: 0 });
  const port = app.server.address().port;
  const wire = [];
  const asks = [...paths[name].flatMap((p) => [["GET", p], ["HEAD", p]]), ["POST", paths[name][0]], ...(more[name] ?? []).flatMap(([p, h]) => [["GET", p, h], ["HEAD", p, h]])];
  const etagOf = /etag: (.*)\r/.exec(await exchange(port, "GET /long.txt HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n"))?.[1] ?? "";
  for (const [method, path, header = ""] of asks) {
    const line = header.replace("ETAG", etagOf).replace("STRONG", etagOf.replace("W/", ""));
    const send = `${method} ${path} HTTP/1.1\r\nHost: a\r\n${line === "" ? "" : `${line}\r\n`}Connection: close\r\n\r\n`;
    wire.push({ send, got: (await exchange(port, send)).replaceAll(root, "ROOT") });
  }
  golden.setups[name] = { ...setup, wire };
  await app.close();
}
rmSync(root, { recursive: true });
writeFileSync(`${here}/../golden/static.json`, `${JSON.stringify(golden, null, 1)}\n`);
