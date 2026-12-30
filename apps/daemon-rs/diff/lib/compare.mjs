// Compares two recordings.
//
// Nothing is blanked out beforehand: two values that are equal are equal. Only where two strings
// differ are they cut into volatile tokens (ids, hashes, timestamps, ports, pids), and then
//  - an id-like token must map one to one over the WHOLE scenario: the id the left daemon gave a
//    session must be, everywhere, the one id the right daemon gave it. A wrong relation shows up as
//    "id relation";
//  - a timestamp only has to be a timestamp of the same shape;
//  - everything between the tokens must be equal.
// Object key order is compared too: it is the wire and the file format.

const HTTP_DATE = "(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun), \\d\\d (?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec) \\d{4} \\d\\d:\\d\\d:\\d\\d GMT";
const TOKEN = new RegExp(
  [
    `(?<uuid>[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})`,
    `(?<iso>\\d{4}-\\d\\d-\\d\\d[T ]\\d\\d[:-]\\d\\d[:-]\\d\\d(?:[.-]\\d{1,9})?(?:Z|[+-]\\d\\d:?\\d\\d)?)`,
    `(?<stamp>(?<![0-9])(?:\\d{8}T\\d{9}Z|\\d{4}-\\d\\d-\\d\\dT\\d\\d-\\d\\d-\\d\\d-\\d{3}Z))`,
    `(?<httpdate>${HTTP_DATE})`,
    // The folder of a prepared Agent Profile: its content's hash, the time in base 36, a random part.
    `(?<version>(?<![A-Za-z0-9])v-[0-9a-f]{12}-[0-9a-z]{8}-[0-9a-f]{8})`,
    // A desktop's screenshot: the time and a count in base 36, a random part.
    `(?<shot>(?<![A-Za-z0-9])00[0-9a-z]{12}[0-9a-f]{6}(?![A-Za-z0-9]))`,
    `(?<bcrypt>\\$2[aby]\\$\\d\\d\\$[./A-Za-z0-9]{53})`,
    `(?<bearer>orq_[A-Za-z0-9_-]{43})`,
    `(?<pairing>(?<=/pair/)[A-Za-z0-9_-]{24})`,
    `(?<secret>(?<![A-Za-z0-9_-])[A-Za-z0-9_-]{43}(?![A-Za-z0-9_-]))`,
    `(?<host>host-[a-z0-9]{8}-[a-z0-9]{1,8}(?![a-z0-9]))`,
    `(?<took>(?<=\\bafter )\\d+(?= ms))`,
    `(?<pid>(?<=\\bpid )\\d+)`,
    // Ids of base64url after a prefix: a secret, its commands, its runs, a vault file's version.
    `(?<b64id>(?<![A-Za-z0-9_])(?:sec|cmd|srun|sa|run|v)_[A-Za-z0-9_-]{16,22}(?![A-Za-z0-9_-]))`,
    // The appdir's installation id, alone or in a box's name: eight hex characters, now and then all digits or all letters.
    `(?<install>(?<=(?<![A-Za-z0-9])orq-)[0-9a-f]{8}(?=-[0-9a-f]{12}(?![0-9a-f]))|^[0-9a-f]{8}$)`,
    // Prefixed random ids (`ke_`, `kg_`, `prt_`…): a digit or a capital after the prefix, so words_like_this stay text.
    `(?<id>(?<![A-Za-z0-9_])k[a-z]_[a-z0-9]{8,}|(?<![A-Za-z0-9_])[a-z]{1,12}[_-](?![0-9a-f]{8}-[0-9a-f]{4}-)(?=[A-Za-z0-9]*[0-9A-Z])[A-Za-z0-9]{8,})`,
    // `v1.<base64url>`-like and bare random tokens: 20 characters or more with a digit and both cases.
    `(?<token>(?<![A-Za-z0-9_-])(?!corrupt-)(?=[A-Za-z0-9_-]*[0-9])(?=[A-Za-z0-9_-]*[a-z])(?=[A-Za-z0-9_-]*[A-Z])[A-Za-z0-9_-]{16,})`,
    `(?<ms>(?<![0-9a-f.])1[6-9]\\d{11}(?![0-9a-f]))`,
    `(?<sec>(?<![0-9a-f.])1[6-9]\\d{8}(?![0-9a-f]))`,
    // The eight digits before an uploaded file's name.
    `(?<short>(?<=^|/)[0-9a-f]{8}(?=-))`,
    // A machine's id is a box's after a colon that a path writes as %3A.
    `(?<hex>(?<=box%3A)[0-9a-f]{12}(?![0-9a-f])|(?<=[0-9a-f]\\.\\.)[0-9a-f]{7,40}(?![A-Za-z0-9])|(?<![A-Za-z0-9])[0-9a-f]{7,40}(?=\\.\\.[0-9a-f])|(?<![A-Za-z0-9])(?:(?=[0-9a-f]*[0-9])(?=[0-9a-f]*[a-f])[0-9a-f]{7,64}|[0-9]{12}|[0-9]{16})(?![A-Za-z0-9])|(?<=^|\\n|\\[main )[0-9]{7,8}(?=$|\\]| ))`
  ].join("|"),
  "g"
);
const ONE_TO_ONE = new Set(["uuid", "bcrypt", "bearer", "secret", "host", "id", "b64id", "token", "pairing", "hex", "install", "short", "version", "shot", "pid", "port"]);

