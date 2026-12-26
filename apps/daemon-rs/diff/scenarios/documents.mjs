import { join } from "node:path";
import { until } from "../lib/side.mjs";
import { git, q, seedProject, writeFiles } from "../lib/seed.mjs";

const PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==", "base64");

export default [
  {
    name: "todos-prompts",
    about: "to-do lists, saved prompts and repo identities: CRUD, validation, events, files on disk, a restart, odd stored files",
    async run(d) {
      const dir = seedProject(d);
      git(d, dir, "remote", "add", "origin", "git@github.com:Acme/Demo.git");
      d.seed("todos.json", { version: 1, extra: true, todos: [{ id: "old-1", scope: "project", refKey: dir, name: "Old", body: "- [ ] a\n- [x] b\n* [ ] a\n", createdAt: "2024-01-01T00:00:00.000Z", updatedAt: "2024-01-01T00:00:00.000Z", future: 1 }, { nonsense: true }] });
      await d.start();
      await d.events();
      await d.get(`/api/todos?scope=project&refKey=${q(dir)}`);
      await d.get("/api/todos?scope=nope&refKey=x");
      await d.get("/api/todos?scope=workspace");
      const list = (await d.post("/api/todos", { scope: "project", refKey: dir, name: "  Mi lista ñ  " })).json;
      await d.post("/api/todos", { scope: "workspace", refKey: "acme" });
      await d.post("/api/todos", { scope: "nope", refKey: "acme" });
      await d.post("/api/todos", { scope: "project" });
      await d.post("/api/todos", { scope: "project", refKey: dir, name: "n".repeat(500) }, { step: "a long name" });
      await d.put(`/api/todos/${list.id}`, { body: "# T\r\n- [ ] Uno\r\n- [X] Dos 🙂\n  * [ ] tres\n- [ ]\n" });
      await d.put(`/api/todos/${list.id}`, { name: "" });
      await d.put(`/api/todos/${list.id}`, {});
      await d.put("/api/todos/none", { name: "x" });
      for (const body of [{ item: 1 }, { item: "dos 🙂" }, { item: 3, checked: true }, { item: 3, checked: true }, { item: 0 }, { item: 99 }, { item: "nada" }, { item: "" }, { item: 1.5 }, { item: 1, checked: "x" }, {}]) await d.post(`/api/todos/${list.id}/toggle`, body, { step: `toggle ${JSON.stringify(body)}` });
      await d.post("/api/todos/old-1/toggle", { item: "a" });
      await d.post("/api/todos/none/toggle", { item: 1 });
      await d.delete("/api/todos/old-1");
      await d.delete("/api/todos/old-1", { step: "deleting it again" });
      await d.get(`/api/todos?scope=project&refKey=${q(dir)}`, { step: "todos at the end" });
      await d.delete(`/api/todos/${list.id}`, { step: "delete a list" });

      const all = "/api/saved-prompts";
      await d.get(all, { step: "the starter prompts" });
      await d.get(`${all}?projectPath=${q(dir)}`);
      await d.get(`${all}?projectPath=${q("/etc")}`);
      await d.get(`${all}?projectPath=${q(join(d.workspaces, "acme/none"))}&readOnly=1`);
      const prompt = (await d.post(all, { title: " Revisa ", body: "Mira {branch} y {{branch}} en {project}", description: "d", tags: ["Ñ", "a", "a", " b "], projectPath: dir, pinned: true })).json;
      const plain = (await d.post(all, { title: "Plain", body: "x", projectPath: null })).json;
      for (const body of [{}, null, [], { title: "", body: "x", projectPath: null }, { title: "x", body: "", projectPath: null }, { title: "x", body: "x" }, { title: "x".repeat(121), body: "x", projectPath: null }, { title: "x", body: "x".repeat(32_001), projectPath: null }, { title: "x", body: "x", projectPath: null, tags: ["1", "2", "3", "4", "5", "6", "7"] }, { title: "x", body: "x", projectPath: null, tags: ["t".repeat(25)] }, { title: "x", body: "x", projectPath: "/etc" }, { title: "x", body: "x", projectPath: null, pinned: "yes" }, { title: "x", body: "x", projectPath: null, extra: 1 }]) await d.post(all, body, { step: `refused prompt ${JSON.stringify(body)?.slice(0, 70)}` });
      await d.get(`${all}/${prompt.id}`);
      await d.get(`${all}/none`);
      await d.put(`${all}/${prompt.id}`, { title: "Otro", projectPath: null });
      await d.put(`${all}/${prompt.id}`, { tags: [] , expectWorkflowUses: [] });
      await d.put(`${all}/${prompt.id}`, { tags: [], expectWorkflowUses: ["wf"] });
      await d.put(`${all}/${prompt.id}`, []);
      await d.put(`${all}/${prompt.id}`, {});
      await d.put(`${all}/none`, { title: "x" });
      await d.post(`${all}/${prompt.id}/used`);
      await d.post(`${all}/${prompt.id}/used`);
      await d.post(`${all}/none/used`);
      await d.delete(`${all}/${plain.id}?expectWorkflowUses=a,b`);
      await d.delete(`${all}/${plain.id}?expectWorkflowUses=`);
      await d.delete(`${all}/${plain.id}`);
      await d.get(all, { step: "prompts at the end" });
      await d.get(`${all}?usedByWorkflows=omit&projectPath=${q(dir)}`);

      const repo = "github.com/acme/demo";
      await d.get("/api/repo-identities");
      for (const body of [{ repoKey: repo, label: "  Demo ñ " }, { repoKey: "../x", label: "x" }, { repoKey: repo, label: 5 }, { repoKey: repo, label: "x".repeat(500) }, {}, [1]]) await d.put("/api/repo-identities/label", body, { step: `label ${JSON.stringify(body).slice(0, 60)}` });
      for (const body of [{ repoKey: repo, emoji: "🚀" }, { repoKey: repo, emoji: "👩‍👩‍👧" }, { repoKey: repo, emoji: "ab" }, { repoKey: repo, emoji: "" }, { repoKey: repo }]) await d.put("/api/repo-identities/emoji", body, { step: `emoji ${JSON.stringify(body)}` });
      const icon = `/api/repo-identities/icon?repoKey=${q(repo)}`;
      await d.get(icon, { step: "an icon that is an emoji" });
      const send = (query, body, step) => d.call("POST", `${icon}${query}`, { body, headers: { "content-type": "application/octet-stream" }, step });
      const stored = (await send("&contentType=image/png", PNG, "a PNG icon")).json;
      await send("&contentType=image/svg%2Bxml", "<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script><rect width=\"1\" height=\"1\" onclick=\"x()\"/></svg>", "an SVG icon");
      await send("&contentType=image/svg%2Bxml", "<svg", "a broken SVG");
      await send("&contentType=image/png", "not a png", "bytes that are no PNG");
      await send("&contentType=text/html", "x", "an unknown type");
      await send("&contentType=image/png", Buffer.alloc(3 * 1024 * 1024), "an icon that is too large");
      await send("&contentType=image/png", PNG, "the PNG icon again");
      await d.get(icon, { step: "the icon" });
      await d.get(`${icon}&v=${stored?.identity?.icon?.version}`, { step: "the icon by version" });
      await d.get("/api/repo-identities/icon?repoKey=github.com/a/none");
      for (const body of [{ repoKey: repo, domain: "localhost" }, { repoKey: repo, domain: "127.0.0.1" }, { repoKey: repo, domain: "http://" }, { repoKey: repo, domain: "example.invalid" }, { repoKey: repo }]) await d.post("/api/repo-identities/favicon", body, { step: `favicon ${JSON.stringify(body)}` });
      await d.get("/api/repo-identities", { step: "identities with an icon" });
      await d.delete(icon, { step: "clearing the icon" });
      await d.put("/api/repo-identities/label", { repoKey: repo, label: null });
      await d.get("/api/repo-identities", { step: "identities at the end" });
      await d.put("/api/repo-identities/label", { repoKey: "gitlab.com/group/sub/repo", label: "kept" });
      await d.delete("/api/workspaces/acme/projects/demo", { step: "deleting the project of a to-do list" });
      d.recordEvents("events");
      await d.restart();
      await d.get(all, { step: "prompts after a restart" });
      await d.get("/api/repo-identities", { step: "identities after a restart" });
      await d.stop();
      d.recordAppdir();
      d.recordLogs();
      // Files nobody can parse are moved aside.
      for (const file of ["todos.json", "saved-prompts.json", "repo-identities.json", "recent-projects.json", "workspaces.json"]) d.seed(file, "{ not json");
      await d.start();
      await d.get(all, { step: "prompts with an unreadable file" });
      await d.get("/api/workspaces", { step: "workspaces with an unreadable file" });
      await d.post("/api/workspaces", { name: "zeta" }, { step: "a workspace with an unreadable file" });
      await d.post("/api/todos", { scope: "workspace", refKey: "acme" }, { step: "a to-do list with an unreadable file" });
      await d.put("/api/repo-identities/label", { repoKey: "gitlab.com/a/b", label: "x" }, { step: "a label with an unreadable file" });
      await d.stop();
      d.recordAppdir("appdir after unreadable files", { skip: (path) => !/^daemon\/(todos|saved|repo|recent|workspaces)/.test(path) && path !== "daemon" });
      d.recordLogs("logs after unreadable files");
    }
  },
  {
    name: "config",
    about: "app, remotes and daemon config, the HTTP transport's hot restart, usage and prices, push, registry, open, templates, system status",
    world: { fakes: ["claude", "codex"] },
    async run(d) {
      const dir = seedProject(d);
      d.seed(join(d.world.appdir, "app", "app.json"), { version: 1, useTitlebar: false, unknownKey: { keep: 1 }, agents: { claudeTimeoutMinutes: 7, futureAgentKey: "x" } });
      await d.start();
      await d.events("", { via: "unix" });
      await d.get("/api/config/app");
      for (const body of [{ confirmCloseSession: false }, { agents: { claudeSubagentCacheTtl: "1h" } }, { agents: { claudeTimeoutMinutes: "x" } }, { usage: { enabled: false } }, { usage: { nothing: 1 }, another: 2 }, null, [1], { activeConnectionId: "" }, { agents: { sshConfigInclude: true } }]) await d.put("/api/config/app", body, { step: `app config ${JSON.stringify(body)}` });
      await d.get("/api/config/remotes");
      await d.put("/api/config/remotes", [{ id: "a", name: "A", kind: "remote", baseUrl: "https://a.example", password: "p" }]);
      await d.put("/api/config/remotes", [{ id: "a", name: "", kind: "remote", baseUrl: "nope" }]);
      await d.put("/api/config/remotes", { x: 1 });
      await d.put("/api/config/daemon", { logsDir: "/tmp" });
      await d.put("/api/config/daemon/protect-archived", { enabled: true });
      await d.put("/api/config/daemon/protect-archived", { enabled: "x" });
      await d.get("/api/config/daemon");

      await d.get("/api/usage/subagent-cache-ttl");
      await d.get("/api/usage");
      await d.get("/api/usage?refresh=1");
      await d.get("/api/usage/tokens?refresh=1");
      await d.get("/api/usage/chat-threads?agent=grok");
      await d.get("/api/usage/chat-threads?agent=claude");
      await d.get("/api/usage/history?range=24h&refresh=1");
      await d.get("/api/usage/history?range=7d&tz=Europe/Madrid");
      await d.get("/api/usage/history?range=7d&tz=Nowhere/None");
      await d.get("/api/usage/history?range=91d");
      await d.get("/api/usage/history");
      await d.get("/api/usage/prices");
      for (const body of [{ overrides: { "claude-x": { input: 1, output: 2 } } }, { overrides: { "claude-x": { input: 1.5, output: 2.25, cacheRead: 0.1, cacheWrite5m: 1, cacheWrite1h: 2 } }, aliases: { mine: "claude-x" } }, { aliases: { mine: "none" } }, { overrides: { "claude-x": null } }, { overrides: 5 }, null]) await d.put("/api/usage/prices", body, { step: `prices ${JSON.stringify(body)}` });

      await d.get("/api/push/info");
      const keys = { p256dh: "BNcRdreALRFXTkOOUHK1EtK2wtaz5Ry4YfYCA_0QTpQtUbVlUls0VJXg7A8u-Ts1XbjhazAkj7I99e8QcYP7DkM", auth: "tBHItJI5svbpez7KI4CCXg" };
      await d.post("/api/push/subscriptions", { endpoint: "https://push.example.invalid/abc", keys, userAgent: "x" });
      await d.post("/api/push/subscriptions", { endpoint: "https://push.example.invalid/abc", keys });
      await d.post("/api/push/subscriptions", { endpoint: "http://127.0.0.1/abc", keys });
      await d.post("/api/push/subscriptions", { endpoint: "https://10.0.0.1/abc", keys });
      await d.post("/api/push/subscriptions", { endpoint: "https://push.example.invalid/abc" });
      await d.get("/api/push/info", { step: "push info with a subscription" });
      await d.post("/api/push/test");
      await d.post("/api/push/notify", { title: "Hola", body: "ñ" });
      await d.post("/api/push/notify", { body: "x".repeat(5000) });
      await d.post("/api/push/notify", {});
      await d.delete("/api/push/subscriptions", { json: { endpoint: "https://push.example.invalid/abc" } });
      await d.delete("/api/push/subscriptions", { json: {} });

      await d.get("/api/registry");
      await d.get("/api/registry/claude/version");
      await d.post("/api/registry/none/update", {});
      await d.get("/api/registry/deepseek/version");
      await d.get("/api/registry/none/version");
      await d.post("/api/registry/none/install");
      await d.post("/api/registry/opencode/install");
      await d.event("registry.changed", (entry) => entry.id === "opencode" && entry.installState !== "installing", { timeoutMs: 15_000 }).catch(() => undefined);
      await d.get("/api/registry", { step: "the registry after a failed install" });
      await d.get("/api/templates");
      await d.post("/api/open", { targetId: "vscode", path: dir });
      await d.post("/api/open", { targetId: "none", path: dir });
      await d.post("/api/open", {});
      await d.get(`/api/agents/conversations?path=${q(dir)}`);
      await d.get("/api/agents/conversations?path=/etc");
      await d.get("/api/agents/conversations");
      await d.get(`/api/github/link-preview?url=${q("https://github.com/a/b/pull/1")}`);
      await d.get(`/api/github/link-preview?url=${q("https://example.com")}`);
      await d.get("/api/github/link-preview");
      await d.get("/api/self-update");
      await d.post("/api/self-update/check");
      await d.post("/api/self-update", {});
      await d.post("/api/daemon/shutdown");
      await d.post("/api/daemon/shutdown", undefined, { via: "unix" });
      await d.event("daemon.shutdown");

      // The transport restarts in place: over the unix socket only.
      const local = { via: "unix" };
      await d.put("/api/config/daemon", { transports: { http: { port: 0 } } }, local);
      await d.put("/api/config/daemon", { workspacesDir: "" }, local);
      const remote = await d.stream("/events");
      await d.put("/api/config/daemon", { workspacesDir: "$userhome/moved", transports: { http: { username: "********", password: "a-new-password" } } }, local);
      await d.event("daemon.stopping");
      await remote.wait(() => false).catch(() => undefined);
      // The TypeScript daemon destroys the sockets in the tick that wrote the event: a remote client never gets it.
      d.record("what a remote event stream got of the transport's restart", remote.items.filter((item) => item.channel === "daemon" && item.type !== "daemon.heartbeat").map((item) => item.type));
      await d.daemon.printed(/http transport on[\s\S]*http transport on/);
      await d.get("/api/info", { step: "info with a token from before the new password" });
      await d.post("/api/auth/login", { username: "mapacho", password: "a-new-password" }, { auth: null });
      // Eight characters are asked for, but only the client checks it.
      await d.put("/api/config/daemon", { transports: { http: { password: "short" } } }, local);
      await d.daemon.printed(/(?:http transport on[\s\S]*){3}/);
      await d.post("/api/auth/login", { username: "mapacho", password: "short" }, { auth: null });
      await d.get("/api/workspaces", local);
      await d.put("/api/config/daemon", { transports: { http: { enabled: false } } }, local);
      d.recordEvents("events", { collapse: ["registry.changed", "usage.changed"] });
      await d.get("/api/config/daemon", local);
      await d.stop();
      d.recordAppdir();
      d.recordLogs();
    }
  },
  {
    name: "system",
    about: "resources, processes, ports, killing an own process, host storage",
    async run(d) {
      seedProject(d);
      await d.start();
      const shape = (value) => (Array.isArray(value) ? (value.length ? [shape(value[0])] : []) : value && typeof value === "object" ? Object.fromEntries(Object.entries(value).map(([key, item]) => [key, shape(item)])) : value === null ? null : typeof value);
      await d.get("/api/system/resources", { pick: shape });
      await d.get("/api/system/ports", { pick: (json) => ({ keys: Object.keys(json), port: shape((json.ports ?? []).filter((port) => port.port === d.port)) }) });
      // Rates come from two samples; a client that asks before the second one gets nulls.
      await until("the daemon has rates", async () => typeof (await d.get("/api/system/processes", { quiet: true })).json.processes.find((item) => item.pid === d.daemon.pid)?.cpuPercent === "number");
      await d.get("/api/system/processes", { pick: (json) => ({ keys: Object.keys(json), daemon: shape((json.processes ?? []).find((item) => item.pid === d.daemon.pid)) }) });
      await d.get("/api/system/processes?scope=host", { pick: (json) => ({ keys: Object.keys(json), some: (json.processes ?? []).length > 5 }) });
      await d.get(`/api/system/processes/${d.daemon.pid}`, { step: "the daemon's own process", pick: shape });
      for (const pid of ["0", "-1", "x", "999999999"]) await d.get(`/api/system/processes/${pid}`);
      const session = (await d.post("/api/sessions", { kind: "shell", refId: "bash", projectPath: join(d.workspaces, "acme/demo"), initialCommand: "sleep 4242" })).json;
      const victim = await until("the sleep runs", async () => (await d.get("/api/system/processes", { quiet: true })).json.processes.find((item) => JSON.stringify(item).includes("sleep 4242") && !JSON.stringify(item).includes("bash")));
      const kill = (body, step) => d.post("/api/system/processes/kill", body, { step: `kill ${step}` });
      await kill({}, "nothing");
      await kill({ pid: 1 }, "init");
      await kill({ pid: d.daemon.pid }, "the daemon");
      await kill({ pid: 999999999 }, "nobody");
      await kill({ pid: victim.pid, signal: "SIGFOO" }, "with an unknown signal");
      await kill({ pid: victim.pid, signal: "SIGTERM" }, "an own process");
      await d.delete(`/api/sessions/${session.id}`);

      await d.get("/api/system/storage", { pick: shape });
      await d.post("/api/system/storage/scan", {});
      await d.post("/api/system/storage/scan", { volume: "/none" });
      await d.delete("/api/system/storage/scan", { pick: shape });
      await d.get("/api/system/storage/tree");
      await d.get("/api/system/storage/tree?volume=/&depth=x");
      await d.get(`/api/system/storage/tree?volume=/none&path=${q(d.world.home)}`);
      const pile = join(d.root, "pile");
      writeFiles(pile, { "a/one.txt": "one\n", "b.txt": "b\n" });
      const act = (route, body, step) => d.post(`/api/system/storage/${route}`, body, { step: `storage ${route} ${step}` });
      await d.get(`/api/system/storage/download?path=${q(join(pile, "b.txt"))}`);
      await act("rename", { path: join(pile, "b.txt"), newName: "c.txt" }, "a file");
      await act("rename", { path: join(pile, "c.txt"), newName: "a" }, "onto something");
      await act("rename", { path: join(pile, "c.txt"), newName: "../c" }, "to a path");
      await act("delete", { path: join(pile, "a") }, "without the typed name");
      await act("delete", { path: join(pile, "a"), confirm: "a" }, "with the typed name");
      await act("delete", { path: join(pile, "a"), confirm: "a" }, "again");
      await act("delete", { path: "/", confirm: "" }, "the root");
      await act("delete", { path: "/proc/1", confirm: "1" }, "in /proc");
      await act("delete", { path: "relative" }, "a relative path");
      await act("delete", { path: join(d.workspaces, "acme/demo/run.sh") }, "in a project");
      d.recordTree("what is left of the pile", pile);
      await d.get(`/api/system/storage/download?path=${q("/etc/shadow")}`);
      await d.get("/api/system/storage/download");
      await d.post("/api/system/storage/delete", {});
      await d.post("/api/system/storage/delete", { path: d.daemonDir });
      await d.post("/api/system/storage/rename", {});
      await d.post("/api/system/storage/rename", { path: d.daemonDir, newName: "x" });
      await d.stop();
      d.recordAppdir();
      d.recordLogs(undefined, { drop: [/processes\/\d+/] });
    }
  }
];
