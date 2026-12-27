// A fake `tailscale`: the CLI calls the daemon makes, answered from $DIFF_FAKE_STATE/tailscale.json,
// which the scenario writes. No daemon behind it, no network. A user who is not the operator is
// refused as the real one refuses, unless the fake `sudo` called.
import { appendFileSync, existsSync, readFileSync, writeFileSync } from "node:fs";
import { userInfo } from "node:os";
import { join } from "node:path";

const dir = process.env.DIFF_FAKE_STATE;
const file = join(dir, "tailscale.json");
const state = { backend: "Stopped", name: "", certs: true, operator: "", sudo: false, serve: {}, peers: [], ...(existsSync(file) ? JSON.parse(readFileSync(file, "utf8")) : {}) };
const save = () => writeFileSync(file, JSON.stringify(state));
const args = process.argv.slice(2);
const root = process.env.DIFF_FAKE_ROOT === "1";
appendFileSync(join(dir, "tailscale.log"), `${JSON.stringify({ args, root })}\n`);
const say = (value) => { console.log(typeof value === "string" ? value : JSON.stringify(value, null, 2)); process.exit(0); };
const refuse = (text) => { console.error(text); process.exit(1); };
const change = () => {
  if (!root && state.operator !== userInfo().username) refuse(`${args[0] === "serve" ? "sending serve config: " : ""}Access denied: ${args[0]} config denied\n\nUse 'sudo tailscale ${args.join(" ")}'.\nTo not require root, use 'sudo tailscale set --operator=$USER' once.`);
};

const [command, second] = args;
if (command === "status" && second === "--json") {
  const node = (id, name, os, ip, rest = {}) => ({ ID: id, HostName: name, DNSName: `${name.toLowerCase()}.tail0000.ts.net.`, OS: os, TailscaleIPs: [ip, "fd7a:115c:a1e0::1"], Online: true, LastSeen: "0001-01-01T00:00:00Z", ...rest });
  say({
    Version: "1.90.0",
    BackendState: state.backend,
    ...(state.backend === "Running" ? { TailscaleIPs: ["100.64.0.1"], CertDomains: state.certs ? [state.name] : null, Self: { ...node("nSelf", "Server", "linux", "100.64.0.1"), DNSName: state.name ? `${state.name}.` : "" }, Peer: Object.fromEntries(state.peers.map(([id, name, os, ip, rest]) => [`nodekey:${id}`, node(id, name, os, ip, rest)])) } : {})
  });
}
if (command === "debug" && second === "prefs") say({ ControlURL: "https://controlplane.example.invalid", ...(state.operator ? { OperatorUser: state.operator } : {}) });
if (command === "serve" && second === "status") {
  const ports = Object.entries(state.serve);
  say(ports.length === 0 ? {} : { TCP: Object.fromEntries(ports.map(([port]) => [port, { HTTPS: true }])), Web: Object.fromEntries(ports.map(([port, target]) => [`${state.name}:${port}`, { Handlers: { "/": { Proxy: target } } }])) });
}
if (command === "serve") {
  change();
  const port = /^--https=(\d+)$/.exec(args.find((arg) => arg.startsWith("--https=")) ?? "")?.[1];
  if (!port) refuse(`unknown serve call: ${args.join(" ")}`);
  if (args.at(-1) === "off") { if (!state.serve[port]) refuse("error: failed to remove web serve: handler does not exist"); delete state.serve[port]; } else state.serve[port] = args.at(-1);
  save();
  say(args.at(-1) === "off" ? "" : `Available within your tailnet:\n\nhttps://${state.name}:${port}/\n|-- proxy ${args.at(-1)}\n\nServe started and running in the background.`);
}
if (command === "set" && /^--operator=/.test(second ?? "")) {
  change();
  state.operator = second.slice("--operator=".length);
  save();
  process.exit(0);
}
refuse(`the fake tailscale has no answer to: ${args.join(" ")}`);
