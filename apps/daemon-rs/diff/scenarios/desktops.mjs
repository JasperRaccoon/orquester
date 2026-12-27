// A desktop on an X server of its own (Xvnc on a private socket, no TCP port), with programs in it,
// driven as a person and as an agent drive it. The display's number, a window's id and how often the
// screen changed are the server's; what the programs received is on disk.
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { Chat, forChats, providerReady } from "../lib/chat.mjs";
import { seedProject } from "../lib/seed.mjs";
import { distinct, until } from "../lib/side.mjs";

const WORLD = { fakes: ["grok", "voxl"], tools: ["Xvnc", "openbox", "dbus-daemon", "mkfifo", "nice", "xterm", "xprop"] };

/** Width and height of a PNG or JPEG are in the answer; of the picture itself only its kind counts. */
const picture = (base64) => `<${Buffer.from(base64, "base64").subarray(1, 4).toString("latin1") === "PNG" ? "a PNG" : "another picture"}>`;

function plain(value, key = "") {
  if (Array.isArray(value)) return value.map((item) => plain(item));
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([name, item]) => [name, plain(item, name)]));
  if (typeof value === "number" && /^(seq|waitedMs|waited_ms|display)$/.test(key)) return `<${key}>`;
  if (typeof value === "string" && key === "base64") return picture(value);
  if (typeof value === "string" && key === "data" && value.length > 200) return picture(value);
  if (typeof value === "string") return value.replace(/\b0x[0-9a-f]{5,8}\b/g, "<window>");
  return value;
}

