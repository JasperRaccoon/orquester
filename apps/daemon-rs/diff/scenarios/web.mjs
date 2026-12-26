import { join } from "node:path";
import { writeFiles } from "../lib/seed.mjs";

export default {
  name: "web",
  about: "the static web client: files, ranges, caching, the SPA fallback, embeds, the previous release's assets",
  async run(d) {
    const live = join(d.root, "web");
    const previous = join(d.root, "web-previous");
    writeFiles(live, {
      "index.html": "<!doctype html><title>Orquester</title><script type=module src=/assets/index-AbCd1234.js></script>\n",
      "assets/index-AbCd1234.js": "console.log(\"live\");\n",
      "assets/style-Zz99Yy88.css": "body{color:red}\n",
      "assets/logo.svg": "<svg xmlns=\"http://www.w3.org/2000/svg\"/>\n",
      "manifest.webmanifest": "{\"name\":\"Orquester\"}\n",
      "sw.js": "self.addEventListener('fetch',()=>{});\n",
      "build.json": "{\"commit\":\"0123456789abcdef0123456789abcdef01234567\"}\n",
      "embed/chat.js": "export default 1;\n",
      "embed/chunk-Qw12Er34.js": "export default 2;\n",
      "with space.txt": "space\n",
      ".hidden": "dot\n",
      "outside": { link: "/etc/hostname" }
    });
    writeFiles(previous, { "index.html": "old\n", "assets/index-OldOld00.js": "console.log(\"old\");\n", "assets/plain.js": "unhashed\n", "sw.js": "old sw\n" });
    await d.start({ env: { ORQUESTER_WEB_DIR: live, ORQUESTER_WEB_FALLBACK_DIR: previous } });
    await d.get("/api/info");
    const open = { auth: null };
    for (const path of ["/", "/index.html", "/assets/index-AbCd1234.js", "/assets/style-Zz99Yy88.css", "/assets/logo.svg", "/assets/index-OldOld00.js", "/assets/plain.js", "/assets/none-00000000.js", "/assets/", "/assets", "/manifest.webmanifest", "/sw.js", "/build.json", "/some/deep/client/route", "/with%20space.txt", "/.hidden", "/outside", "/../daemon.json", "/%2e%2e/app/daemon/daemon.json", "/..%2fapp%2fdaemon%2fdaemon.json", "/%zz", "/%00", "/index.html?x=1", "/embed/chat.js", "/embed/chunk-Qw12Er34.js", "/embed/missing.js", "/embed/", "/ws-desktop/x", "/health/x", "/eventsx", "/apix"]) await d.get(path, open);
    await d.call("OPTIONS", "/embed/chat.js", open);
    await d.call("OPTIONS", "/index.html", open);
    await d.call("HEAD", "/", open);
    await d.call("HEAD", "/assets/index-AbCd1234.js", open);
    await d.post("/index.html", {}, open);
    const etag = (await d.get("/assets/index-AbCd1234.js", { ...open, quiet: true })).headers;
    const conditional = (step, headers) => d.get("/assets/index-AbCd1234.js", { ...open, headers, step });
    await conditional("If-None-Match", { "if-none-match": etag.etag });
    await conditional("If-None-Match *", { "if-none-match": "*" });
    await conditional("If-None-Match another", { "if-none-match": "\"x\"" });
    await conditional("If-Modified-Since", { "if-modified-since": etag["last-modified"] });
    await conditional("If-Match fails", { "if-match": "\"x\"" });
    for (const range of ["bytes=0-3", "bytes=5-", "bytes=-4", "bytes=100-200", "bytes=0-1,3-4", "bytes=x", "lines=1-2"]) await conditional(`Range ${range}`, { range });
    await conditional("If-Range that matches", { range: "bytes=0-3", "if-range": etag.etag });
    await conditional("If-Range that does not", { range: "bytes=0-3", "if-range": "\"x\"" });
    await conditional("Accept-Encoding", { "accept-encoding": "gzip, br" });
    await d.get("/", { via: "unix" });
    await d.stop();
    d.recordLogs();
  }
};
