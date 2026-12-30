// The features that need hardware, a cloud account or another machine, in the states they have
// without them: switched off, not installed, not connected, not there.
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { Chat, forChats, providerReady } from "../lib/chat.mjs";
import { distinct, until } from "../lib/side.mjs";
import { q, seedProject } from "../lib/seed.mjs";

const ID = "nobody";

const deviceRows = [
  ["GET", "/api/devices"],
  ["GET", "/api/devices/hosts"],
  ["GET", `/api/devices/hosts/${ID}`],
  ["DELETE", `/api/devices/hosts/${ID}`],
  ["PUT", `/api/devices/hosts/${ID}/drain`, { draining: true }],
  ["PUT", `/api/devices/hosts/${ID}/drain`, {}],
  ["POST", `/api/devices/hosts/${ID}/stream-ticket`, {}],
  ["POST", `/api/devices/hosts/${ID}/stream-ticket`, { leaseId: "x", path: "/stream" }],
  ["GET", `/api/devices/hosts/${ID}/hub/anything?token=x`],
  ["POST", `/api/devices/hosts/${ID}/hub/a/b`, { a: 1 }],
  ...["DELETE", "PATCH", "PUT"].map((method) => [method, `/api/devices/hosts/${ID}/hub/a`, { a: 1 }]), ["PROPFIND", `/api/devices/hosts/${ID}/hub/a`],
  ["GET", "/api/devices/leases"],
  ["GET", "/api/devices/leases?threadId=x"],
  ["POST", "/api/devices/leases", {}],
  ["POST", "/api/devices/leases", { platform: "vax", threadId: "x" }],
  ["POST", "/api/devices/leases", { platform: "android", threadId: "x", projectPath: "/none" }],
  ["GET", `/api/devices/leases/${ID}`],
  ["DELETE", `/api/devices/leases/${ID}?shutdown=1`],
  ["GET", `/api/devices/leases/${ID}/actions`],
  ["PUT", `/api/devices/leases/${ID}/controller`, { controller: "user" }],
  ["PUT", `/api/devices/leases/${ID}/controller`, { controller: 1 }],
  ["GET", `/api/devices/leases/${ID}/forwards`],
  ["POST", `/api/devices/leases/${ID}/forwards`, { devicePort: 8081 }],
  ["POST", `/api/devices/leases/${ID}/forwards`, { devicePort: "x" }],
  ["DELETE", `/api/devices/leases/${ID}/forwards/8081`],
  ["DELETE", `/api/devices/leases/${ID}/forwards/x`],
  ["GET", `/api/devices/leases/${ID}/screenshots/s`],
  ["GET", `/api/devices/leases/${ID}/thumbnail`],
  ["GET", `/api/devices/leases/${ID}/thumbnail?w=5`],
  ["POST", `/api/devices/leases/${ID}/user-action`, {}],
  ["POST", `/api/devices/leases/${ID}/user-action`, { action: "home" }],
  ["GET", "/api/devices/list"],
  ["GET", "/api/devices/pool"],
  ["POST", "/api/devices/pool/caches/warm", { platform: "vax" }],
  ["GET", "/api/devices/settings"],
  ["PUT", "/api/devices/settings", { nothing: 1 }],
  ["GET", "/api/devices/setup/android"],
  ["GET", "/api/devices/setup/ios"],
  ["GET", "/api/devices/setup/vax"],
  ["POST", "/api/devices/setup/vax", {}],
  ["POST", "/api/devices/setup/android", { actions: ["nonsense"] }]
];

