import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { git, q, seedProject, writeFiles } from "../lib/seed.mjs";

export default {
  name: "git",
  about: "git: status, diffs, log, stage, commit, discard, stash, branches, a local remote, conflicts, the watcher",
  async run(d) {
    const dir = seedProject(d);
    const plain = seedProject(d, { project: "plain", repo: false });
    const remote = join(d.workspaces, "acme", "remote.git");
    mkdirSync(remote);
    git(d, remote, "init", "-q", "--bare");
    git(d, dir, "remote", "add", "origin", remote);
    git(d, dir, "push", "-q", "-u", "origin", "main");
    git(d, dir, "branch", "feature");
    git(d, dir, "tag", "v1");
    const other = join(d.root, "other");
    git(d, d.root, "clone", "-q", remote, other);
    writeFiles(other, { "from-other.txt": "remote change\n" });
    git(d, other, "add", ".");
    git(d, other, "commit", "-q", "-m", "a commit from elsewhere");
    git(d, other, "push", "-q");
    await d.start();
    const read = (route, query = "", step) => d.get(`/api/git/${route}?path=${q(dir)}${query}`, { step: step ?? `${route}${query}` });
    const act = (route, body = {}, step) => d.post(`/api/git/${route}`, { path: dir, ...body }, { step: step ?? `${route} ${JSON.stringify(body)}` });
    for (const route of ["status", "log", "branches", "stashes", "working-diff"]) {
      await d.get(`/api/git/${route}`, { step: `${route} without a path` });
      await d.get(`/api/git/${route}?path=${q("/etc")}`, { step: `${route} outside` });
      await d.get(`/api/git/${route}?path=${q(plain)}`, { step: `${route} of no repo` });
      await read(route, "", `${route} of a clean repo`);
    }
    await d.events(`?project=${q(dir)}`);
    await d.event("project.git.changed", () => true, { timeoutMs: 15_000 }).catch(() => undefined);
    const seen = d.bus.items.length;
    writeFiles(dir, { "README.md": "# Demo\n\nChanged ñ.\n", "new file ñ.txt": "new\n", "bin.dat": Buffer.from([0, 1, 2, 3]), "sub/deep.txt": "x\n" });
    git(d, dir, "rm", "-q", "--cached", "data.bin");
    git(d, dir, "mv", "src/main.ts", "src/moved.ts");
    await d.event("project.git.changed", (payload) => JSON.stringify(payload).includes("moved.ts"), { from: seen, timeoutMs: 20_000 });
    d.record("the watcher's last status", d.bus.items.filter((item) => item.type === "project.git.changed").at(-1).payload);
    d.bus.stop();
    await read("status");
    await read("working-diff");
    await read("working-diff", "&maxBytes=60");
    await read("working-diff", "&maxBytes=x");
    for (const file of ["README.md", "new file ñ.txt", "bin.dat", "src/moved.ts", "missing", "../plain/README.md", "-rf"]) {
      await read("diff", `&file=${q(file)}`, `diff ${file}`);
      await read("diff", `&file=${q(file)}&staged=true`, `staged diff ${file}`);
    }
    await read("diff");
    await act("stage", { files: ["README.md"] });
    await read("status", "", "status after staging");
    await act("unstage", { files: ["README.md"] });
    await act("stage", { files: ["missing"] });
    await act("stage", {});
    await act("commit", { summary: "" });
    await act("commit", { summary: "from the daemon ñ", description: "body\nlines" });
    await act("commit", { summary: "nothing left" });
    const log = (await read("log")).json;
    await read("log", "&skip=1&limit=1");
    await read("log", "&limit=0");
    await read("log", "&skip=x&limit=-4");
    await d.get(`/api/git/commit?path=${q(dir)}&sha=${log[0].sha ?? log[0].hash}`, { step: "the new commit" });
    await d.get(`/api/git/commit?path=${q(dir)}&sha=${log.at(-1).sha ?? log.at(-1).hash}`, { step: "the first commit" });
    for (const sha of ["", "HEAD", "zzzz", "--help", "0".repeat(40)]) await d.get(`/api/git/commit?path=${q(dir)}&sha=${sha}`, { step: `commit ${sha}` });
    await read("diff", `&file=README.md&commit=${log[0].sha ?? log[0].hash}`, "diff of a commit's file");
    await act("fetch");
    await read("status", "", "status after a fetch");
    await act("push", {}, "a push behind the remote");
    await act("pull");
    await act("push");
    await read("branches");
    await act("checkout", { branch: "feature" });
    await act("checkout", { branch: "none" });
    await act("checkout", { branch: "-x" });
    await act("checkout", {});
    writeFiles(dir, { "README.md": "stash me\n", "untracked.txt": "u\n" });
    await act("stash", { message: "un mensaje ñ" });
    await act("stash", { includeUntracked: true });
    await act("stash", {}, "a stash of nothing");
    const stashes = (await read("stashes")).json;
    await act("stash/apply", { index: 1, sha: stashes[1]?.sha }, "apply the older stash");
    await act("stash/pop", { index: 0, sha: "0".repeat(40) }, "pop with a stale sha");
    await act("stash/pop", { index: 0, sha: stashes[0]?.sha }, "pop the newer stash");
    await act("stash/drop", { index: 0, sha: stashes[1]?.sha }, "drop the older stash");
    await act("stash/drop", { index: 0 });
    await act("checkout", { branch: "main" }, "checkout over changes");
    await act("discard", { files: ["README.md", "untracked.txt"] });
    await act("discard", { files: ["missing"] });
    await act("checkout", { branch: "main" });
    // A conflict: both sides changed one line.
    git(d, other, "pull", "-q");
    writeFiles(other, { "README.md": "theirs\n" });
    git(d, other, "commit", "-q", "-am", "theirs");
    git(d, other, "push", "-q");
    writeFiles(dir, { "README.md": "ours\n" });
    await act("stage", { files: ["README.md"] });
    await act("commit", { summary: "ours" });
    await act("pull", {}, "a pull that conflicts");
    await read("status", "", "status in a conflict");
    await d.get(`/api/projects/recent`);
    await d.stop();
    d.recordTree("the project on disk", dir, { skip: (path) => path.startsWith(".git/") });
    d.recordLogs();
  }
};
