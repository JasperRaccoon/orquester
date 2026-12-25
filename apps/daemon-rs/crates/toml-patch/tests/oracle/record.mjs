// Records every parse/stringify/patch/TomlDocument call of the package's own test suite and of its fuzzers, and writes
// what the published package answers.
//   node --import <tsx> record.mjs <checkout of DecimalTurn/toml-patch at v3.3.0> <directory of the dedent package>
//        <output directory> [fuzz seeds per fuzzer] [first seed] [most characters per fuzzed input]
import { registerHooks } from 'node:module';
import { readdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { encode, evaluate } from './encode.mjs';

const [repo, dedent, out, seeds = '0', first = '1', most = 'Infinity'] = process.argv.slice(2);
const src = join(repo, 'src');
Object.defineProperty(globalThis, '__dirname', { get: () => join(src, /__(?:tests|fixtures)__/.exec(new Error().stack.split('\n')[2])[0]) });
const calls = (globalThis.__calls = []);
const seen = new Set();
let skipped = 0;
globalThis.__record = (kind, build) => {
  try {
    const call = [kind, ...build()];
    const key = JSON.stringify(call);
    if (seen.has(key)) return undefined;
    seen.add(key);
    calls.push(call);
    return call;
  } catch {
    skipped++;
  }
};
globalThis.__encode = encode;

const url = (name) => pathToFileURL(join(src, name)).href;
const recorder = `
  import * as real from ${JSON.stringify(url('index.ts'))};
  const enc = globalThis.__encode, rec = globalThis.__record;
  const format = (f) => f == null ? null : f instanceof real.TomlFormat ? { $full: { ...f } } : JSON.parse(JSON.stringify(f));
  const text = (t) => { if (typeof t !== 'string' || !t.isWellFormed()) throw new Error('bytes'); return t; };
  export * from ${JSON.stringify(url('index.ts'))};
  export const parse = (t, o) => (rec('parse', () => [text(t), o ?? null]), real.parse(t, o));
  export const stringify = (v, f) => (rec('stringify', () => [enc(v), format(f)]), real.stringify(v, f));
  export const patch = (t, v, f) => (rec('patch', () => [text(t), enc(v), format(f)]), real.patch(t, v, f));
  export default patch;
  export const patchCst = patch;
  export const patchLite = patch;
  export class TomlDocument extends real.TomlDocument {
    constructor(t, o) {
      super(t, o);
      this.$steps = [];
      this.$call = () => ['document', text(t), o ?? null, this.$steps];
      (globalThis.__documents ??= []).push(this);
    }
  }
  for (const name of ['patch', 'update', 'overwrite']) {
    TomlDocument.prototype[name] = function (v, f) {
      try { this.$steps?.push([name, name === 'patch' ? enc(v) : text(v), format(f)]); } catch { this.$steps = null; }
      return real.TomlDocument.prototype[name].call(this, v, f);
    };
  }
  export const parseDocument = (t, o) => new TomlDocument(t, o);
`;
const wrapped = new Set(['index.ts', 'patch.ts', 'toml-document.ts', 'patch-lite-entry.ts'].map(url));
registerHooks({
  resolve(specifier, context, next) {
    if (specifier === 'dedent') return next(pathToFileURL(join(dedent, 'dist/dedent.mjs')).href, context);
    if (specifier === 'vitest' || ['smol-toml', '@js-temporal/polyfill'].includes(specifier)) return { url: 'stub:vitest', shortCircuit: true, format: 'module' };
    if (specifier.startsWith('.') && context.parentURL?.includes('/src/')) {
      const base = new URL(specifier, context.parentURL).href.replace(/\/$/, '').replace(/\/src$/, '/src/index');
      const target = base.endsWith('/__fixtures__') ? `${base}/index.ts` : base.endsWith('.ts') ? base : `${base}.ts`;
      if (context.parentURL.includes('/__tests__/') && wrapped.has(target)) {
        return { url: 'stub:recorder', shortCircuit: true, format: 'module' };
      }
      return next(target, context);
    }
    return next(specifier, context);
  },
  load(target, context, next) {
    if (target === 'stub:recorder') return { format: 'module', shortCircuit: true, source: recorder };
    if (target === 'stub:vitest') return { format: 'module', shortCircuit: true, source: 'export const vi = globalThis.vi, expect = globalThis.expect, parse = () => ({}), stringify = () => "", TomlDate = Date, Temporal = {}, { describe, test, it, beforeEach, afterEach, beforeAll, afterAll } = globalThis;' };
    const loaded = next(target, context);
    if (target.endsWith('/validate-cst.test.ts')) loaded.source = String(loaded.source).replace(/patchCst\((?:\(0, \w+\.default\)|parseTOML)\(/g, 'patchCst(String(');
    return loaded;
  },
});

// Just enough of vitest: bodies run, expectations always hold.
const anything = () => {
  const target = () => anything();
  return new Proxy(target, { get: (_, key) => (key === 'then' ? undefined : anything()), apply: () => anything() });
};
globalThis.expect = Object.assign(
  (value) => {
    if (typeof value === 'function') try { value(); } catch {}
    return anything();
  },
  new Proxy({}, {}),
);
for (const name of ['objectContaining', 'stringContaining', 'arrayContaining', 'any', 'anything', 'stringMatching']) globalThis.expect[name] = anything;
globalThis.vi = { spyOn: () => anything(), fn: () => anything(), stubGlobal() {}, unstubAllGlobals() {}, restoreAllMocks() {} };
const queue = [];
const hooks = [];
const each = (register) => (table, ...rest) => (name, body) => {
  for (const row of Array.isArray(table) ? table : []) register(name, () => body(...(Array.isArray(row) ? row : [row])));
};
const test = (name, a, b) => queue.push(typeof a === 'function' ? a : b);
const describe = (name, body) => body();
for (const fn of [test, describe]) Object.assign(fn, { each: each(fn), skip() {}, only: fn, fails: fn, skipIf: () => fn, runIf: () => fn, concurrent: fn, todo() {} });
Object.assign(globalThis, { test, it: test, describe, beforeEach: (f) => hooks.push(f), afterEach() {}, beforeAll: (f) => queue.push(f), afterAll() {} });

const write = (name, list) => {
  const vectors = [];
  for (const call of list) {
    try {
      vectors.push(evaluate({ call }));
    } catch {
      skipped++;
    }
  }
  writeFileSync(join(out, name), `[\n${vectors.map((v) => JSON.stringify(v)).join(',\n')}\n]\n`);
  console.log(name, vectors.length);
};

const log = [console.warn, console.log, console.error];
const warn = console.warn;
if (seeds === '0') {
  for (const file of readdirSync(join(src, '__tests__')).filter((f) => f.endsWith('.test.ts')).sort()) {
    if (/fuzz|smol|temporal|randomizer/.test(file)) continue;
    console.warn = () => {};
    try {
      await import(url(`__tests__/${file}`));
    } catch (error) {
      log[2](file, error.message.split('\n')[0]);
    }
    for (const body of queue.splice(0)) {
      try {
        for (const hook of hooks) hook();
        await body();
      } catch {}
    }
    hooks.length = 0;
    console.warn = warn;
  }
  for (const doc of globalThis.__documents ?? []) if (doc.$steps) globalThis.__record('document', doc.$call);
  for (const kind of ['parse', 'stringify', 'patch', 'document']) write(`suite-${kind}.json`, calls.filter((c) => c[0] === kind));
} else {
  const fuzzers = [];
  for (const [file, name] of [['fuzz-patch', 'fuzzOne'], ['fuzz-patch2', 'fuzzOne2'], ['fuzz-patch3', 'fuzzOne3'], ['fuzz-patch4', 'fuzzOne4']]) {
    fuzzers.push((await import(url(`__tests__/${file}.ts`)))[name]);
  }
  console.warn = () => {};
  for (let seed = +first; seed < +first + +seeds; seed++) {
    for (const fuzz of fuzzers) try { fuzz(seed, 1 + (seed % 4)); } catch {}
  }
  console.warn = warn;
  write('fuzz-patch.json', calls.filter((c) => c[0] === 'patch' && JSON.stringify(c).length <= +most));
}
console.log('skipped', skipped);
