// Tool names, and messages over a pipe cut anywhere.
import { golden, sdk } from "./lib.mjs";
const { validateToolName } = await sdk("shared/toolNameValidation.js");
const { ReadBuffer, serializeMessage } = await sdk("shared/stdio.js");

const names = ["", "a", "get_x", "a.b-c", "-a", "a-", ".a", "a.", "-.", "a b", "a,b", "a/b", "é", "a😀b", "a b,c/d d", "\"", "\n", "-a b.", "x".repeat(128), "x".repeat(129), "é".repeat(129), "😀".repeat(64), "😀".repeat(65)];
const message = (id) => ({ jsonrpc: "2.0", id, method: "é😀", params: { a: [1, 2.5, null], __b: "\u2028\n" } });
const bytes = Buffer.from([1, 2].map((i) => serializeMessage(message(i))).join("") + "{\"jsonrpc\":\"2.0\",\"method\":\"crlf\"}\r\n\n{nope\n5\n{\"a\":1}\n\r\n{\"jsonrpc\":\"2.0\",\"id\":\"\r\",\"result\":{}}\r\r\n");
const pipes = [bytes.length, 1, 7, 64].map((size) => {
  const buffer = new ReadBuffer(), read = [];
  for (let at = 0; at < bytes.length; at += size) {
    buffer.append(bytes.subarray(at, at + size));
    for (;;) {
      try { const m = buffer.readMessage(); if (m === null) break; read.push(serializeMessage(m)); } catch (e) { read.push({ name: e.name, message: e.message }); }
    }
  }
  return { size, read };
});
golden("shared", { names: names.map((n) => [n, validateToolName(n)]), bytes: bytes.toString("base64"), pipes });