const VARIABLE_LENGTH = new Set(["id", "host", "pid", "took"]);

/** Number fields whose value is a measurement: only that both are numbers of the same kind is compared. */
const MEASURED = /^(?:durationMs|elapsedMs|responseTime|uptime\w*|tookMs|latencyMs|ageMs|loadMs|parkedMs|lastUsedStep|starttime|dev|ino|mtimeMs|pid|port)$/;

/** Marks for recordings: a list whose order carries no promise, and a list compared as a set of shapes. */
export const unordered = (items) => ({ $unordered: items });
/** A listing by name: names with ids in them sort differently on each side. */
export const byName = (map) => ({ $tree: map });
export const distinct = (items) => ({ $distinct: items });

const RANDOM = /^(?=.*[a-z])(?=.*[A-Z])[A-Za-z0-9_-]+$/;
const RANDOM_LENGTHS = new Set([16, 22, 24, 32, 43]);

/** The readable text a cursor or a ref carries in base64url, or null: its content is compared, not its bytes. */
function decodeText(value) {
  if (value.length < 16 || !/^[A-Za-z0-9_-]+$/.test(value)) return null;
  const bytes = Buffer.from(value, "base64url");
  if (bytes.toString("base64url") !== value) return null;
  const text = bytes.toString("utf8");
  return Buffer.from(text, "utf8").equals(bytes) && !/[\u0000-\u001f\u007f]/.test(text) ? text : null;
}

const isObject = (value) => value !== null && typeof value === "object" && !Array.isArray(value);
const plausibleMs = (value) => Number.isInteger(value) && Math.abs(value - Date.now()) < 400 * 86_400_000;
const plausibleSec = (value) => Number.isInteger(value) && Math.abs(value - Date.now() / 1000) < 400 * 86_400;

function cut(text) {
  const literals = [];
  const tokens = [];
  let last = 0;
  for (const match of text.matchAll(TOKEN)) {
    const kind = Object.keys(match.groups).find((name) => match.groups[name] !== undefined);
    literals.push(text.slice(last, match.index));
    tokens.push({ kind, value: match[0] });
    last = match.index + match[0].length;
  }
  literals.push(text.slice(last));
  return { literals, tokens };
}

/** Every string of `value` with the side's own directories, port and secrets replaced by names. */
export function substitute(value, pairs) {
  if (typeof value === "string") {
    let text = value;
    for (const [from, to] of pairs) if (text.includes(from)) text = text.split(from).join(to);
    return text;
  }
  if (Array.isArray(value)) return value.map((item) => substitute(item, pairs));
  if (isObject(value)) return Object.fromEntries(Object.entries(value).map(([key, item]) => [substitute(key, pairs), substitute(item, pairs)]));
  return value;
}

/** The value with every volatile part replaced by its kind: what two unordered items are matched on. */
function shape(value, key = "") {
  if (typeof value === "string") {
    if (RANDOM_LENGTHS.has(value.length) && RANDOM.test(value) && !/^[a-z]{1,12}_/.test(value)) return "<token>";
    const { literals, tokens } = cut(value);
    return literals.map((literal, i) => literal + (tokens[i] ? `<${tokens[i].kind}>` : "")).join("");
  }
  if (typeof value === "number") return MEASURED.test(key) ? "<n>" : plausibleMs(value) ? "<ms>" : plausibleSec(value) ? "<sec>" : value;
  if (Array.isArray(value)) return value.map((item) => shape(item, key));
  if (isObject(value)) return Object.fromEntries(Object.entries(value).map(([k, item]) => [shape(k), shape(item, k)]));
  return value;
}

