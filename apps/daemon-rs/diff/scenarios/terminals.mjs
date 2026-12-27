import { join } from "node:path";
import { q, seedProject } from "../lib/seed.mjs";
import { until } from "../lib/side.mjs";

/** The shared steps: they run on the tmux backend and on the direct PTY one. */
async function terminals(d, { tmux }) {
  const dir = seedProject(d);
  await d.start();
  await d.events();
  const list = "/api/sessions";
  await d.get(list);
  const make = (body, step) => d.post(list, body, { step: `create ${step}` });
  const one = (await make({ kind: "shell", refId: "bash", projectPath: dir, cols: 100, rows: 30, title: "Uno" }, "bash")).json;
  const two = (await make({ kind: "shell", refId: "sh", projectPath: dir, cwd: join(dir, "src"), initialCommand: "echo typed-$((40+2))" }, "sh with a typed command")).json;
  await make({ kind: "shell", refId: "none", projectPath: dir }, "an unknown shell");
  await make({ kind: "shell", refId: "fish", projectPath: dir }, "a shell that is not installed");
  await make({ kind: "shell", refId: "bash", projectPath: join(dir, "missing") }, "in a folder that is not there");
  await make({ kind: "shell", refId: "bash", projectPath: "/etc" }, "outside the workspaces");
  await make({ kind: "shell", refId: "bash", projectPath: dir, initialCommand: "a\nb" }, "with two lines");
  await make({ kind: "shell", refId: "bash", projectPath: dir, profileId: "p" }, "with a profile");
  await make({ kind: "shell", refId: "bash", projectPath: dir, owner: { kind: "workflow" } }, "with an owner");
  await make({ kind: "agent", refId: "claude", projectPath: dir, resumeConversationId: "../x" }, "resuming a bad id");
  await make({}, "nothing");
  const agent = (await make({ kind: "agent", refId: "claude", projectPath: dir }, "a terminal agent")).json;
  // A terminal agent is "working" while its CLI paints its first screen.
  await d.get(`${list}?projectPath=${q(dir)}`, { pick: (json) => json.map(({ activity, ...session }) => ({ ...session, activity: typeof activity })) });
  await d.get("/api/projects/recent");

  // One socket carries every terminal.
  const socket = await d.socket(`/ws?token=${d.token}`);
  const send = (frame) => socket.ws.send(typeof frame === "string" ? frame : JSON.stringify(frame));
  const frames = () => socket.items.map((item) => (item.text ? JSON.parse(item.text) : { binary: item.binary.length }));
  const output = (id) => frames().filter((frame) => frame.t === "out" && frame.id === id).map((frame) => frame.data).join("");
  send({ t: "ping" });
  await socket.wait((item) => item.text === "{\"t\":\"pong\"}", { what: "a pong" });
  send("{ not json");
  send({ t: "nonsense", id: one.id });
  send({ t: "sub", id: "nobody" });
  send({ t: "sub", id: one.id });
  await until("the first replay arrives", () => frames().some((frame) => frame.t === "out" && frame.id === one.id && frame.replay));
  send({ t: "resize", id: one.id, cols: 90, rows: 25 });
  send({ t: "input", id: one.id, data: "until stty size | grep -q ' 90$'; do sleep 0.1; done; stty size; echo marca-$((20+22)); pwd; echo $TERM $PWD $ORQUESTER_SESSION_ID\r" });
  await until("the command's output arrives", () => /marca-42/.test(output(one.id)));
  await d.post(`${list}/${one.id}/input`, { data: "printf 'acento ñ 漢字 \\033[31mrojo\\033[0m\\n'; env | grep -c '^ORQUESTER_'\r" });
  await until("the coloured line arrives", () => /rojo/.test(output(one.id).split("printf").at(-1)));
  d.record("frames for a terminal nobody has", frames().filter((frame) => frame.id === "nobody"));
  d.record("the kinds of frames", [...new Set(frames().map((frame) => `${frame.t}${frame.replay ? " replay" : ""}: ${Object.keys(frame)}`))].sort());

  // What a client that connects now sees: the settled screen, the same however the output was cut.
  const screen = async (step, id, clean = (text) => text) => {
    const text = await until("the screen settles", async () => {
      const read = async () => {
        const late = await d.socket(`/ws?token=${d.token}`);
        late.ws.send(JSON.stringify({ t: "sub", id }));
        const frame = await late.wait((item) => JSON.parse(item.text).t === "out", { what: "a replay" });
        late.stop();
        return JSON.parse(frame.text).data;
      };
      const first = await read();
      await new Promise((resolve) => setTimeout(resolve, 150));
      return first === (await read()) ? first : null;
    });
    d.record(step, clean(text));
  };
  await screen("the screen of bash", one.id);
  await until("the typed command ran", async () => {
    const stream = await d.socket(`/ws?token=${d.token}`);
    stream.ws.send(JSON.stringify({ t: "sub", id: two.id }));
    const frame = JSON.parse((await stream.wait((item) => JSON.parse(item.text).t === "out")).text);
    stream.stop();
    return /typed-42\r?\n/.test(frame.data);
  });
  // The command is typed when the shell starts: before or after its first prompt.
  await screen("the screen of sh", two.id, (text) => text.replaceAll("$ ", "").trim());
  await d.get(`${list}/nobody/output`);
  await d.post(`${list}/${one.id}/resize`, { cols: 0, rows: 0 });
  await d.post(`${list}/${one.id}/resize`, { cols: 80, rows: 24 });
  await d.post(`${list}/nobody/resize`, { cols: 80, rows: 24 });
  await d.post(`${list}/nobody/input`, { data: "x" });

  await d.put(`${list}/${two.id}`, { title: "Dos ñ" });
  await d.put(`${list}/${two.id}`, { title: "" });
  await d.put(`${list}/${two.id}`, { title: "seeded", seed: true });
  await d.put(`${list}/nobody`, { title: "x" });
  await d.post(`${list}/reorder`, { projectPath: dir, ids: [two.id, one.id, "nobody"] });
  await d.post(`${list}/reorder`, {});
  await d.get(list, { step: "the sessions reordered" });
  const upload = (id, query, body, step) => d.call("POST", `${list}/${id}/upload?${query}`, { body, headers: { "content-type": "application/octet-stream" }, step: `upload ${step}` });
  await upload(one.id, "name=captura%20%C3%B1.png&type=image/png", Buffer.from([1, 2, 3]), "a picture");
  await upload(one.id, "type=image/jpeg", Buffer.from([1]), "without a name");
  await upload(one.id, "name=../../x", "x", "with a path as its name");
  await upload(one.id, "name=empty", "", "nothing");
  await upload("nobody", "name=x", "x", "to nobody");

  // The hooks of a terminal agent report over the unix socket only.
  const report = (id, body, step) => d.post(`${list}/${id}/agent-event`, body, { via: "unix", step: `agent event ${step}` });
  await d.post(`${list}/${agent.id}/agent-event`, { source: "claude", event: "Stop" });
  await report(agent.id, { source: "claude", event: "UserPromptSubmit" }, "a prompt");
  await d.get(list, { step: "sessions with a busy agent" });
  await report(agent.id, { source: "claude", event: "Notification", payload: { message: "permission" } }, "a notification");
  await report(agent.id, { source: "claude", event: "Stop" }, "a stop");
  await report(agent.id, { source: "nobody", event: "Stop" }, "of an unknown source");
  await report("nobody", { source: "claude", event: "Stop" }, "of nobody");
  await d.get(list, { step: "sessions with an idle agent" });

  // An exit ends the stream.
  send({ t: "sub", id: two.id });
  await until("sh is subscribed", () => frames().some((frame) => frame.id === two.id));
  send({ t: "input", id: two.id, data: "exit 3\r" });
  await until("the end frame arrives", () => frames().some((frame) => frame.t === "end" && frame.id === two.id));
  const pongs = () => frames().filter((frame) => frame.t === "pong").length;
  const heard = pongs();
  send({ t: "unsub", id: one.id });
  send({ t: "unsub", id: "nobody" });
  send({ t: "ping" });
  await until("the socket has left bash", () => pongs() > heard);
  await until("sh is gone or exited", async () => !(await d.get(list, { quiet: true })).json.some((session) => session.id === two.id && session.status === "running"));
  await until("the other shells are quiet", async () => (await d.get(list, { quiet: true })).json.every((session) => session.activity?.state !== "working"));
  await d.get(list, { step: "sessions after an exit" });
  await d.delete(`${list}/${two.id}`, { step: "closing the exited session" });
  await d.delete(`${list}/nobody`);

  d.recordEvents("events", { drop: ["session.activity"], collapse: ["session.updated", "session.changed"] });
  await d.restart();
  await d.get(list, { step: "sessions after a restart" });
  if (tmux) {
    await screen("the screen of bash after a restart", one.id);
    await d.post(`${list}/${one.id}/input`, { data: "echo sigue-$((1+1))\r" });
  }
  await d.delete(`${list}/${one.id}`, { step: "closing bash" });
  await d.delete(`${list}/${agent.id}`, { step: "closing the agent" });
  await d.get(list, { step: "no sessions" });
  await d.stop();
  d.recordAppdir();
  // What the agent host reads from the daemon when it comes up.
  d.recordLogs();
}

export default [
  { name: "terminals-tmux", about: "terminal sessions on the tmux backend: REST, the multiplexed WebSocket, uploads, agent events, a restart that keeps them", world: { fakes: ["claude"] }, run: (d) => terminals(d, { tmux: true }) },
  { name: "terminals-direct", about: "the same terminal steps with no tmux on the PATH (direct PTYs, the agent host as a child)", world: { fakes: ["claude"], without: ["tmux"] }, run: (d) => terminals(d, { tmux: false }) }
];
