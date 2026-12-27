// Runs one case on the npm package `yaml` and encodes what it did.
import { createRequire } from "node:module";
const require = createRequire(new URL("../../../../../daemon/package.json", import.meta.url));
export const YAML = require("yaml");
if (require("yaml/package.json").version !== "2.9.1") throw new Error("the port is of yaml 2.9.1");

/** js-yaml 3's booleans, as agent-profile/infra/frontmatter.ts has them. */
const JS_YAML_BOOL = {
  identify: (v) => typeof v === "boolean",
  default: true,
  tag: "tag:yaml.org,2002:bool",
  test: /^(?:[Tt]rue|TRUE|[Ff]alse|FALSE)$/,
  resolve: (s) => s.startsWith("t") || s.startsWith("T")
};
/** A local tag of a caller's. */
const UPPER = { tag: "!up", resolve: (s) => s.toUpperCase() };

export function options(o = {}) {
  const { customTags, ...rest } = o;
  if (customTags === "js-yaml") rest.customTags = (tags) => [JS_YAML_BOOL, ...tags.filter((t) => typeof t === "string" || t.tag !== JS_YAML_BOOL.tag)];
  else if (customTags) rest.customTags = customTags.map((t) => (t === "!up" ? UPPER : t));
  return rest;
}

/** JS values as JSON: `{"$": kind, v}` for what JSON lacks, `def`/`ref` for shared and circular references. */
export function encode(value) {
  const counts = new Map();
  const isObj = (v) => v !== null && typeof v === "object";
  const children = (v) => (v instanceof Map ? [...v].flat() : v instanceof Set ? [...v] : v instanceof Date || Buffer.isBuffer(v) ? [] : Object.values(v));
  const count = (v) => {
    if (!isObj(v)) return;
    const n = counts.get(v) ?? 0;
    counts.set(v, n + 1);
    if (n === 0) children(v).forEach(count);
  };
  count(value);
  const ids = new Map();
  const enc = (v) => {
    if (v === undefined) return { $: "u" };
    // The value of a `!!merge` scalar; the port has the string.
    if (typeof v === "symbol") return v.description;
    if (typeof v === "string") {
      if (!v.isWellFormed()) return v.toWellFormed();
      return v;
    }
    if (typeof v === "number") return !Number.isSafeInteger(v) || Object.is(v, -0) ? { $: "n", v: Object.is(v, -0) ? "-0" : String(v) } : v;
    if (!isObj(v)) return v;
    if (counts.get(v) > 1) {
      if (ids.has(v)) return { $: "ref", id: ids.get(v) };
      ids.set(v, ids.size);
      return { $: "def", id: ids.get(v), v: body(v) };
    }
    return body(v);
  };
  const body = (v) => {
    if (v instanceof Date) return { $: "d", v: Number.isNaN(v.getTime()) ? null : v.getTime() };
    if (Buffer.isBuffer(v)) return { $: "b", v: v.toString("base64") };
    if (v instanceof Map) return { $: "m", v: [...v].map(([k, w]) => [enc(k), enc(w)]) };
    if (v instanceof Set) return { $: "s", v: [...v].map(enc) };
    if (Array.isArray(v)) return Array.from(v, enc);
    // The key of an aliased `<<`: gen.mjs leaves the case out.
    if (Object.getOwnPropertySymbols(v).length) return "Symbol(<<)";
    // As pairs, since `__proto__` and the order of integer-like keys do not survive an object literal.
    return { $: "o", v: Object.entries(v).map(([k, w]) => [k.toWellFormed(), enc(w)]) };
  };
  return enc(value);
}
export function decode(json) {
  const defs = new Map();
  const dec = (j) => {
    if (Array.isArray(j)) return j.map(dec);
    if (j === null || typeof j !== "object") return j;
    switch (j.$) {
      case "u": return undefined;
      case "n": return Number(j.v);
      case "d": return new Date(j.v ?? NaN);
      case "b": return Buffer.from(j.v, "base64");
      case "m": return new Map(j.v.map(([k, v]) => [dec(k), dec(v)]));
      case "s": return new Set(j.v.map(dec));
      case "o": {
        const o = {};
        for (const [k, v] of j.v) Object.defineProperty(o, k, { value: dec(v), enumerable: true, writable: true, configurable: true });
        return o;
      }
      case "def": { const v = dec(j.v); defs.set(j.id, v); return v; }
      case "ref": return defs.get(j.id);
    }
    throw new Error(`bad encoding ${JSON.stringify(j)}`);
  };
  return dec(json);
}
function circular(v, path = new Set()) {
  if (v === null || typeof v !== "object") return false;
  if (path.has(v)) return true;
  path.add(v);
  const kids = v instanceof Map ? [...v].flat() : v instanceof Set ? [...v] : v instanceof Date || Buffer.isBuffer(v) ? [] : Object.values(v);
  const c = kids.some((k) => circular(k, path));
  path.delete(v);
  return c;
}
const wf = (s) => (typeof s === "string" ? s.toWellFormed() : s);
const attempt = (fn, map = (x) => x) => {
  try { return map(fn()); } catch (e) { return { e: [e.name, wf(e.message), ...(e.code ? [e.code] : [])] }; }
};
const value = (v) => (circular(v) ? { circular: true } : { v: encode(v) });
const err = (e) => [e.code, wf(e.message), e.pos, e.linePos ? e.linePos.map((p) => [p.line, p.col]) : null];
const text = (s) => ({ s: wf(s) });