export class Comparer {
  constructor() {
    this.toRight = new Map();
    this.toLeft = new Map();
    this.diffs = [];
    this.journal = [];
  }

  report(path, why, left, right) { this.diffs.push({ path, why, left, right }); return false; }

  pair(kind, left, right, path) {
    const l = `${kind}:${left}`;
    const r = `${kind}:${right}`;
    if (!this.toRight.has(l) && !this.toLeft.has(r)) {
      this.toRight.set(l, r);
      this.toLeft.set(r, l);
      this.journal.push([l, r]);
      return true;
    }
    if (this.toRight.get(l) === r) return true;
    return this.report(path, "id relation", `${left} (is ${this.toRight.get(l)?.slice(kind.length + 1) ?? "new"} on the right)`, `${right} (is ${this.toLeft.get(r)?.slice(kind.length + 1) ?? "new"} on the left)`);
  }

  strings(left, right, path) {
    if (left === right) return true;
    const decoded = [decodeText(left), decodeText(right)];
    if (decoded[0] !== null && decoded[1] !== null) return this.strings(decoded[0], decoded[1], `${path}<base64url>`);
    // A whole string that is random base64url may happen to have no digit: `cut` would not see it.
    if (left.length === right.length && RANDOM_LENGTHS.has(left.length) && RANDOM.test(left) && RANDOM.test(right)) return this.pair("token", left, right, path);
    const l = cut(left);
    const r = cut(right);
    if (l.tokens.length === 0 || l.tokens.length !== r.tokens.length) return this.report(path, "text", left, right);
    for (let i = 0; i < l.literals.length; i++) if (l.literals[i] !== r.literals[i]) return this.report(path, "text", left, right);
    let same = true;
    for (let i = 0; i < l.tokens.length; i++) {
      const a = l.tokens[i];
      const b = r.tokens[i];
      if (a.kind !== b.kind) same = this.report(path, "text", left, right);
      else if (a.value === b.value) continue;
      else if (a.value.length !== b.value.length && !VARIABLE_LENGTH.has(a.kind)) same = this.report(path, `length of ${a.kind}`, a.value, b.value);
      else if (ONE_TO_ONE.has(a.kind)) same = this.pair(a.kind, a.value, b.value, path) && same;
      else if (a.kind === "iso" && a.value.replace(/\d/g, "0") !== b.value.replace(/\d/g, "0")) same = this.report(path, "time format", a.value, b.value);
    }
    return same;
  }

  values(left, right, path = "", key = "") {
    if (typeof left === "string" && typeof right === "string") return this.strings(left, right, path);
    if (typeof left === "number" && typeof right === "number") {
      if (left === right || (Number.isNaN(left) && Number.isNaN(right))) return true;
      if (key === "pid") return this.pair(key, left, right, path);
      if (key === "port" || key === "host_port" || key === "box_port") return this.pair("port", left, right, path);
      if (MEASURED.test(key) || (plausibleMs(left) && plausibleMs(right)) || (plausibleSec(left) && plausibleSec(right))) return true;
      return this.report(path, "number", left, right);
    }
    if (Array.isArray(left) && Array.isArray(right)) return this.arrays(left, right, path, key);
    if (isObject(left) && isObject(right)) {
      if (left.$unordered && right.$unordered) return this.unordered(left.$unordered, right.$unordered, path);
      if (left.$distinct && right.$distinct) return this.distinct(left.$distinct, right.$distinct, path);
      if (left.$tree && right.$tree) return this.objects(left.$tree, right.$tree, path, false);
      return this.objects(left, right, path);
    }
    if (left === right) return true;
    return this.report(path, "value", left, right);
  }

  arrays(left, right, path, key) {
    const aligned = align(left, right);
    if (aligned) return this.moved(left, right, aligned, path, key);
    let same = true;
    for (let i = 0; i < Math.max(left.length, right.length); i++) {
      if (i >= left.length) same = this.report(`${path}[${i}]`, "only right", undefined, right[i]);
      else if (i >= right.length) same = this.report(`${path}[${i}]`, "only left", left[i], undefined);
      else same = this.values(left[i], right[i], `${path}[${i}]`, key) && same;
    }
    return same;
  }