const boxRows = [
  ["GET", "/api/boxes"],
  ["GET", "/api/boxes/kinds"],
  ["GET", "/api/boxes/kinds?refresh=1"],
  ["GET", "/api/boxes/providers"],
  ["GET", "/api/boxes/connection"],
  ["PUT", "/api/boxes/connection", { mode: "nonsense" }],
  ["PUT", "/api/boxes/connection", { mode: "public-url", publicUrl: "http://not-https.example" }],
  ["PUT", "/api/boxes/connection", { mode: "public-url", publicUrl: "https://daemon.example.invalid" }],
  ["PUT", "/api/boxes/connection", { mode: "tailscale", tailscaleApiToken: "tskey-api-fake" }],
  ["PUT", "/api/boxes/connection", { mode: "public-url", clearTailscale: true }],
  ["POST", "/api/boxes/connection/test"],
  ["POST", "/api/boxes/connection/tailscale-serve"],
  ["GET", "/api/boxes/blacksmith"],
  ["PUT", "/api/boxes/blacksmith", { gitAccountId: "none", org: "o" }],
  ["PUT", "/api/boxes/blacksmith", {}],
  ["POST", "/api/boxes/blacksmith/test"],
  ["GET", "/api/boxes/config-changes"],
  ["GET", `/api/boxes/config-changes/${ID}`],
  ["POST", `/api/boxes/config-changes/${ID}`, { decision: "approve" }],
  ["POST", `/api/boxes/config-changes/${ID}`, {}],
  ["GET", "/api/boxes/mcp-run-in-box"],
  ["PUT", "/api/boxes/mcp-run-in-box", { agent: "claude", name: "none", runInBox: true }],
  ["PUT", "/api/boxes/mcp-run-in-box", {}],
  ["PUT", "/api/boxes/providers/hetzner", { credentials: {} }],
  ["PUT", "/api/boxes/providers/none", { credentials: { token: "x" } }],
  ["PUT", "/api/boxes/providers/hetzner", { credentials: { token: "not-a-real-token" } }],
  ["DELETE", "/api/boxes/providers/hetzner"],
  ["DELETE", "/api/boxes/providers/none"],
  ["GET", "/api/boxes/providers/hetzner/offers?kind=linux"],
  ["GET", "/api/boxes/providers/hetzner/offers"],
  ["GET", "/api/boxes/providers/none/offers?kind=linux"],
  ["POST", "/api/boxes/providers/none/windows-image"],
  ["POST", "/api/boxes/providers/hetzner/windows-image"],
  ["GET", "/api/boxes/temporary"],
  ["GET", "/api/boxes/temporary?threadId=x"],
  ["POST", "/api/boxes/temporary", {}],
  ["POST", "/api/boxes/temporary", { kind: "linux", provider: "hetzner", size: "s", region: "r", lifetimeMinutes: 30, purposeNote: "p" }],
  ["GET", `/api/boxes/temporary/${ID}`],
  ["DELETE", `/api/boxes/temporary/${ID}`],
  ["GET", `/api/boxes/${ID}`],
  ["GET", `/api/boxes/${ID}/setup-log`],
  ["GET", `/api/boxes/${ID}/stats`],
  ["DELETE", `/api/boxes/${ID}`],
  ["GET", "/api/account-lends"],
  ["POST", `/api/boxes/${ID}/account-lends`, {}],
  ["POST", `/api/boxes/${ID}/account-lends`, { accounts: [{ kind: "claude", id: "x" }] }],
  ["DELETE", `/api/boxes/${ID}/account-lends`],
  ["POST", `/api/boxes/${ID}/account-lends/preview`, {}],
  ["DELETE", `/api/boxes/${ID}/account-lends/x`],
  ["POST", "/api/boxes/byo", { kind: "vax", name: "x" }],
  ["POST", "/api/boxes/byo", { kind: "linux", name: "" }],
  ["PATCH", `/api/boxes/byo/${ID}`, { name: "x" }],
  ["POST", `/api/boxes/byo/${ID}/pairing`],
  ["DELETE", `/api/boxes/byo/${ID}`],
  ["GET", "/api/boxes/pair/none", undefined, { auth: null }],
  ["GET", "/api/boxes/agent/linux-amd64", undefined, { auth: null }],
  ["GET", "/api/boxes/agent/vax", undefined, { auth: null }],
  ["GET", "/api/boxes/bootstrap/none", undefined, { auth: null }],
  ["GET", "/api/boxes/connect", undefined, { auth: null }],
  ["POST", "/api/boxes/internal/token", {}, { via: "unix" }],
  ["POST", "/api/boxes/internal/token", { boxId: "x", agent: "claude", accountId: "a" }, { via: "unix" }],
  ["POST", "/api/boxes/internal/token", { boxId: "x", agent: "claude", accountId: "a" }],
  ["POST", "/api/agent-host/boxes/sync", {}, { via: "unix" }],
  ["POST", "/api/agent-host/boxes/sync", { threadId: "x", boxId: "y" }, { via: "unix" }]
];

