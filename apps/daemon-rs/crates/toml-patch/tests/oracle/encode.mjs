// JSON encoding of JS values the plain format cannot hold, shared by the generators and tests/common/mod.rs:
//   {"$n": "<String(number)>"}   -0, non-finite and non-safe-integer numbers ("-nan" keeps the sign bit)
//   {"$b": "<digits>"}           bigint
//   {"$d": [class, ms, text, useSpaceSeparator, iso]}   dates; `text` is what the class was built from
export const lib = await import(
  new URL('../../../../../daemon/node_modules/@decimalturn/toml-patch/dist/toml-patch.js', import.meta.url).href
);

const bits = new DataView(new ArrayBuffer(8));
const negativeNan = (n) => (bits.setFloat64(0, n), (bits.getUint32(0) & 0x80000000) !== 0);
const NEGATIVE_NAN = new Float64Array(new BigUint64Array([0xfff8000000000000n]).buffer)[0];

const DATES = ['LocalDate', 'LocalTime', 'LocalDateTime', 'OffsetDateTime'];

export class Unsupported extends Error {}

export function encode(value) {
  switch (typeof value) {
    case 'string':
      if (!value.isWellFormed()) throw new Unsupported('surrogate');
      return value;
    case 'boolean':
      return value;
    case 'bigint':
      return { $b: String(value) };
    case 'number':
      if (Number.isSafeInteger(value) && !Object.is(value, -0)) return value;
      if (Number.isNaN(value)) return { $n: negativeNan(value) ? '-nan' : 'nan' };
      return { $n: Object.is(value, -0) ? '-0' : String(value) };
    case 'object':
      break;
    default:
      throw new Unsupported(typeof value);
  }
  if (value === null) return null;
  if (Object.prototype.toString.call(value) === '[object Date]') {
    // The published file is minified, class names included.
    const name = DATES.find((n) => value.constructor === lib[n]) ?? value.constructor.name;
    const ms = Number.isNaN(value.getTime()) ? null : value.getTime();
    if (name !== 'Date' && !DATES.includes(name)) throw new Unsupported(name);
    const iso = name === 'Date' && ms === null ? null : value.toISOString();
    return { $d: [name, ms, value.originalFormat ?? iso, value.useSpaceSeparator ?? false, iso] };
  }
  if (Array.isArray(value)) {
    for (let i = 0; i < value.length; i++) if (!(i in value)) throw new Unsupported('hole');
    return value.map(encode);
  }
  const proto = Object.getPrototypeOf(value);
  if ((proto !== null && proto !== Object.prototype) || typeof value.toJSON === 'function') throw new Unsupported('class');
  const out = Object.create(null);
  for (const key of Object.keys(value)) {
    if (!key.isWellFormed()) throw new Unsupported('surrogate');
    if (key === '$n' || key === '$b' || key === '$d') throw new Unsupported('key');
    if (value[key] !== undefined) out[key] = encode(value[key]);
  }
  return out;
}

export function decode(value) {
  if (value === null || typeof value !== 'object') return value;
  if (Array.isArray(value)) return value.map(decode);
  if (value.$b !== undefined) return BigInt(value.$b);
  if (value.$n !== undefined) {
    return { nan: NaN, '-nan': NEGATIVE_NAN, '-0': -0 }[value.$n] ?? Number(value.$n);
  }
  if (value.$d !== undefined) {
    const [name, ms, text, space] = value.$d;
    if (name === 'Date') return new Date(ms ?? NaN);
    const date = new lib[name](text, name === 'LocalTime' ? undefined : space);
    if (!Object.is(date.getTime(), ms ?? NaN)) throw new Unsupported('date');
    return date;
  }
  const out = Object.create(null);
  for (const key of Object.keys(value)) out[key] = decode(value[key]);
  return out;
}

/** Runs `fn`, as {ok: result} or {err: [name, message]}; console.warn goes to `warnings`. */
export function outcome(fn, warnings) {
  const warn = console.warn;
  console.warn = (text) => warnings?.push(text);
  try {
    return { ok: fn() };
  } catch (error) {
    if (error instanceof Unsupported) throw error;
    // An error can quote half of a surrogate pair, which a Rust string cannot hold.
    if (!error.message.isWellFormed()) throw new Unsupported('surrogate');
    return { err: [error.name, error.message] };
  } finally {
    console.warn = warn;
  }
}

/**
 * A table below a date (`x = 1979-05-27` and `[x.y]`) is accepted once and becomes a member of the node's own Date, where
 * reading the same document again finds it. See NOT_PORTED.md.
 */
function readTwice(text) {
  let doc;
  try {
    doc = new lib.TomlDocument(text);
    void doc.toJsObject;
  } catch {
    return;
  }
  try {
    void doc.toJsObject;
  } catch {
    throw new Unsupported('table below a date');
  }
}

/** Fills in the expected results of a recorded input. */
export function evaluate(vector) {
  const [kind, ...args] = vector.call;
  if (/(?<!\\)(?:\\\\)*\\ud[89a-f]/.test(JSON.stringify(vector.call))) throw new Unsupported('surrogate');
  const warnings = [];
  const { parse, stringify, patch, TomlDocument, TomlFormat } = lib;
  const format = (f) => (f && f.$full ? Object.assign(TomlFormat.default(), f.$full) : (f ?? undefined));
  const result = outcome(() => {
    switch (kind) {
      case 'parse':
        return encode(parse(args[0], args[1] ?? undefined));
      case 'stringify':
        return stringify(decode(args[0]), format(args[1]));
      case 'patch':
        return patch(args[0], decode(args[1]), format(args[2]));
      case 'detect':
        return { ...TomlFormat.autoDetectFormat(args[0]) };
      case 'document': {
        [args[0], ...args[2].flatMap(([method, text]) => (method === 'patch' ? [] : [text]))].forEach(readTwice);
        const doc = new TomlDocument(args[0], args[1] ?? undefined);
        const state = () => [doc.toTomlString, encode(doc.toJsObject), dump(doc.cst)];
        const states = [state()];
        for (const [method, value, f] of args[2]) {
          const step = outcome(() => {
            doc[method](method === 'patch' ? decode(value) : value, format(f));
            return state();
          }, warnings);
          states.push(step);
          if (step.err) break;
        }
        return states;
      }
    }
  }, warnings);
  return { ...vector, ...result, ...(warnings.length ? { warnings } : {}) };
}

/** Node types, positions, raws and keys of a tree. */
function dump(nodes) {
  return nodes.map((node) => {
    const { start, end } = node.loc;
    const at = `${node.type} ${start.line}:${start.column}-${end.line}:${end.column}`;
    const children = [node.key, node.type === 'KeyValue' ? node.value : undefined, node.item, ...(node.items ?? [])];
    return [at, node.raw ?? '', ...dump(children.filter((c) => c !== undefined))];
  });
}