  /** Rows in another order, or a row too many: said once, and the rest is compared row by row. */
  moved(left, right, { pairs, onlyLeft, onlyRight }, path, key) {
    for (const [i, j] of pairs) this.values(left[i], right[j], `${path}[${i}]`, key);
    for (const i of onlyLeft) {
      const at = onlyRight.findIndex((j) => rowKind(left[i]) === rowKind(right[j]));
      if (at < 0) { this.report(`${path}[${i}]`, "only left", left[i], undefined); continue; }
      const [j] = onlyRight.splice(at, 1);
      this.report(`${path}[${i}]`, "row order", `${rowKind(left[i])} at ${i}`, `at ${j}`);
      this.values(left[i], right[j], `${path}[${i}]`, key);
    }
    for (const j of onlyRight) this.report(`${path}[${j}]`, "only right", undefined, right[j]);
    return false;
  }

  /** Two objects that are equal but for the order of their keys, somewhere inside. */
  keyOrder(left, right, path) {
    if (Array.isArray(left)) return left.every((item, i) => this.keyOrder(item, right[i], `${path}[${i}]`));
    if (!isObject(left) || !isObject(right)) return true;
    const names = [Object.keys(left), Object.keys(right)];
    if (names[0].map((name) => shape(name)).join() !== names[1].map((name) => shape(name)).join()) return this.report(path, "key order", names[0].join(","), names[1].join(","));
    return names[0].every((name, i) => this.keyOrder(left[name], right[names[1][i]], `${path}.${name}`));
  }

  objects(left, right, path, ordered = true) {
    const leftKeys = Object.keys(left);
    const free = new Set(Object.keys(right));
    const partner = new Map();
    for (const key of leftKeys) if (free.delete(key)) partner.set(key, key);
    // A key that is itself an id (a map by session id): its known partner, else the first of its shape.
    for (const key of leftKeys) {
      if (partner.has(key)) continue;
      const candidates = [...free].filter((other) => shape(other) === shape(key));
      const known = candidates.find((other) => this.trial(() => this.strings(key, other, path)));
      if (known !== undefined) { this.strings(key, known, path); free.delete(known); partner.set(key, known); }
    }
    let same = true;
    for (const key of leftKeys) {
      if (!partner.has(key)) same = this.report(`${path}.${key}`, "only left", left[key], undefined);
      else same = this.values(left[key], right[partner.get(key)], `${path}.${key}`, key) && same;
    }
    for (const key of free) same = this.report(`${path}.${key}`, "only right", undefined, right[key]);
    if (same && ordered) {
      const order = leftKeys.map((key) => partner.get(key));
      if (order.some((key, i) => key !== Object.keys(right)[i])) same = this.report(path, "key order", leftKeys.join(","), Object.keys(right).join(","));
    }
    return same;
  }

  /** Runs `attempt` and undoes everything it recorded. */
  trial(attempt) {
    const diffs = this.diffs.length;
    const journal = this.journal.length;
    const ok = attempt();
    this.diffs.length = diffs;
    for (const [l, r] of this.journal.splice(journal)) { this.toRight.delete(l); this.toLeft.delete(r); }
    return ok;
  }

  unordered(left, right, path) {
    const groups = new Map();
    const add = (side) => (item) => {
      const key = JSON.stringify(sorted(shape(item)));
      if (!groups.has(key)) groups.set(key, { left: [], right: [] });
      groups.get(key)[side].push(item);
    };
    left.forEach(add("left"));
    right.forEach(add("right"));
    let same = true;
    const strays = { left: [], right: [] };
    for (const group of groups.values()) {
      for (const item of group.left) {
        let at = group.right.findIndex((other) => this.trial(() => this.values(item, other, path)));
        if (at < 0) at = 0;
        const [other] = group.right.splice(at, 1);
        if (other === undefined) strays.left.push(item);
        else same = this.values(item, other, `${path}{}`) && same;
      }
      strays.right.push(...group.right);
    }
    // What is left has no equal shape: pair it in order so the report shows what changed.
    for (let i = 0; i < Math.max(strays.left.length, strays.right.length); i++) {
      if (i >= strays.left.length) same = this.report(`${path}{}`, "only right", undefined, strays.right[i]);
      else if (i >= strays.right.length) same = this.report(`${path}{}`, "only left", strays.left[i], undefined);
      else same = this.values(strays.left[i], strays.right[i], `${path}{${i}}`) && same;
    }
    return same;
  }

  distinct(left, right, path) {
    const shapes = (items) => new Map(items.map((item) => [JSON.stringify(sorted(shape(item))), item]));
    const l = shapes(left);
    const r = shapes(right);
    let same = true;
    for (const [key, item] of l) if (r.has(key)) same = this.keyOrder(item, r.get(key), `${path}{}`) && same;
    const strays = [[...l].filter(([key]) => !r.has(key)), [...r].filter(([key]) => !l.has(key))].map((list) => list.map(([, item]) => item));
    for (let i = 0; i < Math.max(strays[0].length, strays[1].length); i++) {
      if (i >= strays[0].length) same = this.report(`${path}{}`, "only right", undefined, strays[1][i]);
      else if (i >= strays[1].length) same = this.report(`${path}{}`, "only left", strays[0][i], undefined);
      else if (this.values(strays[0][i], strays[1][i], `${path}{${i}}`)) this.report(`${path}{}`, "value", strays[0][i], strays[1][i]);
      else same = false;
    }
    return same;
  }
}