const plugins = "/api/plugins";

/** What the fake Chromium saw, and how often its picker was armed so far. */
function fakeCalls(d) {
  const file = join(d.root, "fake", "chromium.ndjson");
  return existsSync(file) ? readFileSync(file, "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line)) : [];
}

export default [
  {
    name: "devices",
    about: "device simulators: the plugin off, then on with no device host",
    world: { fakes: ["grok"] },
    async run(d) {
      const dir = seedProject(d);
      await d.start();
      await d.events();
      await d.all(deviceRows);
      await d.put(`${plugins}/devices`, { enabled: true });
      await until("the device service runs", async () => (await d.get("/api/devices/hosts", { quiet: true })).status === 200);
      await d.all(deviceRows.map(([method, path, json, options]) => [method, path, json, { ...options, step: `on: ${method} ${path} ${JSON.stringify(json) ?? ""}` }]));
      const settings = (await d.get("/api/devices/settings", { quiet: true })).json?.settings;
      d.record("the settings' fields", Object.keys(settings ?? {}));
      for (const body of [{ android: { headless: "x" } }, { capacity: -1 }, { idleMinutes: 45 }, { android: { maxLocalDevices: 2 }, pool: { idleTeardownMinutes: 45, minWarmHosts: { android: 0 } } }]) await d.put("/api/devices/settings", body, { step: `settings ${JSON.stringify(body)}` });
      for (const host of (await d.get("/api/devices/hosts", { quiet: true })).json?.hosts ?? []) {
        await d.get(`/api/devices/hosts/${encodeURIComponent(host.id)}`, { step: `the host ${host.id}` });
        for (const draining of [true, false]) await d.put(`/api/devices/hosts/${encodeURIComponent(host.id)}/drain`, { draining }, { step: `the host ${host.id} drains: ${draining}` });
      }
      forChats(d);
      await providerReady(d, "grok");
      const chat = await Chat.open(d, "grok", dir, { runtimeMode: "full-access" });
      await chat.tools([["list_devices", {}], ["open_device", { platform: "android" }], ["device_action", { device: "none", action: "screenshot" }], ["close_device", { device: "none" }]], "an agent asks for a device");
      await chat.close();
      const socket = await d.socket(`/ws-device/${ID}/stream?token=${d.token}`);
      d.record("a device stream of nobody", { refused: socket.refused, items: socket.items });
      await d.put(`${plugins}/devices`, { enabled: false });
      await d.get("/api/devices", { step: "devices switched off again" });
      d.recordEvents("events");
      await d.stop();
      d.recordAppdir("appdir on disk", { skip: (path) => /agent\/threads/.test(path) });
      d.recordLogs();
    }
  },
  {
    name: "boxes",
    about: "ephemeral VMs and own machines with no provider: the plugin off, then on",
    async run(d) {
      seedProject(d);
      await d.start();
      await d.events();
      await d.all(boxRows);
      await d.put(`${plugins}/ephemeral-vms`, { enabled: true });
      await d.all(boxRows.map(([method, path, json, options]) => [method, path, json, { ...options, step: `on: ${method} ${path} ${JSON.stringify(json) ?? ""} ${options?.via ?? ""}` }]));
      const made = (await d.post("/api/boxes/byo", { kind: "linux", name: "Mi máquina" })).json;
      const id = made?.box?.id;
      if (id) {
        await d.all([
          ["GET", "/api/boxes"],
          ["GET", `/api/boxes/${id}`],
          ["GET", `/api/boxes/${id}/setup-log`],
          ["GET", `/api/boxes/${id}/stats`],
          ["PATCH", `/api/boxes/byo/${id}`, { name: "Otra", deviceHost: true }],
          ["PATCH", `/api/boxes/byo/${id}`, { deviceHost: "x" }],
          ["POST", `/api/boxes/byo/${id}/pairing`],
          ["POST", `/api/boxes/${id}/account-lends`, { accounts: [] }]
        ]);
        await d.delete(`/api/boxes/byo/${id}`);
        await d.get("/api/boxes", { step: "no boxes left" });
      }
      const code = /\/pair\/([^/"' |]+)/.exec(JSON.stringify(made ?? ""))?.[1];
      d.record("the pairing command has a code", Boolean(code));
      if (code) await d.get(`/api/boxes/pair/${code}`, { auth: null, step: "a pairing code of a removed machine" });
      d.recordEvents("events");
      await d.stop();
      d.recordAppdir();
      d.recordLogs();
    }
  },
  {
    name: "machines-tailnet",
    about: "machines and the tailnet with no tailscale, plugins of the catalog, GPT Image, speech",
    async run(d) {
      const dir = seedProject(d);
      await d.start();
      await d.events();
      const machines = (await d.get("/api/machines")).json;
      const self = machines?.machines?.[0]?.id ?? "self";
      await d.all([
        ["GET", `/api/machines/${self}`, undefined, { step: "this machine" }],
        ["PATCH", `/api/machines/${self}`, { visibility: "free" }, { step: "changing this machine" }],
        ["DELETE", `/api/machines/${self}`, undefined, { step: "removing this machine" }],
        ["POST", `/api/machines/${self}/pair-ssh`, {}, { step: "pairing this machine" }],
        ["POST", `/api/machines/${self}/restart`, undefined, { step: "restarting this machine" }],
        ["POST", `/api/machines/${self}/wake`, undefined, { step: "waking this machine" }],
        ["GET", `/api/machines/${ID}`],
        ["PATCH", `/api/machines/${ID}`, { visibility: "free" }],
        ["DELETE", `/api/machines/${ID}`],
        ["POST", `/api/machines/${ID}/pair-ssh`, {}],
        ["POST", `/api/machines/${ID}/restart`],
        ["POST", `/api/machines/${ID}/wake`],
        ["GET", "/api/tailnet/https"],
        ["POST", "/api/tailnet/https"],
        ["DELETE", "/api/tailnet/https"],
        ["DELETE", "/api/tailnet/https?confirm=true"],
        ["POST", "/api/tailnet/operator"],
        ["GET", "/api/tailnet/previews"],
        ["POST", "/api/tailnet/previews", { port: 3000 }],
        ["POST", "/api/tailnet/previews", { port: "x" }],
        ["POST", "/api/tailnet/previews", {}],
        ["DELETE", "/api/tailnet/previews/3000"],
        ["DELETE", "/api/tailnet/previews/x"],
        ["GET", plugins],
        ["PUT", `${plugins}/none`, { enabled: true }],
        ["PUT", `${plugins}/excalidraw`, { enabled: "x" }],
        ["PUT", `${plugins}/excalidraw`, {}],
        ["PUT", `${plugins}/excalidraw`, { engine: "tsrs" }],
        ["PUT", `${plugins}/ts-rust`, { engine: "x" }],
        ["PUT", `${plugins}/ts-rust`, { engine: "tsc-rs" }],
        ["PUT", `${plugins}/excalidraw`, { enabled: true }],
        ["POST", `${plugins}/excalidraw/check`],
        ["POST", `${plugins}/none/check`],
        ["POST", `${plugins}/ts-rust/rollback`],
        ["POST", `${plugins}/excalidraw/rollback`],
        ["POST", `${plugins}/none/rollback`],
        ["DELETE", `${plugins}/ts-rust/downloads`],
        ["DELETE", `${plugins}/excalidraw/downloads`],
        ["DELETE", `${plugins}/none/downloads`],
        ["GET", "/api/gpt-image/settings"],
        ["PUT", "/api/gpt-image/settings", { account: "none" }],
        ["PUT", "/api/gpt-image/settings", {}],
        ["PUT", "/api/gpt-image/settings", { saveTo: { kind: "project", folder: "img" } }],
        ["PUT", `${plugins}/gpt-image`, { enabled: true }],
        ["GET", "/api/gpt-image/settings"],
        ["PUT", "/api/gpt-image/settings", { saveTo: { kind: "project", folder: "../x" } }],
        ["PUT", "/api/gpt-image/settings", { account: "auto", saveTo: { kind: "chat" } }]
      ]);
      await d.post(`${plugins}/ts-rust/check`);
      await until("the check failed", async () => {
        const plugin = (await d.get(plugins, { quiet: true })).json.plugins.find((item) => item.id === "ts-rust");
        return plugin.job === "idle" && plugin.lastCheckAt;
      });
      await d.get(plugins, { step: "plugins after a check with no network" });
      const speech = await d.socket(`/ws-speech?token=${d.token}`);
      await speech.ended;
      d.record("speech with no model", { refused: speech.refused, items: speech.items, end: speech.closed });
      // Dictation as far as it goes with no model on this machine and none to be had.
      const options = { model: "small", cpuOnly: true };
      const start = { type: "start", ...options, language: "en", filterSilence: true };
      for (const [what, ...messages] of [["prepare without a download", { type: "prepare", ...options, download: false }], ["prepare with one", { type: "prepare", ...options, download: true }], ["start with no model", start], ["finish first", { type: "finish" }], ["sound first", Buffer.alloc(320)], ["an unknown model", { ...start, model: "huge" }], ["no JSON", "x"]]) {
        const socket = await d.socket(`/ws-speech?token=${d.token}`);
        for (const message of messages) socket.ws.send(typeof message === "string" || Buffer.isBuffer(message) ? message : JSON.stringify(message));
        await socket.ended;
        d.record(`speech: ${what}`, { items: socket.items, end: socket.closed });
      }
      d.record("the project is untouched", d.tree(dir, { skip: (path) => path.startsWith(".git/") }));
      d.recordEvents("events");
      await d.stop();
      d.recordAppdir();
      d.recordLogs();
    }
  },
  {
    name: "desktops-browsers",
    about: "desktops and browsers with no X server and no Chromium",
    async run(d) {
      const dir = seedProject(d);
      await d.start();
      await d.events();
      await d.all([
        ["GET", "/api/desktops"],
        ["GET", `/api/desktops?projectPath=${q(dir)}`],
        ["GET", "/api/desktops/host"],
        ["GET", `/api/desktops/host?projectPath=${q(dir)}`],
        ["POST", "/api/desktops/host/install"],
        ["GET", "/api/desktops/suggestions"],
        ["GET", `/api/desktops/suggestions?projectPath=${q(dir)}`],
        ["GET", "/api/desktops/suggestions?projectPath=/etc"],
        ["POST", "/api/desktops", {}],
        ["POST", "/api/desktops", { projectPath: dir }],
        ["POST", "/api/desktops", { projectPath: "/etc" }],
        ["POST", "/api/desktops", { projectPath: `${dir}/README.md` }],
        ["POST", "/api/desktops", { projectPath: dir, title: "a\nb" }],
        ["POST", "/api/desktops", { projectPath: dir, video: "x" }],
        ["POST", "/api/desktops", { projectPath: dir, app: { command: "" } }],
        ["POST", "/api/desktops", { projectPath: dir, app: { command: "x", env: { "1a": "b", ORQ_APP_X: "c" } } }],
        ["PATCH", `/api/desktops/${ID}`, { video: "rfb" }],
        ["PATCH", `/api/desktops/${ID}`, { x: 1 }],
        ["DELETE", `/api/desktops/${ID}`],
        ["POST", `/api/desktops/${ID}/actions`, {}],
        ["POST", `/api/desktops/${ID}/actions`, { action: "screenshot" }],
        ["GET", `/api/desktops/${ID}/actions/log`],
        ["POST", `/api/desktops/${ID}/apps`, { command: "xeyes" }],
        ["POST", `/api/desktops/${ID}/apps`, {}],
        ["DELETE", `/api/desktops/${ID}/apps/a`],
        ["GET", `/api/desktops/${ID}/apps/a/log`],
        ["PUT", `/api/desktops/${ID}/control`, { controller: "user" }],
        ["PUT", `/api/desktops/${ID}/control`, { controller: "x" }],
        ["POST", `/api/desktops/${ID}/restart`],
        ["POST", `/api/desktops/${ID}/stop`],
        ["GET", `/api/desktops/${ID}/screenshots/s`],
        ["POST", `/api/desktops/${ID}/windows/1/close`],
        ["POST", `/api/desktops/${ID}/windows/1/nonsense`],
        ["GET", "/api/browsers"],
        ["GET", `/api/browsers?projectPath=${q(dir)}`],
        ["GET", "/api/browsers/suggestions"],
        ["GET", `/api/browsers/suggestions?projectPath=${q(dir)}`, undefined, { pick: (json) => Object.keys(json) }],
        ["POST", "/api/browsers", {}],
        ["POST", "/api/browsers", { projectPath: dir, url: "http://127.0.0.1:1" }],
        ["GET", "/api/browsers", undefined, { step: "browsers after a create" }],
        ["DELETE", `/api/browsers/${ID}`],
        ["GET", `/devtools-frontend/${ID}/inspector.html`],
        ["GET", `/devtools-frontend/${ID}/inspector.html?token=${d.token}`, undefined, { auth: null, step: "devtools with a token in the query" }]
      ]);
      for (const path of [`/ws-browser?token=${d.token}&id=${ID}`, `/ws-browser?token=${d.token}`, `/ws-desktop/${ID}?token=${d.token}`, `/ws-desktop-audio/${ID}?token=${d.token}`, `/ws-desktop-voxl/${ID}?token=${d.token}`, `/ws-devtools/${ID}?token=${d.token}`, "/ws-browser", `/ws-desktop/${ID}`]) {
        const socket = await d.socket(path);
        if (!socket.refused) await Promise.race([socket.ended, new Promise((resolve) => setTimeout(resolve, 1500))]);
        d.record(`socket ${path.replace(d.token, "<token>")}`, { refused: socket.refused, items: socket.items, end: socket.closed });
        socket.stop();
      }
      d.recordEvents("events");
      await d.stop();
      d.recordAppdir();
      d.recordLogs();
    }
  },
  {
    name: "browsers",
    about: "browser tabs in a fake Chromium: the stream, input, navigation, the picker, DevTools, a crash, a restart",
    world: { fakes: ["chromium"] },
    async run(d) {
      const dir = seedProject(d);
      await d.start();
      await d.events();
      const tab = (await d.post("/api/browsers", { projectPath: dir, url: "http://one.example.invalid/a?b=1" })).json;
      const { id } = tab;
      await d.get("/api/browsers", { step: "a tab nobody looks at" });
      const socket = await d.socket(`/ws-browser?token=${d.token}`);
      const send = (message) => socket.ws.send(JSON.stringify(message));
      const states = () => socket.items.filter((item) => item.text).map((item) => JSON.parse(item.text));
      const last = () => states().findLast((message) => message.t === "state" && message.id === id);
      const at = (url, title = `Title of ${url}`) => until(`the page is ${url}`, () => { const state = last(); return state?.url === url && state.title === title && !state.loading; });
      const shown = (step) => d.record(step, last());
      send({ t: "ping" });
      send({ t: "sub", id: "nobody" });
      send({ t: "sub", id });
      await at("http://one.example.invalid/a?b=1");
      await until("a picture came", () => socket.items.some((item) => item.binary));
      shown("the first page");
      d.record("a frame", (({ binary }) => ({ kind: binary[0], id: binary.subarray(1, 37).toString(), picture: binary.subarray(37).toString("hex") }))(socket.items.find((item) => item.binary)));
      send({ t: "nav", id, action: "goto", url: "two.example.invalid/b" });
      await at("http://two.example.invalid/b");
      shown("the second page");
      send({ t: "nav", id, action: "back" });
      await at("http://one.example.invalid/a?b=1");
      shown("back");
      send({ t: "nav", id, action: "forward" });
      await at("http://two.example.invalid/b");
      send({ t: "nav", id, action: "reload" });
      for (const mode of ["mobile", "desktop"]) { send({ t: "viewport", id, mode }); await until(`the view is ${mode}`, () => last().viewportMode === mode); }
      for (const message of [
        { t: "pointer", kind: "move", x: 5, y: 6, button: "none", modifiers: 0, clickCount: 0 }, { t: "pointer", kind: "down", x: 5, y: 6, button: "left", modifiers: 2, clickCount: 1 }, { t: "pointer", kind: "up", x: 5, y: 6, button: "left", modifiers: 2, clickCount: 1 },
        { t: "wheel", x: 1, y: 2, dx: 0, dy: 120 }, { t: "key", kind: "down", key: "a", code: "KeyA", text: "a", modifiers: 0, keyCode: 65 }, { t: "key", kind: "char", key: "a", code: "KeyA", text: "a", modifiers: 0 }, { t: "key", kind: "up", key: "a", code: "KeyA", modifiers: 0, keyCode: 65 },
        { t: "touch", kind: "start", points: [{ x: 1, y: 2 }] }, { t: "touch", kind: "end", points: [] }, { t: "insertText", text: "pasted ñ" }, { t: "insertText", text: "" }, { t: "nonsense" }
      ]) send({ ...message, id });
      send({ t: "key", id, kind: "down", key: "Tab", code: "Tab", modifiers: 0, keyCode: 9 });
      await until("a field has the focus", () => states().some((message) => message.t === "focus" && message.editable));
      send({ t: "key", id, kind: "down", key: "Escape", code: "Escape", modifiers: 0, keyCode: 27 });
      await until("no field has it", () => states().some((message) => message.t === "focus" && !message.editable));
      send({ t: "pick", id, on: true });
      send({ t: "pick", id, on: false });
      send({ t: "pick", id, on: true });
      await until("the picker is armed", () => fakeCalls(d).some((entry) => entry.armed === 2));
      send({ t: "pointer", id, kind: "down", x: 15, y: 25, button: "left", modifiers: 0, clickCount: 1 });
      const picked = await until("an element is picked", () => states().find((message) => message.t === "picked"));
      d.record("what was picked", picked);
      // DevTools of the tab: Chromium's own files and its protocol, through the daemon.
      for (const path of ["inspector.html?ws=x", "panel.js", "none.js", "..%2Fjson%2Fversion"]) await d.get(`/devtools-frontend/${id}/${path}`, { auth: null });
      const tools = await d.socket(`/ws-devtools/${id}?token=${d.token}`);
      tools.ws.send(JSON.stringify({ id: 1, method: "Page.getNavigationHistory" }));
      d.record("DevTools speaks to the page", JSON.parse((await tools.wait((item) => item.text?.includes("\"id\":1"), { what: "its answer" })).text));
      tools.stop();
      await d.get("/api/browsers", { step: "a running tab" });
      send({ t: "unsub", id });
      send({ t: "ping" });
      await until("the socket has left the tab", () => states().filter((message) => message.t === "pong").length === 2);
      // The browser dies; whoever looks again gets a new one.
      send({ t: "sub", id });
      await until("the tab streams again", () => fakeCalls(d).filter((entry) => entry.call === "Page.startScreencast").length >= 4);
      process.kill(fakeCalls(d).findLast((entry) => entry.launch).pid, "SIGKILL");
      await until("the tab has crashed", () => last().status === "crashed");
      await d.get("/api/browsers", { step: "after the crash" });
      send({ t: "nav", id, action: "reload" });
      await until("the tab runs again", () => last().status === "running");
      await at("http://two.example.invalid/b");
      const second = (await d.post("/api/browsers", { projectPath: dir }, { step: "a second, empty tab" })).json;
      await d.delete(`/api/browsers/${second.id}`, { step: "close the second" });
      await d.event("browser.closed");
      d.recordEvents("events", { drop: ["browser.updated"] });
      // The clock decides when a picture of a tab is taken.
      const told = fakeCalls(d).filter((entry) => entry.call).map(({ pid, ...entry }) => entry);
      d.record("what the browser was told", { calls: told.filter((entry) => entry.call !== "Page.captureScreenshot"), pictures: distinct(told.filter((entry) => entry.call === "Page.captureScreenshot")) });
      await d.restart();
      await d.events();
      await d.get("/api/browsers", { step: "tabs after a restart" });
      const again = await d.socket(`/ws-browser?token=${d.token}`);
      again.ws.send(JSON.stringify({ t: "sub", id }));
      await again.wait((item) => item.text && JSON.parse(item.text).status === "running", { what: "the tab runs after a restart" });
      await d.delete(`/api/browsers/${id}`, { step: "close the last tab" });
      d.record("its viewer was told", JSON.parse((await again.wait((item) => item.text?.includes("\"end\""), { what: "the end" })).text));
      await d.stop();
      d.recordAppdir("appdir on disk", { skip: (path) => /browser-profiles|profiles\/[0-9a-f]{16}/.test(path) });
      d.recordLogs();
    }
  }
];
