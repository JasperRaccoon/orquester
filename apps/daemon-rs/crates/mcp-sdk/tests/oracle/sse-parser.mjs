// `eventsource-parser` over streams cut anywhere: `[chunks, what each gave]`.
import { dependency, golden } from "./lib.mjs";
const { createParser } = await dependency("eventsource-parser");

let seed = 7;
const random = (n) => { seed = (seed * 1103515245 + 12345) % 2147483648; return Math.floor((seed / 2147483648) * n); };
const pick = (list) => list[random(list.length)];
const pieces = ["\n", "\r\n", "\r", "\n\n", "\r\n\r\n", "\r\r", "data: a", "data:b", "data", "data:  two", "data: é😀", "event: message", "event: endpoint", "event:", "event", "id: 1", "id:", "id: a\u0000b", "id", "retry: 100", "retry: 1x", "retry:", "retry: 0010", "retry: 99999999999", ": comment", ":", "nonsense", "Data: x", " data: x", "data : x", "\ufeff", "ï»¿", "data: {\"a\":\n", ":\n\n", "id: 5\ndata: x\n\n", "event: ping\n\n"];
const cases = [["data: a\n\n"], ["\ufeffdata: a\n\n"], ["ï»¿data: a\n\n"], ["ï»¿", "data: a\n\n"], ["data: a\r", "\n\r\n"], ["data: a\r\r"], ["data: a\r\r", ""], ["data: a\r\r", "x"], ["da", "ta", ": a", "\n", "\n"], [""], ["\n\n\n"], [`data: ${"x".repeat(5000)}`, "\n", "\n"]];
for (let i = 0; i < 1500; i += 1) {
  let text = "";
  for (let n = random(14); n >= 0; n -= 1) text += pick(pieces) + (random(2) ? pick(["\n", "\r\n", "\r"]) : "");
  const chunks = [];
  while (text) { const cut = random(4) ? 1 + random(12) : text.length; chunks.push(text.slice(0, cut)); text = text.slice(cut); }
  // Half a surrogate pair is not something a TextDecoder gives.
  cases.push(chunks.some((c) => !c.isWellFormed()) ? [chunks.join("")] : chunks);
}
golden("sse-parser", cases.map((chunks) => {
  let now;
  const parser = createParser({ onEvent: (e) => now.push({ id: e.id ?? null, event: e.event ?? null, data: e.data }), onRetry: (ms) => now.push(ms) });
  return [chunks, chunks.map((c) => { now = []; parser.feed(c); return now; })];
}));