/** A value with the keys of its objects in alphabetical order. */
function sorted(value) {
  if (Array.isArray(value)) return value.map(sorted);
  return isObject(value) ? Object.fromEntries(Object.keys(value).sort().map((key) => [key, sorted(value[key])])) : value;
}

/** What a row of a list is about: two rows of one kind are worth comparing with each other. */
const KIND_KEYS = ["type", "kind", "activityKind", "role", "event", "nodeId", "method", "name", "step"];
const rowKind = (row) => [row, row?.payload, row?.payload?.activity].map((part) => (isObject(part) ? KIND_KEYS.map((key) => (typeof part[key] === "string" ? shape(part[key]) : "")).join(" ") : "")).join(" ").replace(/\s+/g, " ").trim();

/** The longest common sequence of row kinds, or null when the lists line up as they are. */
function align(left, right) {
  if (left.length === 0 || right.length === 0 || left.length * right.length > 4_000_000 || !left.every(isObject) || !right.every(isObject)) return null;
  const l = left.map(rowKind);
  const r = right.map(rowKind);
  if (l.length === r.length && l.every((kind, i) => kind === r[i])) return null;
  const best = Array.from({ length: l.length + 1 }, () => new Uint32Array(r.length + 1));
  for (let i = l.length - 1; i >= 0; i--) for (let j = r.length - 1; j >= 0; j--) best[i][j] = l[i] === r[j] ? best[i + 1][j + 1] + 1 : Math.max(best[i + 1][j], best[i][j + 1]);
  const out = { pairs: [], onlyLeft: [], onlyRight: [] };
  let i = 0;
  let j = 0;
  while (i < l.length && j < r.length) {
    if (l[i] === r[j]) out.pairs.push([i++, j++]);
    else if (best[i + 1][j] >= best[i][j + 1]) out.onlyLeft.push(i++);
    else out.onlyRight.push(j++);
  }
  while (i < l.length) out.onlyLeft.push(i++);
  while (j < r.length) out.onlyRight.push(j++);
  return out;
}

/** The differences of two recordings (`[{ step, value }]`), step by step. */
export function compareRecordings(left, right) {
  const comparer = new Comparer();
  const failed = [];
  const steps = Math.max(left.length, right.length);
  for (let i = 0; i < steps; i++) {
    const l = left[i];
    const r = right[i];
    comparer.diffs = [];
    if (!l || !r) comparer.report("", `${steps - i} steps only on the ${l ? "left" : "right"}`, l?.step, r?.step);
    else if (l.step !== r.step) comparer.report("", "different step", l.step, r.step);
    else comparer.values(l.value, r.value);
    if (comparer.diffs.length > 0) failed.push({ index: i, step: (l ?? r).step, diffs: comparer.diffs });
    if (l?.step !== r?.step) break;
  }
  return failed;
}

const brief = (value, limit = 260) => {
  const text = value === undefined ? "(absent)" : JSON.stringify(value);
  return text.length > limit ? `${text.slice(0, limit)}… (${text.length} chars)` : text;
};

/** Two long texts, cut to where they part. */
function around(left, right) {
  if (typeof left !== "string" || typeof right !== "string" || Math.max(left.length, right.length) < 200) return [left, right];
  let at = 0;
  while (at < left.length && left[at] === right[at]) at++;
  const from = Math.max(0, at - 60);
  const mark = from > 0 ? "…" : "";
  return [mark + left.slice(from, at + 160), mark + right.slice(from, at + 160)];
}

export function printDiffs(failed, { limit = 12 } = {}) {
  const lines = [];
  for (const { index, step, diffs } of failed) {
    lines.push(`  step ${index} ${step}`);
    for (const { path, why, left, right } of diffs.slice(0, limit)) {
      const [l, r] = around(left, right);
      lines.push(`    @ ${path || "."} (${why})`, `      left:  ${brief(l)}`, `      right: ${brief(r)}`);
    }
    if (diffs.length > limit) lines.push(`    … ${diffs.length - limit} more`);
  }
  return lines.join("\n");
}