const observe = (doc, so) => ({
  ...(doc.errors.length ? { errors: doc.errors.map(err) } : {}),
  ...(doc.warnings.length ? { warnings: doc.warnings.map(err) } : {}),
  js: attempt(() => doc.toJS(), value),
  text: doc.errors.length ? null : attempt(() => doc.toString(options(so)), text)
});

/** `{src, o, so}`: options of the parse, options of `toString`. */
export function runDoc(c) {
  return attempt(() => YAML.parseDocument(c.src, options(c.o)), (doc) => observe(doc, c.so));
}
export function runAll(c) {
  return attempt(() => YAML.parseAllDocuments(c.src, options(c.o)), (docs) => ({ docs: Array.isArray(docs) ? [...docs].map((d) => observe(d, c.so)) : [] }));
}
export function runParse(c) {
  return attempt(() => YAML.parse(c.src, options({ logLevel: "error", ...c.o })), value);
}
export function runStringify(c) {
  return attempt(() => YAML.stringify(decode(c.v), options(c.o)), (s) => ({ s: wf(s ?? "") }));
}
/** `{src, o, ops}`: edits of a parsed document, with the result of each. */
export function runEdit(c) {
  return attempt(() => YAML.parseDocument(c.src, options(c.o)), (doc) => {
    if (doc.errors.length) return { skipped: true };
    const node = (p) => (p.length ? doc.getIn(p, true) : doc.contents);
    const results = c.ops.map(([op, ...a]) =>
      attempt(() => {
        switch (op) {
          case "set": return doc.set(a[0], decode(a[1])), null;
          case "setIn": return doc.setIn(a[0], decode(a[1])), null;
          case "setNode": return doc.setIn(a[0], doc.createNode(decode(a[1]), options(a[2]))), null;
          case "addIn": return doc.addIn(a[0], decode(a[1])), null;
          case "addPair": return doc.addIn(a[0], doc.createPair(a[1], decode(a[2]))), null;
          case "delete": return doc.delete(a[0]);
          case "deleteIn": return doc.deleteIn(a[0]);
          case "hasIn": return doc.hasIn(a[0]);
          case "alias": { if (!YAML.isNode(node(a[0]))) return "no node"; const al = doc.createAlias(node(a[0]), a[1] ?? undefined); doc.setIn(a[2], al); return al.source; }
          case "comment": { const n = node(a[0]); if (!YAML.isNode(n)) return "no node"; n[a[1]] = a[2]; return null; }
          case "docComment": doc[a[0]] = a[1]; return null;
          case "rename": { let n = 0; YAML.visit(doc, { Scalar(_, s) { if (s.value === a[0]) { s.value = a[1]; n++; } } }); return n; }
          case "schema": return doc.setSchema(a[0], options(a[1])), null;
        }
        throw new Error(op);
      })
    );
    return { results, ...observe(doc, c.so) };
  });
}
export const RUN = { doc: runDoc, all: runAll, parse: runParse, stringify: runStringify, edit: runEdit };