async function desktop(d) {
  const dir = seedProject(d);
  forChats(d);
  d.pickRecord = (step, value) => {
    const kept = plain(value);
    const app = step === "an agent starts a program: what the tool answered" ? kept?.answer?.result?.structuredContent?.app : undefined;
    // It may have started by the time of the answer.
    return app ? JSON.parse(JSON.stringify(kept).replaceAll(`"status":"${app.status}"`, '"status":"<starting or running>"')) : kept;
  };
  // The folder of a desktop holds what its programs wrote about the display.
  d.pickFile = (path, entry) => (path.startsWith("daemon/desktops") ? JSON.parse(JSON.stringify(plain(entry)).replace(/(?<=display |DISPLAY=[^\d]{0,3}):\d+|(?<=127\.0\.0\.1:|--port=)\d+/g, "<n>")) : entry);
  await d.start();
  await d.events();
  await d.get("/api/desktops/host");
  // What the first program reads from the keyboard ends up in a file.
  const typed = join(dir, "typed.txt");
  // The desktop is ready a moment before its window manager runs, which misses a window opened in between.
  const program = { command: "until xprop -root _NET_SUPPORTING_WM_CHECK | grep -q '#'; do sleep 0.1; done; xterm -T Notes -geometry 60x12+20+30 -e sh -c 'while read line; do echo \"$line $WHO\" >> typed.txt; done'", env: { WHO: "typed" } };
  // Its first program may have started by the time of the answer.
  const { json: made } = await d.post("/api/desktops", { projectPath: dir, title: "Work", size: { width: 800, height: 600 }, renderThreads: 2, video: "rfb", app: program }, { pick: (value) => plain({ ...value, apps: value.apps?.map((app) => ({ ...app, status: "<starting or running>" })) }) });
  const at = `/api/desktops/${made?.id}`;
  const row = async () => (await d.get("/api/desktops", { quiet: true })).json.find((item) => item.id === made.id);
  const window = (title, there = true) => until(`the window ${title} is ${there ? "there" : "gone"}`, async () => { const { windows } = await row(); const found = windows.find((item) => item.title === title); return there ? found?.bounds && found : !found; }).catch(async (error) => { throw new Error(`${error.message}: ${JSON.stringify(await row())} ${(await Promise.all((await row()).apps.map(({ id }) => d.get(`${at}/apps/${id}/log`, { quiet: true })))).map(({ body }) => body.toString("utf8"))}`); });
  await until("the desktop runs", async () => (await row()).status === "running");
  const notes = await window("Notes");
  // A program's id is eight hexadecimal digits, which may look like a number.
  const named = async (title, name) => d.pairs.push([(await row()).apps.find((app) => app.command.includes(title)).id, `<PROGRAM ${name}>`]);
  await named("Notes", "Notes");
  await until("the window is the active one", async () => (await row()).activeWindowId === notes.id);
  await d.get("/api/desktops", { step: "a running desktop" });
  await d.get(`/api/desktops/suggestions?projectPath=${encodeURIComponent(dir)}`);
  await d.get("/api/desktops/suggestions");

  const you = { kind: "external", label: "The harness" };
  const act = (body, step = JSON.stringify(body)) => d.post(`${at}/actions`, { actor: you, ...body }, { step });
  const { json: seen } = await act({ action: "screenshot" });
  const shot = seen?.screenshot?.screenshotId;
  await act({ action: "screenshot", maxSize: 400 });
  await act({ action: "screenshot", region: { x: 10, y: 10, width: 50, height: 40 } });
  await act({ action: "screenshot", windowId: notes.id }, "a picture of the window");
  await act({ action: "click", x: 200, y: 120, screenshotId: shot }, "click into the window");
  await act({ action: "type", text: "hello" });
  await act({ action: "key", keys: "Return" });
  await until("the program has read it", () => existsSync(typed));
  await act({ action: "type", text: "Ünïcode + símbolos\n", screenshot: true });
  await until("the program has read the second line", () => readFileSync(typed, "utf8").split("\n").length > 2);
  d.record("what was typed", readFileSync(typed, "utf8"));
  for (const body of [
    { action: "move", x: 300, y: 300 }, { action: "click", x: 700, y: 500, button: "right", count: 1 }, { action: "key", keys: "Escape" }, { action: "mouse_down", x: 700, y: 500 }, { action: "mouse_up" },
    { action: "drag", x: 700, y: 500, toX: 720, toY: 520, modifiers: ["shift"] }, { action: "scroll", x: 200, y: 120, direction: "down", amount: 2 }, { action: "key", keys: "ctrl+shift+a", repeat: 2 },
    { action: "clipboard_set", text: "copied ñ" }, { action: "clipboard_get" }, { action: "wait", idleMs: 100, timeoutMs: 5000 }, { action: "wait", for: "change", since: 1_000_000, timeoutMs: 200 },
    { action: "click" }, { action: "click", x: 9999, y: 1 }, { action: "click", x: 1, y: 1, screenshotId: "none" }, { action: "key", keys: "no+such+key" }, { action: "key" }, { action: "type" }, { action: "fly" }, { action: "scroll", x: 1, y: 1 }, { action: "screenshot", windowId: "0x1" }, { action: "wait", timeoutMs: 999_999 }
  ]) await act(body);
  await d.post(`${at}/actions`, { action: "screenshot" }, { step: "an action of nobody" });
  const picked = await d.get(`${at}/screenshots/${shot}`, { quiet: true });
  d.record("the first picture again", { status: picked.status, type: picked.headers["content-type"], size: [picked.body.readUInt32BE(16), picked.body.readUInt32BE(20)] });
  await d.get(`${at}/screenshots/none`);
  await d.get(`${at}/actions/log`);

  // Who has the mouse. The last clicks went to the empty screen and back to the window.
  await until("the window is the active one again", async () => (await row()).activeWindowId === notes.id);
  await d.put(`${at}/control`, { controller: "user" });
  await act({ action: "move", x: 1, y: 1 }, "move it while the user has it");
  await act({ action: "clipboard_get" }, "look while the user has it");
  await d.put(`${at}/control`, { controller: "agent" });
  await d.put(`${at}/control`, { controller: null });

  // Programs and windows.
  const { json: job } = await d.post(`${at}/apps`, { command: "echo out; echo $GREETING >&2; exit 3", env: { GREETING: "hi" }, cwd: "src" });
  await named("GREETING", "greets");
  await until("the program is over", async () => (await row()).apps.find((app) => app.id === job.id)?.status === "exited");
  await d.get(`${at}/apps/${job?.id}/log`);
  await d.get(`${at}/apps/none/log`);
  const { json: other } = await d.post(`${at}/apps`, { command: "xterm -T Other -geometry 20x5+400+300 -e cat" });
  const second = await window("Other");
  await named("Other", "Other");
  await d.get("/api/desktops", { step: "two windows" });
  for (const action of ["maximize", "activate"]) await d.post(`${at}/windows/${second.id}/${action}`, undefined, { step: `${action} the second window` });
  await until("it is maximized", async () => (await row()).windows.find((item) => item.title === "Other")?.maximized);
  await d.post(`${at}/windows/${notes.id}/close`, undefined, { step: "close the first window" });
  await window("Notes", false);
  await d.post(`${at}/windows/${notes.id}/activate`, undefined, { step: "a window that is gone" });
  await d.post(`${at}/windows/x/close`);
  await d.get("/api/desktops", { step: "one window" });

  // Its picture: the RFB protocol, byte for byte up to the size of the screen; and sound, which it has not.
  const screen = await d.socket(`/ws-desktop/${made.id}?token=${d.token}`);
  const bytes = () => Buffer.concat(screen.items.filter((item) => item.binary).map((item) => item.binary));
  const got = (count) => until(`${count} bytes of the screen's protocol`, () => bytes().length >= count);
  screen.ws.send(JSON.stringify({ type: "ping", t: 5 }));
  await got(12);
  screen.ws.send(Buffer.from("RFB 003.008\n"));
  await got(14);
  screen.ws.send(Buffer.from([1]));
  await got(18);
  screen.ws.send(Buffer.from([1]));
  await got(42);
  d.record("the screen's protocol", { start: bytes().subarray(0, 18).toString("hex"), size: [bytes().readUInt16BE(18), bytes().readUInt16BE(20)], control: screen.items.filter((item) => !item.binary) });
  screen.stop();
  const sound = await d.socket(`/ws-desktop-audio/${made.id}?token=${d.token}`);
  sound.ws.send(JSON.stringify({ type: "ping" }));
  await sound.wait((item) => /pong/.test(item.text ?? ""), { what: "the answer to a ping" });
  d.record("the sound's socket", sound.items);
  sound.stop();
  await d.patch(at, { video: "voxl" }, { step: "the other way to show it" });
  const video = await d.socket(`/ws-desktop-voxl/${made.id}?token=${d.token}`);
  await video.wait((item) => /hello/.test(item.text ?? ""), { what: "voxl's greeting", timeoutMs: 40_000 });
  for (const message of ["sz,10,99999", "sz,x", "k,1", Buffer.from([9, 8])]) video.ws.send(message);
  await until("everything is back", () => video.items.length >= 5);
  d.record("the video's socket", video.items.map((item) => (item.binary ? { binary: item.binary.toString("hex") } : item)));
  video.stop();
  await d.patch(at, { video: "rfb" });

  // A desktop outlives its daemon; a program and a desktop are stopped, started and removed.
  await d.stop({ step: "daemon stops for a restart" });
  await d.start();
  await d.events();
  await until("the desktop is found again", async () => (await row())?.status === "running" && (await row()).windows.length > 0);
  await d.get("/api/desktops", { step: "after a restart" });
  await d.delete(`${at}/apps/${other?.id}`, { step: "stop the second program" });
  await window("Other", false);
  await d.post(`${at}/apps`, { command: "" });
  await d.post(`${at}/stop`);
  await until("it is stopped", async () => (await row()).status === "stopped");
  await d.get("/api/desktops", { step: "a stopped desktop" });
  await act({ action: "screenshot" }, "a picture of a stopped desktop");
  await d.post(`${at}/apps`, { command: "xterm" }, { step: "a program on a stopped desktop" });
  await d.post(`${at}/restart`);
  await until("it runs again", async () => (await row()).status === "running");

  // The same through an agent's tools.
  await providerReady(d, "grok");
  const chat = await Chat.open(d, "grok", dir, { runtimeMode: "full-access" });
  await chat.tools([["get_desktops", {}], ["get_desktops", { desktopId: made.id }], ["desktop_action", { desktopId: made.id, action: "screenshot", max_size: 320 }], ["desktop_action", { desktopId: made.id, action: "move", x: 5, y: 5 }], ["desktop_action", { desktopId: "none", action: "move", x: 5, y: 5 }]], "an agent looks at it");
  await chat.asking("control_desktop", { action: "launch_app", desktopId: made.id, command: "xterm -T Agent -e cat", reason: "To try it" }, "an agent starts a program", { decision: "approve" });
  await window("Agent");
  await named("Agent", "Agent");
  await chat.asking("control_desktop", { action: "close", desktopId: made.id }, "an agent closes it", { decision: "approve" });
  await until("it is gone", async () => !(await row()));
  await d.delete(at, { step: "close it again" });
  const { json: short } = await d.post("/api/desktops", { projectPath: dir, title: "Short" }, { step: "another desktop, with no program" });
  await d.delete(`/api/desktops/${short?.id}`, { step: "its owner closes it" });
  await d.get("/api/desktops", { step: "no desktop is left" });
  // Which states between two an update shows is the clock's: their statuses and the fields are compared.
  const told = (type) => d.bus.items.filter((item) => item.type === type).map((item) => item.payload);
  d.record("the updates", { statuses: distinct(told("desktop.updated").map(({ status }) => status)), fields: Object.keys(told("desktop.updated").at(-1)), windows: Object.keys(told("desktop.windows").at(-1)) });
  d.recordEvents("events", { drop: ["desktop.updated", "desktop.windows"], collapse: ["desktop.action"] });
  await d.stop();
  d.recordAppdir("appdir on disk", { skip: (path) => /agent\/threads/.test(path) });
  d.recordLogs();
}

export default [
  { name: "desktops", about: "a desktop on a private X server: programs, windows, mouse, keyboard, clipboard, pictures, who has control, streams, a restart, an agent's tools", world: WORLD, run: desktop }
];
