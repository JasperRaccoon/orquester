import { join } from "node:path";
import { git, q, seedProject, writeFiles } from "../lib/seed.mjs";

export default [
  {
    name: "workspaces",
    about: "workspaces and projects: create, list, archive, delete, clone refusals, recents, cascades",
    async run(d) {
      seedProject(d);
      seedProject(d, { project: "plain", repo: false });
      writeFiles(d.workspaces, { "loose-file.txt": "not a workspace\n", ".hidden/x/y": "hidden\n", "acme/file-in-workspace": "x\n" });
      // A meta file another version wrote: unknown fields and a workspace that is gone.
      d.seed("workspaces.json", { version: 1, future: { a: 1 }, workspaces: [{ name: "acme", createdAt: "2024-01-02T03:04:05.006Z", color: "red" }, { name: "gone", createdAt: "2024-01-02T03:04:05.006Z", isArchived: true, archivedProjects: ["x"] }] });
      await d.start();
      await d.events();
      await d.get("/api/workspaces");
      await d.get("/api/workspaces/acme/projects");
      await d.get("/api/workspaces/none/projects");
      for (const body of [{ name: "beta" }, { name: "" }, {}, { name: "a/b" }, { name: ".." }, { name: ".dot" }, { name: "con espacio ñ" }, { name: "x".repeat(300) }, { name: 5 }, { name: "beta" }, { name: "trailing " }, { name: "with-account", gitAccountId: "nope" }]) await d.post("/api/workspaces", body, { step: `create workspace ${JSON.stringify(body).slice(0, 60)}` });
      await d.put("/api/workspaces/beta", { isArchived: true });
      await d.put("/api/workspaces/beta", { isArchived: "yes" });
      await d.put("/api/workspaces/none", { isArchived: true });
      await d.post("/api/workspaces", { name: "beta" }, { step: "creating an archived workspace again" });
      const projects = "/api/workspaces/beta/projects";
      for (const body of [{ name: "one" }, { name: "one" }, { name: "../up" }, {}, { name: "two", source: "empty" }, { source: "clone", url: "https://example.invalid/a/b.git" }, { source: "nope", name: "x" }, { name: "boxed", location: { kind: "box" } }, { name: "boxed", location: { kind: "box", providerId: "hetzner" } }, { name: "hosted", location: { kind: "host" } }]) await d.post(projects, body, { step: `create project ${JSON.stringify(body)}` });
      await d.post("/api/workspaces/acme/projects", { name: "demo" }, { step: "a project that is not empty" });
      await d.post("/api/workspaces/fresh/projects", { name: "first" }, { step: "a project of a workspace that does not exist" });
      await d.put(`${projects}/one`, { isArchived: true });
      await d.put(`${projects}/one`, {});
      await d.put(`${projects}/none`, { isArchived: true });
      await d.get(projects);
      await d.get("/api/workspaces");
      await d.post("/api/projects/recent", { path: join(d.workspaces, "acme/demo") });
      await d.post("/api/projects/recent", { path: join(d.workspaces, "beta/two") });
      await d.post("/api/projects/recent", { path: "/etc" });
      await d.post("/api/projects/recent", {});
      await d.post("/api/projects/recent", { path: join(d.workspaces, "acme/demo") }, { step: "the first project again" });
      await d.get("/api/projects/recent");
      await d.put("/api/workspaces/acme/projects/demo", { isArchived: true });
      await d.get("/api/projects/recent", { step: "recents with an archived project" });
      await d.post("/api/todos", { scope: "project", refKey: join(d.workspaces, "beta/two"), name: "goes with it" });
      await d.delete("/api/workspaces/beta/projects/two");
      await d.delete("/api/workspaces/beta/projects/two", { step: "deleting it again" });
      await d.delete("/api/workspaces/beta/projects/..%2F..");
      await d.get(`/api/todos?scope=project&refKey=${q(join(d.workspaces, "beta/two"))}`);
      await d.delete("/api/workspaces/beta");
      await d.delete("/api/workspaces/beta", { step: "deleting the workspace again" });
      await d.get("/api/workspaces", { step: "workspaces at the end" });
      await d.get("/api/projects/recent", { step: "recents at the end" });
      d.recordEvents("events");
      await d.stop();
      d.recordAppdir();
      d.recordTree("workspaces on disk", d.workspaces, { skip: (path) => path.startsWith("acme/demo/.git/") });
      d.recordLogs();
    }
  },
  {
    name: "files",
    about: "the file API: list, read, write, create, rename, delete, search, download, ranges, zip, upload, sandbox escapes",
    async run(d) {
      const dir = seedProject(d);
      writeFiles(dir, {
        "link-inside": { link: "README.md" }, "link-outside": { link: "/etc/passwd" }, "link-dir-outside": { link: "/etc" }, "broken-link": { link: "nowhere" },
        "big.txt": "0123456789abcdef".repeat(70_000), "latin1.txt": Buffer.from([0xe9, 0xe8, 0x0a]), "empty.txt": "", "utf16.txt": Buffer.from("\ufeffhola", "utf16le"), "crlf.txt": "needle\r\ntwo needles needle\r\n"
      });
      writeFiles(d.root, { "outside.txt": "secret\n" });
      git(d, dir, "archive", "--format=tar.gz", "-o", join(dir, "pack.tar.gz"), "HEAD");
      git(d, dir, "archive", "--format=zip", "-o", join(dir, "pack.zip"), "HEAD");
      await d.start();
      const at = (name) => q(name ? join(dir, name) : dir);
      const escapes = ["../../../../outside.txt", "link-outside", "link-dir-outside/passwd", "broken-link"].map((name) => join(dir, name)).concat(["/etc/passwd", "relative/path", "~", d.daemonDir]);
      const names = { list: "/api/fs?path=", files: "/api/fs/files?path=", read: "/api/fs/read?path=", raw: "/api/fs/raw?path=", download: "/api/fs/download?path=", archive: "/api/fs/archive?path=", parquet: "/api/fs/parquet?path=" };
      for (const [name, url] of Object.entries(names)) {
        await d.get(url.replace("?path=", ""), { step: `${name} without a path` });
        for (const path of escapes) await d.get(url + q(path), { step: `${name} ${path.replace(d.root, "<ROOT>")}` });
        await d.get(url + at("missing"), { step: `${name} of nothing` });
      }
      const p = Buffer.from(dir).toString("base64url");
      await d.get(`/api/fs?p=${p}`, { step: "list by ?p=" });
      await d.get("/api/fs?p=%%%", { step: "list by a broken ?p=" });
      await d.get(`/api/fs?path=${at()}`, { step: "list" });
      await d.get(`/api/fs?path=${at("README.md")}`, { step: "list of a file" });
      await d.get(`/api/fs?path=${q(d.workspaces)}`, { step: "list of the root" });
      await d.get(`/api/fs/files?path=${at()}`, { step: "files", pick: sortedFiles });
      await d.get(`/api/fs/files?path=${at()}&includeIgnored=1`, { step: "files with ignored", pick: sortedFiles });
      await d.get(`/api/fs/files?path=${at("src")}`, { step: "files of a folder", pick: sortedFiles });
      for (const query of ["needle", "needle&caseSensitive=1", "NEEDLE&caseSensitive=1", "needl&wholeWord=1", "n.*dle&regex=1", "(&regex=1", "needle&include=*.ts", "needle&exclude=*.md,src/**", "needle&include=[", "needle&maxResults=1", "needle&maxResults=x", "needle&includeIgnored=1", "", "zzz", "漢字", "a%0Ab"]) await d.get(`/api/fs/search?path=${at()}&q=${encodeURI(decodeURI(query))}`, { step: `search ${query}`, pick: /maxResults=1/.test(query) ? ({ files, ...rest }) => ({ ...rest, files: files.length }) : sortedFiles });
      for (const name of ["README.md", "src/útil ñ.txt", "data.bin", "latin1.txt", "utf16.txt", "empty.txt", "link-inside", "src"]) {
        await d.get(`/api/fs/read?path=${at(name)}`, { step: `read ${name}` });
        await d.get(`/api/fs/raw?path=${at(name)}`, { step: `raw ${name}` });
      }
      await d.get(`/api/fs/read?path=${at("big.txt")}`, { step: "read a big file", pick: ({ content, ...rest }) => ({ ...rest, length: content.length }) });
      await d.get("/api/fs/capabilities");
      await d.get(`/api/fs/archive?path=${at("pack.tar.gz")}`, { step: "archive tar.gz" });
      await d.get(`/api/fs/archive?path=${at("pack.zip")}`, { step: "archive zip" });
      await d.get(`/api/fs/archive?path=${at("README.md")}`, { step: "archive of a text" });
      await d.get(`/api/fs/parquet?path=${at("README.md")}`, { step: "parquet of a text" });
      for (const name of ["README.md", "src/útil ñ.txt", "data.bin", "empty.txt"]) await d.get(`/api/fs/download?path=${at(name)}`, { step: `download ${name}` });
      for (const range of ["bytes=0-4", "bytes=500-", "bytes=-12", "bytes=0-0", "bytes=510-9999", "bytes=600-700", "bytes=5-2", "bytes=0-1,4-5", "bytes=", "chars=1-2"]) await d.get(`/api/fs/download?path=${at("data.bin")}`, { headers: { range }, step: `download ${range}` });
      await d.call("HEAD", `/api/fs/download?path=${at("data.bin")}`, { step: "HEAD download" });
      const zipped = await d.get(`/api/fs/download?path=${at("src")}`, { quiet: true });
      d.record("a folder's download", { status: zipped.status, headers: zipped.headers["content-type"] + " " + zipped.headers["content-disposition"], body: zipped.status === 200 ? zipped.body.subarray(0, 4).toString("latin1") : zipped.json });

      const put = (path, content, step) => d.put("/api/fs/write", { path, content }, { step });
      await put(join(dir, "src/new.txt"), "escrito ñ\n", "write a new file");
      await put(join(dir, "README.md"), "", "write an empty content");
      await put(join(dir, "no/such/dir.txt"), "x", "write below nothing");
      await put(join(dir, "src"), "x", "write over a folder");
      await put(join(dir, "../../../../outside.txt"), "x", "write outside");
      await put(join(dir, "link-outside"), "x", "write through a link outside");
      await put(join(dir, "link-inside"), "via link", "write through a link inside");
      await put(undefined, "x", "write without a path");
      const post = (route, body, step) => d.post(`/api/fs/${route}`, body, { step: `${route} ${step}` });
      await post("create", { path: join(dir, "made/deep/file.txt"), kind: "file" }, "a deep file");
      await post("create", { path: join(dir, "made/deep/file.txt"), kind: "file" }, "it again");
      await post("create", { path: join(dir, "made/dir"), kind: "dir" }, "a folder");
      await post("create", { path: join(dir, "made/dir"), kind: "link" }, "an unknown kind");
      await post("create", { path: "/tmp/nope", kind: "dir" }, "outside");
      await post("rename", { path: join(dir, "made/deep/file.txt"), newName: "renamed.txt" }, "a file");
      await post("rename", { path: join(dir, "made/deep"), newName: " deeper " }, "a folder, trimmed");
      await post("rename", { path: join(dir, "made/dir"), newName: "deeper" }, "onto something");
      await post("rename", { path: join(dir, "made/dir"), newName: "a/b" }, "to a path");
      await post("rename", { path: join(dir, "missing"), newName: "x" }, "nothing");
      await post("rename", { path: d.workspaces, newName: "x" }, "the root");
      await post("rename", { path: join(dir, "link-outside"), newName: "link-renamed" }, "a link to outside");
      await post("rename", { path: "/etc/passwd", newName: "x" }, "outside");
      const upload = (query, body, step, headers = {}) => d.call("POST", `/api/fs/upload?${new URLSearchParams(query)}`, { body, headers: { "content-type": "application/octet-stream", ...headers }, step: `upload ${step}` });
      await upload({ destDir: dir, relativePath: "up/loaded ñ.bin" }, Buffer.from([0, 1, 2, 255]), "a file");
      await upload({ destDir: dir, relativePath: "up/loaded ñ.bin" }, "again", "onto it");
      await upload({ destDir: dir, relativePath: "up/loaded ñ.bin", onConflict: "rename" }, "again", "onto it, renaming");
      await upload({ destDir: dir, relativePath: "up/loaded ñ.bin", onConflict: "rename" }, "again", "onto it, renaming twice");
      await upload({ destDir: dir, relativePath: "up/loaded ñ.bin", onConflict: "overwrite" }, "over", "onto it, overwriting");
      await upload({ destDir: dir, relativePath: "up", onConflict: "overwrite" }, "x", "onto a folder");
      await upload({ destDir: dir, relativePath: "README.md/x" }, "x", "below a file");
      await upload({ destDir: dir, relativePath: "../x" }, "x", "upwards");
      await upload({ destDir: "/tmp", relativePath: "x" }, "x", "outside");
      await upload({ destDir: dir }, "x", "without a name");
      await upload({ destDir: dir, relativePath: "x", onConflict: "ask" }, "x", "with an unknown conflict rule");
      await upload({ destDir: dir, relativePath: "empty-upload" }, "", "nothing");
      await upload({ destDir: dir, relativePath: "json" }, "{}", "with a JSON type", { "content-type": "application/json" });
      await d.raw("an upload that declares too much", `POST /api/fs/upload?destDir=${at()}&relativePath=huge HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer ${d.token}\r\nContent-Type: application/octet-stream\r\nContent-Length: 999999999999\r\n\r\n`);
      const remove = (path, step) => d.call("DELETE", `/api/fs?path=${q(path)}`, { step: `delete ${step}` });
      await remove(join(dir, "src/deep"), "a folder");
      await remove(join(dir, "link-inside"), "a link");
      await remove(join(dir, "missing"), "nothing");
      await remove(d.workspaces, "the root");
      await remove("/etc/hostname", "outside");
      await d.call("DELETE", "/api/fs", { json: { path: join(dir, "empty.txt") }, step: "delete by body" });
      await d.stop();
      d.recordTree("the project on disk", dir, { skip: (path) => path.startsWith(".git/") || path === "big.txt" || path.startsWith("pack.") });
      d.recordLogs();
    }
  }
];

/** ripgrep walks in parallel: its order is not a promise unless the daemon sorts it, which `sorted` records. */
function sortedFiles(json) {
  const files = json?.files ?? json?.results;
  if (!Array.isArray(files)) return json;
  const key = (file) => (typeof file === "string" ? file : file.path ?? file.file ?? JSON.stringify(file));
  return { ...json, [json.files ? "files" : "results"]: [...files].sort((a, b) => (key(a) < key(b) ? -1 : 1)) };
}
