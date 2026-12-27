// Writes the generated vectors: config-shaped documents with comments and random changes (corpus-patch.json), documents
// edited step by step (corpus-document.json), malformed and unusual texts (corpus-parse.json), random values and
// formats (corpus-stringify.json), detected formats (corpus-detect.json) and the daemon's own edits
// (daemon-edits.json).
//   node generate.mjs [output directory] [seeds] [first seed]
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { decode, encode, evaluate, lib } from './encode.mjs';

const [out = fileURLToPath(new URL('../golden', import.meta.url)), seeds = '1', first = '1'] = process.argv.slice(2);
const { parse, LocalDate, LocalTime, LocalDateTime, OffsetDateTime } = lib;

function mulberry(seed) {
  let a = (seed * 2654435761) >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
let random = mulberry(1);
const int = (n) => Math.floor(random() * n);
const pick = (list) => list[int(list.length)];
const chance = (p) => random() < p;

const HOST_CONFIG = `# Grok config — hand-edited notes survive every edit
[cli]
installer = "npm"
auto_update = true

[marketplace]
default_skills_installs_purged = true

  [[marketplace.sources]]
  name = "xAI Official"
  git = "https://example.com/plugin-marketplace.git"

[ui]
max_thoughts_width = 120
permission_mode = "always-approve"

# Claude's hooks would double-report status: keep them off.
[compat.claude]
hooks = false

[plugins]
enabled = [
  "superpowers",
  "hookify", # the rule writer
  "feature-dev",
  "lua-lsp"
]

# Serena, for symbol search
[mcp_servers.serena]
command = "serena"
args = ["start-mcp-server"]
env = { SERENA_TOKEN = "redacted" }

[mcp_servers.jira]
command = "node"

[mcp_servers.jira.env]
JIRA_API_TOKEN = "redacted"
`;

// --- documents ---------------------------------------------------------------------------------------------------

const KEYS = ['a', 'b', 'name', 'model', 'env', 'args', 'mcp-servers', '"quoted key"', "'lit.key'", 'ñandú', '1', '02', '""', 'x', 'y', 'z', '"é✓"'];
const COMMENTS = ['# note', '#', '# ñ ✓ 🚀 keep', '#x = 1', '# [table]', '   # indented'];
const SCALARS = [
  '1', '-7', '+3', '1_000', '0xFF', '0xdead_beef', '0o17', '0b1010', '9007199254740993', '1.0', '1.50', '-0.0', '3.14e-10', '1e3', '6.02E+23', 'inf', '-inf', 'nan', '-nan',
  'true', 'false', '""', '"text"', "'literal'", '"esc \\"q\\" \\t \\u00e9 \\U0001F600"', '"🚀 ñ"', "'C:\\path\\x'",
  '"""\nmulti\nline\n"""', '"""one \\\n   two \\\n   three"""', "'''\nraw\n  lines'''", '"""quote "" in"""',
  '1979-05-27', '07:32:00', '07:32:00.5', '1979-05-27T07:32:00Z', '1979-05-27 07:32:00-07:00', '1979-05-27T07:32:00.999999', '1979-05-27T07:32',
];
const scalar = () => pick(SCALARS);
const comment = () => pick(COMMENTS);

function inlineValue(depth, multiline) {
  const r = random();
  if (depth === 0 || r < 0.65) return scalar();
  const count = int(4);
  if (r < 0.85) {
    const items = Array.from({ length: count }, () => inlineValue(depth - 1, multiline));
    if (multiline && chance(0.5)) {
      let text = '[\n';
      items.forEach((item, i) => {
        if (chance(0.2)) text += `  ${comment()}\n`;
        const last = i === count - 1;
        const comma = !last || chance(0.5) ? ',' : '';
        text += chance(0.15) && !last ? `  ${item}, ` : `  ${item}${comma}${chance(0.3) ? ` ${comment()}` : ''}\n`;
      });
      if (chance(0.15)) text += `  ${comment()}\n`;
      return `${text}${text.endsWith('\n') ? '' : '\n'}]`;
    }
    const pad = chance(0.3) ? ' ' : '';
    return `[${pad}${items.join(pick([', ', ',', ' , ']))}${count && chance(0.15) ? ',' : ''}${pad}]`;
  }
  const seen = new Set();
  const items = [];
  for (let i = 0; i < count; i++) {
    const key = pick(KEYS);
    if (seen.has(key)) continue;
    seen.add(key);
    items.push(`${key}${chance(0.15) ? '.sub' : ''} = ${inlineValue(depth - 1, multiline)}`);
  }
  if (multiline && chance(0.35)) {
    let text = '{\n';
    items.forEach((item, i) => {
      text += `  ${item}${i < items.length - 1 || chance(0.4) ? ',' : ''}${chance(0.3) ? ` ${comment()}` : ''}\n`;
    });
    return `${text}}`;
  }
  const pad = chance(0.7) ? ' ' : '';
  return `{${pad}${items.join(', ')}${pad}}`;
}

function body(indent) {
  let text = '';
  const seen = new Set();
  for (let i = int(5); i > 0; i--) {
    const key = pick(KEYS);
    if (seen.has(key)) continue;
    seen.add(key);
    if (chance(0.2)) text += `${indent}${comment()}\n`;
    if (chance(0.1)) text += '\n';
    const dotted = chance(0.15) ? pick(['.deep', '.deep.er', ' . spaced']) : '';
    text += `${indent}${key}${dotted}${pick([' = ', ' = ', '=', '   = '])}${inlineValue(2, true)}${chance(0.25) ? pick([' ', '  ', '\t', '']) + comment() : ''}\n`;
    if (dotted && chance(0.4)) text += `${indent}${key}.other = ${scalar()}\n`;
  }
  return text;
}

function document() {
  if (chance(0.04)) return HOST_CONFIG;
  let text = chance(0.3) ? `${comment()}\n${chance(0.5) ? '\n' : ''}` : '';
  text += body('');
  const headers = new Set();
  for (let i = int(5); i > 0; i--) {
    const depth = 1 + int(3);
    const path = Array.from({ length: depth }, () => pick(KEYS)).join('.');
    const array = chance(0.3);
    if (headers.has(path)) continue;
    if (!array) headers.add(path);
    const indent = chance(0.15) ? '  ' : '';
    if (chance(0.8)) text += '\n';
    if (chance(0.3)) text += `${indent}${comment()}\n${chance(0.2) ? '\n' : ''}`;
    for (let n = array ? 1 + int(3) : 1; n > 0; n--) {
      text += `${indent}${array ? '[[' : '['}${path}${array ? ']]' : ']'}${chance(0.2) ? ` ${comment()}` : ''}\n${body(indent)}`;
      if (n > 1 && chance(0.5)) text += '\n';
      if (array && chance(0.15)) text += `${indent}[${path}.nested]\n${body(indent)}`;
    }
  }
  if (chance(0.1)) text = text.replace(/\n+$/, '');
  if (chance(0.1)) text = text.replaceAll('\n', '\r\n');
  if (chance(0.04)) text = `\ufeff${text}`;
  return text;
}
function validDocument() {
  for (;;) {
    const text = document();
    try {
      encode(parse(text));
      return text;
    } catch {}
  }
}

// --- values ------------------------------------------------------------------------------------------------------

const NAMES = ['a', 'b', 'c', 'name', 'model', 'env', 'new key', 'ñandú', '1', '10', '', 'x.y', "it's", 'tab\there', 'deep', 'other', 'sub'];
const STRINGS = ['', 'text', 'with "quotes"', "it's", 'back\\slash', 'line\nbreak', 'crlf\r\nbreak', '\ttab', '🚀 ñ', '\u0000\u0001\u001f\u007f', '"""', "'''", 'trailing\n', '\nleading', 'a very long string that goes on and on, to see whether anything wraps it when it is written'];
const NUMBERS = [0, 1, -1, 42, 1.5, -0.25, 1e21, 1e-7, 123456789012, Number.MAX_SAFE_INTEGER, 2 ** 53, 1e100, -0, NaN, Infinity, -Infinity, 0.1 + 0.2, 5e-324];
const DATES = [
  () => new Date(0), () => new Date(Date.UTC(2024, 1, 29, 12, 30, 15, 250)), () => new Date(Date.UTC(1999, 11, 31)), () => new LocalDate('2020-02-03'),
  () => new LocalTime('10:20:30.125'), () => new LocalTime('10:20'), () => new LocalDateTime('2020-02-03T04:05:06'), () => new LocalDateTime('2020-02-03 04:05:06.7', true),
  () => new OffsetDateTime('2020-02-03T04:05:06Z'), () => new OffsetDateTime('2020-02-03T04:05:06.123+05:30'),
];
function value(depth) {
  const r = random();
  if (r < 0.25) return pick(STRINGS);
  if (r < 0.5) return pick(NUMBERS);
  if (r < 0.6) return chance(0.5);
  if (r < 0.7) return pick(DATES)();
  if (r < 0.73) return pick([10n ** 30n, -5n, 2n ** 63n]);
  if (depth === 0) return 'leaf';
  if (r < 0.87) return Array.from({ length: int(4) }, chance(0.4) ? () => table(depth - 1) : () => value(depth - 1));
  return table(depth - 1);
}
function table(depth) {
  const result = {};
  for (let i = int(5); i > 0; i--) result[pick(NAMES)] = value(depth);
  return result;
}

// --- changes -----------------------------------------------------------------------------------------------------

const isTable = (v) => typeof v === 'object' && v !== null && !Array.isArray(v) && !(v instanceof Date);
function containers(root) {
  const found = [root];
  for (const item of found) {
    for (const child of Array.isArray(item) ? item : Object.values(item)) if (Array.isArray(child) || isTable(child)) found.push(child);
  }
  return found;
}
function shuffled(object) {
  const entries = Object.entries(object);
  for (let i = entries.length - 1; i > 0; i--) {
    const j = int(i + 1);
    [entries[i], entries[j]] = [entries[j], entries[i]];
  }
  for (const [key] of entries) delete object[key];
  for (const [key, child] of entries) object[key] = child;
}
function change(root) {
  const target = pick(containers(root));
  if (Array.isArray(target)) {
    const at = int(target.length + 1);
    const like = () => (target.length && isTable(target[0]) && chance(0.8) ? table(1) : value(1));
    switch (int(7)) {
      case 0: return void target.splice(at, 0, like());
      case 1: return void target.splice(at, 1);
      case 2: return void (at < target.length && (target[at] = like()));
      case 3: return void target.push(like());
      case 4: return void target.reverse();
      case 5: return void (target.length > 1 && target.push(target.shift()));
      default: return void target.splice(0, target.length, ...(chance(0.5) ? [] : [like(), like()]));
    }
  }
  const keys = Object.keys(target);
  const key = pick(keys.length ? keys : ['a']);
  switch (int(8)) {
    case 0: return void delete target[key];
    case 1:
    case 2: return void (target[key] = value(2));
    case 3:
    case 4: return void (target[pick(NAMES)] = value(2));
    case 5: { // rename in place
      const entries = Object.entries(target);
      for (const k of keys) delete target[k];
      for (const [k, child] of entries) target[k === key ? `${k}2` : k] = child;
      return undefined;
    }
    case 6: return void shuffled(target);
    default: {
      const child = target[key];
      if (typeof child === 'number') target[key] = child + 1;
      else if (typeof child === 'string') target[key] = `${child}!`;
      else if (typeof child === 'boolean') target[key] = !child;
      return undefined;
    }
  }
}

function format() {
  if (chance(0.55)) return null;
  const f = {};
  const maybe = (name, options, p = 0.25) => chance(p) && (f[name] = pick(options));
  maybe('newLine', ['\n', '\r\n', 'CRLF']);
  maybe('trailingNewline', [0, 1, 2, true, false]);
  maybe('trailingComma', [true, false]);
  maybe('bracketSpacing', [true, false]);
  maybe('leadingBom', [true, false], 0.1);
  maybe('inlineTableStart', [0, 1, 2, 3]);
  maybe('truncateZeroTimeInDates', [true, false]);
  maybe('useTabsForIndentation', [true, false]);
  maybe('indentWidth', [1, 2, 4]);
  maybe('minimumDecimals', [0, 1, 3]);
  maybe('minimumTimeDecimals', [0, 2, 3, 6]);
  maybe('updateOrder', [true], 0.35);
  maybe('multilineTable', [true, false, 0, 1, 2, 'auto', 'parent']);
  maybe('multilineArray', [true, false, 0, 1, 2, 'auto', 'parent']);
  maybe('escapeSequenceUpperCase', [true, false]);
  return f;
}

// --- vectors -----------------------------------------------------------------------------------------------------

const collect = (name, count, build) => {
  const vectors = [];
  for (let i = 0; i < count; i++) {
    random = mulberry(+first * 100003 + i);
    try {
      vectors.push(JSON.stringify(evaluate({ call: build(i) })));
    } catch (error) {
      if (process.env.DEBUG) console.log(i, error);
    }
  }
  writeFileSync(join(out, name), `[\n${vectors.join(',\n')}\n]\n`);
  console.log(name, vectors.length);
};
const changed = (text, most) => {
  const root = parse(text);
  for (let n = 1 + int(most); n > 0; n--) change(root);
  return encode(root);
};
const scale = +seeds;
collect('corpus-patch.json', 700 * scale, () => {
  const text = validDocument();
  return ['patch', text, changed(text, 3), format()];
});
collect('corpus-document.json', 60 * scale, () => {
  const initial = validDocument();
  const steps = [];
  const doc = new lib.TomlDocument(initial);
  for (let n = 1 + int(3); n > 0; n--) {
    const step = [pick(['patch', 'patch', 'update', 'overwrite'])];
    if (step[0] === 'patch') step.push(changed(doc.toTomlString, 2), chance(0.8) ? null : format());
    else if (chance(0.3)) step.push(validDocument(), null);
    else {
      const next = doc.toTomlString;
      const at = int(next.length);
      step.push(next.slice(0, at) + pick(['\n', '1', '# c\n', '']) + next.slice(at + int(2)), null);
    }
    steps.push(step);
    try {
      doc[step[0]](step[0] === 'patch' ? decode(step[1]) : step[1]);
    } catch {
      break;
    }
  }
  return ['document', initial, chance(0.8) ? null : { integersAsBigInt: pick([true, false]) }, steps];
});
const ODD = ['"', "'", '\\', '\n', '\r', '\t', '=', '.', ',', '[', ']', '{', '}', '#', '0', '_', '-', '+', 'e', 'x', ' ', '\u0000', '\u007f', 'é', '🚀', '"""', "'''", '\ufeff', '\\u12', '\\x41', '\\e', ':', 'T', 'Z', 'nan', 'true'];
const LITERALS = [
  '0', '-0', '+0', '00', '01', '+01', '1_', '_1', '1__0', '0x', '0xG', '0x_1', '0o8', '0b2', '0X1', '+0x1', '1.', '.1', '1._0', '1_.0', '1e', '1e+', '1e_1', '1.e1', '1.0e01', '9223372036854775807', '99999999999999999999', '0xffffffffffffffffff',
  'Inf', '+inf', 'infinity', '+nan', 'True', 'truefalse', 'nope', '', '1979-05-27', '1979-13-01', '1979-02-30', '2000-02-29', '1900-02-29', '1979-5-27', '07:32', '07:32:60', '24:00:00', '07:32:00.', '07:32:00.123456789', '1979-05-27T', '1979-05-27T07:32:00+25:00', '1979-05-27T07:32:00-00:00', '1979-05-27t07:32:00z', '1979-05-27  07:32:00',
  '"\\q"', '"\\u00zz"', '"\\ud800"', '"\\U00110000"', '"unterminated', "'unterminated", '"""x', "'''x", '"""x""""', '"""x"""""', '"""x""""""', "''''x'''", '"a\nb"', '"\\\n"', '"""\\\n\n   x"""', '"""\\ x"""', '"tab\there"', '[', '[1', '[1,', '[,]', '[1,,2]', '[1 2]', '[1]]', '{', '{a=1', '{a=1,}', '{,}', '{a=1 b=2}', '{a=1, a=2}', '{a.b=1, a=2}', '{\n a = 1 # c\n}', '1 2', '1 # ok', '1 x',
];
const DOCS = [
  '', '\n', ' ', '#', '# c', '\ufeff', '\ufeffa = 1', 'a', 'a =', '= 1', 'a = 1 b = 2', 'a = 1\na = 2', 'a.b = 1\na = 2', 'a = 1\na.b = 2', '[a]\n[a]', '[a.b]\n[a]\n[a.b]', '[[a]]\n[a]', '[a]\n[[a]]', 'a = []\n[[a]]', 'a = {}\n[a.b]', '[a]\nb.c = 1\n[a.b]', '[a.b.c]\n[a]\nb.d = 1', '[[a]]\n[a.b]\n[[a]]\n[a.b]', '[]', '[[]]', '[a', '[a]]', '[[a]', '[ [a]]', '[[a] ]', '[a.]', '[.a]', '[a..b]', 'a..b = 1', '.a = 1', 'a. = 1', '[a] b = 1', '[a] # c', '"a\\nb" = 1', '"""a""" = 1', "'''a''' = 1", 'ñ = 1', '__proto__ = 1\nconstructor = 2', '[__proto__]\nx = 1', 'a = 1\rb = 2', 'a = 1\r\nb = 2\n', '2 = 1\n1 = 2\nb = 1', 'a\n= 1', 'a =\n1', '\ta = 1', '\u00a0a = 1', 'a = "\u0001"', '# \u0001', 'a = \'\u007f\'',
];
collect('corpus-parse.json', DOCS.length + 2 * LITERALS.length + 500 * scale, (i) => {
  if (i < DOCS.length) return ['parse', DOCS[i], null];
  i -= DOCS.length;
  if (i < 2 * LITERALS.length) return ['parse', (i % 2 ? 'k = ' : 'x = [ ') + LITERALS[i >> 1] + (i % 2 ? '\nz = 1\n' : ' ]\n'), null];
  let text = chance(0.5) ? `k = ${inlineValue(2, true)}\n` : body('') + (chance(0.5) ? `[t]\n${body('')}` : '');
  for (let n = int(3); n > 0; n--) {
    const at = int(text.length + 1);
    text = text.slice(0, at) + (chance(0.6) ? pick(ODD) : '') + text.slice(at + int(3));
  }
  return ['parse', text, chance(0.8) ? null : { integersAsBigInt: pick([true, false, 'asNeeded']) }];
});
collect('corpus-stringify.json', 400 * scale, () => ['stringify', encode(table(3)), format()]);
collect('corpus-detect.json', 150 * scale, () => ['detect', chance(0.9) ? validDocument() : document()]);

// What apps/daemon/src/agent-profile/adapters/grok/toml-patch.ts does with Grok's and Codex's config files: a patch with
// the edited value, and a look at the tree of `parseDocument`.
const CRLF_CONFIG = HOST_CONFIG.replaceAll('\n', '\r\n');
const DISABLED = 'disabled_mcp_servers = [\n    "own-srv",\n    "claude-srv",\n]\n\n[cli]\nauto_update = false\n';
const CODEX = `model = "gpt-5" # default
approval_policy = "never"

[projects."/home/me/my project"]
trust_level = "trusted"

[mcp_servers.docs]
command = "npx"
args = ["-y", "docs-mcp"]
startup_timeout_sec = 20.0

  [mcp_servers.docs.env]
  DOCS_TOKEN = "redacted"

[[hooks.PreToolUse]]
matcher = "Bash"
hooks = [{ type = "command", command = "check.sh" }]
`;
const EDITS = [
  [HOST_CONFIG, (c) => delete c.mcp_servers.jira],
  [HOST_CONFIG, (c) => delete c.mcp_servers],
  [HOST_CONFIG, (c) => delete c.mcp_servers.serena.env],
  [HOST_CONFIG, (c) => (c.cli.auto_update = false)],
  [HOST_CONFIG, (c) => (c.cli.channel = 'beta')],
  [HOST_CONFIG, (c) => (c.compat.claude.hooks = true)],
  [HOST_CONFIG, (c) => delete c.compat.claude],
  [HOST_CONFIG, (c) => c.plugins.enabled.push('new-one')],
  [HOST_CONFIG, (c) => (c.plugins.enabled = c.plugins.enabled.filter((p) => p !== 'hookify'))],
  [HOST_CONFIG, (c) => (c.plugins.enabled = [])],
  [HOST_CONFIG, (c) => (c.plugins.disabled = ['lua-lsp'])],
  [HOST_CONFIG, (c) => (c.marketplace.sources = [])],
  [HOST_CONFIG, (c) => c.marketplace.sources.push({ name: 'Mine', git: 'https://example.com/mine.git' })],
  [HOST_CONFIG, (c) => (c.mcp_servers.remote = { url: 'https://example.com/mcp', headers: { Authorization: 'Bearer redacted' } })],
  [HOST_CONFIG, (c) => (c.mcp_servers.serena = { command: 'uvx', args: ['serena', 'start'], enabled: false })],
  [HOST_CONFIG, (c) => (c.disabled_mcp_servers = ['jira'])],
  [CRLF_CONFIG, (c) => delete c.mcp_servers.jira],
  [CRLF_CONFIG, (c) => (c.ui.max_thoughts_width = 80)],
  ['mcp_servers = { a = { command = "x" } }\n', (c) => (c.mcp_servers.b = { command: 'y' })],
  ['mcp_servers = { a = { command = "x" } }\n', (c) => delete c.mcp_servers.a],
  [DISABLED, (c) => (c.disabled_mcp_servers = ['own-srv'])],
  [DISABLED, (c) => delete c.disabled_mcp_servers],
  [DISABLED, (c) => delete c.cli],
  [CODEX, (c) => (c.model = 'gpt-5.1')],
  [CODEX, (c) => (c.projects['/home/me/other'] = { trust_level: 'trusted' })],
  [CODEX, (c) => (c.mcp_servers.docs.env.DOCS_TOKEN = 'changed')],
  [CODEX, (c) => (c.mcp_servers.docs.startup_timeout_sec = 30)],
  [CODEX, (c) => (c.hooks.PreToolUse[0].hooks[0].command = 'other.sh')],
  [CODEX, (c) => delete c.hooks],
  ['', (c) => (c.cli = { auto_update: false })],
  ['# only a comment\n', (c) => (c.a = 1)],
];
collect('daemon-edits.json', 2 * EDITS.length, (i) => {
  const [text, edit] = EDITS[i >> 1];
  if (i % 2) return ['document', text, null, []];
  const config = parse(text, { integersAsBigInt: false });
  edit(config);
  return ['patch', text, encode(config), null];
});
