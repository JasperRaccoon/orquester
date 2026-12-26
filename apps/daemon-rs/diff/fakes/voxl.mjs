// A fake voxl: listens on the port it is told, lets in who has the password of its environment, and
// gives every message back. It shows no picture.
import { createServer } from "node:http";
import { daemonRequire } from "../lib/paths.mjs";

if (process.argv.includes("--version")) { console.log("voxl 0.3.4"); process.exit(0); }
const option = (name) => process.argv.find((arg) => arg.startsWith(`--${name}=`))?.slice(name.length + 3);
const { WebSocketServer } = daemonRequire("ws");
const sockets = new WebSocketServer({ noServer: true });
const server = createServer((req, res) => { res.writeHead(req.url === "/healthz" ? 200 : 404).end("ok"); });
server.on("upgrade", (req, socket, head) => {
  if (req.url !== "/ws" || req.headers.authorization !== `Bearer ${process.env.VOXL_PASSWORD}`) return socket.end("HTTP/1.1 401 Unauthorized\r\n\r\n");
  sockets.handleUpgrade(req, socket, head, (opened) => {
    opened.send(`hello,${req.headers.host.startsWith("127.0.0.1:")},${req.headers.origin ?? "no origin"}`);
    opened.send(Buffer.from([0, 1, 2, 3]));
    opened.on("message", (data, binary) => opened.send(data, { binary }));
  });
});
server.listen(Number(option("port")), option("addr"), () => console.error(`[INFO voxl] listening on http://${option("addr")}:${option("port")}`));
process.on("SIGTERM", () => process.exit(0));
