// Lays out generated graphs with the real dagre and writes tests/golden/layout.json.
// Run from anywhere: node tests/oracle/layout.mjs
// All graphs go through one process, in order: dagre's dummy ids come from one counter, and results depend on them.
import { createRequire } from "node:module";
import { writeFileSync } from "node:fs";

const require = createRequire(new URL("../../../../../../packages/api/package.json", import.meta.url));
const { graphlib, layout } = require("@dagrejs/dagre");

let seed = 20260101;
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const int = (from, to) => from + Math.floor(random() * (to - from + 1));
const pick = (list) => list[Math.floor(random() * list.length)];
const chance = (p) => random() < p;

const num = (n) => (n === undefined ? null : Object.is(n, -0) ? "-0" : String(n));
const cases = [];
const functions = {
  // Ranks by position in nodes().
  rankerByIndex: (g) => g.nodes().forEach((v, i) => (g.node(v).rank = i * 2)),
  // dagre's own order, each rank turned around.
  customReversed: (g, order) => {
    order(g, {});
    const top = {};
    for (const v of g.nodes()) {
      const n = g.node(v);
      if (n.order !== undefined) top[n.rank] = Math.max(top[n.rank] ?? 0, n.order);
    }
    for (const v of g.nodes()) {
      const n = g.node(v);
      if (n.order !== undefined) n.order = top[n.rank] - n.order;
    }
  },
};

function snapshot(g) {
  return {
    graph: g.graph() ? [num(g.graph().width), num(g.graph().height)] : null,
    nodes: g.nodes().map((v) => {
      const n = g.node(v);
      return [v, g.parent(v) ?? null, n ? [n.x, n.y, n.rank, n.order, n.width, n.height].map(num) : null];
    }),
    edges: g.edges().map((e) => {
      const l = g.edge(e);
      return [e.v, e.w, e.name ?? null, l ? [l.x, l.y, l.width, l.height].map(num) : null, l?.points ? l.points.flatMap((p) => [num(p.x), num(p.y)]) : null];
    }),
  };
}

function add(g, step) {
  for (const v of step.remove ?? []) g.removeNode(v);
  for (const [v, label] of step.nodes ?? []) label === null ? g.setNode(v) : g.setNode(v, { ...label });
  for (const [v, , parent] of step.nodes ?? []) if (parent !== undefined && parent !== null) g.setParent(v, parent);
  for (const [v, w, name, label] of step.edges ?? []) {
    const e = name === null ? { v, w } : { v, w, name };
    label === null ? g.setEdge(e) : g.setEdge(e, { ...label });
  }
}

/** steps: [{ remove, nodes: [id, label|null, parent?], edges: [v, w, name|null, label|null], opts }], a layout after each. */
function run(name, options, graph, steps) {
  const g = new graphlib.Graph(options);
  if (graph) g.setGraph({ ...graph, ...(graph.ranker?.startsWith("fn:") ? { ranker: functions[graph.ranker.slice(3)] } : {}) });
  const out = [];
  for (const step of steps) {
    add(g, step);
    const opts = { ...step.opts };
    if (opts.customOrder) opts.customOrder = functions[opts.customOrder];
    try {
      layout(g, step.opts ? opts : undefined);
      out.push(snapshot(g));
    } catch (error) {
      out.push({ error: `${error.name}: ${error.message}` });
      break;
    }
  }
  cases.push({ name, options, graph, steps: steps.slice(0, out.length), out });
}

const simple = { multigraph: false };
const full = { multigraph: true, compound: true };
const LR = { rankdir: "LR", ranksep: 112, nodesep: 48, marginx: 0, marginy: 0 };
const size = () => ({ width: pick([10, 40, 100, 240, 33.3, 0]), height: pick([10, 20, 96, 71.7, 0]) });

const ids = {
  plain: (i) => `n${i}`,
  numeric: (i) => String((i * 7) % 101),
  mixed: (i) => (i % 3 ? `b-${i}` : String(50 - i)),
  unicode: (i) => ["é", "日本", "😀", "ﬀ", "z", "Ａ", "\u{10ffff}", "\uffff"][i % 8] + (i >> 3 || ""),
  spaced: (i) => ["_d", "_root", "_bt", "a b", "01", "1.5", "-1", "4294967295", "4294967294", "_d1"][i % 10] + (i >= 10 ? i : ""),
};

function randomGraph({ n, density, id = ids.plain, dag = false, label = size, edge = () => ({}), selfLoops = 0, parallel = 0, shuffle = false }) {
  const names = Array.from({ length: n }, (_, i) => id(i));
  if (shuffle) names.sort(() => random() - 0.5);
  const nodes = names.map((v) => [v, label()]);
  const edges = [];
  const seen = new Set();
  for (let i = 0; i < Math.round(n * density); i++) {
    let a = int(0, n - 1);
    let b = int(0, n - 1);
    if (a === b && !chance(selfLoops)) continue;
    if (dag && a > b) [a, b] = [b, a];
    const key = `${a},${b}`;
    if (seen.has(key) && !parallel) continue;
    edges.push([names[a], names[b], seen.has(key) ? `p${i}` : null, edge()]);
    seen.add(key);
  }
  return { nodes, edges };
}

// 1. What packages/api/src/workflows/layout.ts builds: a workflow, left to right.
for (let i = 0; i < 120; i++) {
  const n = int(1, i < 100 ? 18 : 60);
  const id = pick([ids.plain, ids.plain, ids.numeric, ids.mixed]);
  const names = Array.from({ length: n }, (_, k) => id(k));
  const nodes = names.map((v) => [v, { width: 240, height: 96 + Math.max(0, int(-2, 6)) * 24 }]);
  const edges = [];
  const seen = new Set();
  const connect = (a, b) => {
    if (a === b || seen.has(`${a},${b}`)) return;
    seen.add(`${a},${b}`);
    edges.push([names[a], names[b], null, { weight: chance(0.8) ? 4 : 1 }]);
  };
  for (let k = 1; k < n; k++) if (chance(0.92)) connect(Math.max(0, k - int(1, 4)), k);
  for (let k = 0; k < n / 4; k++) connect(int(0, n - 1), int(0, n - 1));
  run(`workflow ${i}`, simple, LR, [{ nodes, edges }]);
}

// 2. Plain graphs over every option.
for (let i = 0; i < 160; i++) {
  const graph = {};
  if (chance(0.7)) graph.rankdir = pick(["TB", "BT", "LR", "RL", "lr", "tb", "rl", "bt", "??"]);
  if (chance(0.3)) graph.align = pick(["UL", "UR", "DL", "DR", "ul", "none"]);
  if (chance(0.4)) graph.rankalign = pick(["top", "bottom", "center"]);
  if (chance(0.5)) graph.ranker = pick(["network-simplex", "tight-tree", "longest-path", "other"]);
  if (chance(0.3)) graph.acyclicer = pick(["greedy", "dfs"]);
  if (chance(0.4)) graph.nodesep = pick([0, 5, 33.3, 120]);
  if (chance(0.4)) graph.edgesep = pick([0, 7, 41.5]);
  if (chance(0.4)) graph.ranksep = pick([0, 1, 25, 99.9]);
  if (chance(0.4)) graph.marginx = pick([3, 12.25]);
  if (chance(0.4)) graph.marginy = pick([8, 0.1]);
  const edge = () => {
    const label = {};
    if (chance(0.3)) label.weight = pick([graph.acyclicer === "greedy" ? 1 : 0, 1, 2, 5, 30]); // dagre itself never ends on greedy and 0
    if (chance(0.2)) label.minlen = pick([1, 2, 3, i % 20 ? 4 : 0.5]);
    if (chance(0.3)) Object.assign(label, { width: int(1, 90), height: int(1, 40) });
    if (chance(0.3)) label.labelpos = pick(["l", "c", "r", "L", "x"]);
    if (chance(0.2)) label.labeloffset = pick([0, 4, 25.5]);
    return label;
  };
  const made = randomGraph({
    n: int(1, 22), density: pick([0.5, 1, 1.4, 2.2]), id: pick(Object.values(ids)), dag: chance(0.4), edge,
    selfLoops: chance(0.4) ? 0.6 : 0, parallel: chance(0.4) ? 1 : 0, shuffle: chance(0.5),
  });
  run(`options ${i}`, { multigraph: true, compound: chance(0.5) }, graph, [made]);
}

// 3. Clusters: nested, some with a direction of their own, edges across and to the clusters.
for (let i = 0; i < 110; i++) {
  const graph = chance(0.7) ? { rankdir: pick(["TB", "LR", "RL", "BT"]) } : {};
  if (chance(0.3)) graph.ranker = pick(["tight-tree", "longest-path"]);
  const own = i % 2 === 1;
  const id = pick([ids.plain, ids.numeric, ids.mixed]);
  const made = randomGraph({ n: int(3, 16), density: pick([0.7, 1.2, 1.8]), id, dag: chance(0.5), edge: () => (chance(0.3) ? { width: 30, height: 12, weight: int(1, 4) } : {}) });
  const clusters = Array.from({ length: int(1, 4) }, (_, k) => (chance(0.2) ? String(200 - k) : `c${k}`));
  const clusterNodes = clusters.map((c, k) => {
    const label = { ...(own && chance(0.75) ? { rankdir: pick(["TB", "LR", "RL", "BT"]) } : {}), ...(chance(0.3) ? size() : {}) };
    return [c, label, k > 0 && chance(0.5) ? clusters[int(0, k - 1)] : null];
  });
  for (const node of made.nodes) if (chance(0.7)) node.push(pick(clusters));
  const nodes = chance(0.5) ? [...clusterNodes, ...made.nodes] : [...made.nodes, ...clusterNodes];
  const edges = made.edges;
  // An edge to a cluster fails in dagre unless the cluster is taken out of the way; both are worth a look.
  if (own && chance(0.3)) edges.push([made.nodes[0][0], pick(clusters), null, {}]);
  run(`clusters ${i}`, { multigraph: chance(0.5), compound: true }, graph, [{ nodes, edges }]);
}

// 4. The same graph again: the order follows the one before.
for (let i = 0; i < 50; i++) {
  const edge = () => (chance(0.3) ? { weight: int(1, 4), minlen: int(1, 3) } : {});
  const first = randomGraph({ n: int(3, 14), density: 1.6, id: pick([ids.plain, ids.numeric]), dag: chance(0.4), edge, selfLoops: 0.2, parallel: chance(0.5) ? 1 : 0 });
  const all = first.nodes.map((n) => n[0]);
  const steps = [first];
  for (let k = 0; k < int(1, 3); k++) {
    const step = { nodes: chance(0.7) ? [[`x${k}`, size()]] : [], edges: [] };
    if (chance(0.4) && all.length > 2) step.remove = [all.splice(int(0, all.length - 1), 1)[0]];
    if (step.nodes.length) step.edges.push(chance(0.5) ? [`x${k}`, pick(all), null, {}] : [pick(all), `x${k}`, null, {}]);
    step.edges.push([pick(all), pick(all), null, {}]);
    if (chance(0.25)) step.opts = { useDynamic: false };
    steps.push(step);
  }
  run(`again ${i}`, { multigraph: true }, chance(0.5) ? LR : {}, steps);
}

// 5. The layout options.
for (let i = 0; i < 40; i++) {
  const made = randomGraph({ n: int(4, 14), density: 1.5, dag: chance(0.6), id: pick([ids.plain, ids.numeric]) });
  const names = made.nodes.map((n) => n[0]);
  const opts = {};
  const start = int(0, 2);
  if (i % 4 === 0 || chance(0.2)) opts.corePath = names.slice(start, start + int(1, 6));
  if (i % 4 === 1) opts.constraints = Array.from({ length: int(1, 4) }, () => ({ left: pick(names), right: pick(names) }));
  if (i % 4 === 2) opts.disableOptimalOrderHeuristic = true;
  if (i % 4 === 3) opts.customOrder = "customReversed";
  if (opts.corePath) for (let k = 1; k < opts.corePath.length; k++) made.edges.push([opts.corePath[k - 1], opts.corePath[k], null, { weight: 3 }]);
  run(`layout options ${i}`, simple, {}, [{ ...made, opts }]);
}

// 6. By hand.
const box = (v, w = 100, h = 50, parent = null) => [v, { width: w, height: h }, parent];
run("empty", simple, {}, [{}]);
run("no graph label", simple, null, [{ nodes: [box("a")] }]);
run("no graph label, empty", simple, null, [{}]);
run("one node", simple, LR, [{ nodes: [box("a")] }]);
run("node without a label", simple, {}, [{ nodes: [["a", null], box("b")], edges: [["a", "b", null, {}]] }]);
run("nodes known by an edge only", simple, {}, [{ edges: [["a", "b", null, {}], ["b", "c", null, {}]] }]);
run("edge without a label", simple, {}, [{ nodes: [box("a"), box("b")], edges: [["a", "b", null, null]] }]);
run("self loop", simple, LR, [{ nodes: [box("a"), box("b")], edges: [["a", "a", null, {}], ["a", "b", null, {}]] }]);
run("self loops", full, {}, [{ nodes: [box("a")], edges: [["a", "a", null, { width: 20, height: 9 }], ["a", "a", "2", {}], ["a", "a", "3", { labelpos: "l", width: 5, height: 5 }]] }]);
run("self loop on a cluster", full, {}, [{ nodes: [["c", {}], box("a", 10, 10, "c")], edges: [["c", "c", null, {}]] }]);
run("edge to a cluster", full, {}, [{ nodes: [["c", {}], box("a", 10, 10, "c"), box("b")], edges: [["b", "c", null, {}]] }]);
run("edge to its own cluster", full, {}, [{ nodes: [["c", { rankdir: "LR" }], box("a", 10, 10, "c"), box("b", 10, 10, "c")], edges: [["a", "b", null, {}]] }]);
run("empty cluster direction", full, {}, [{ nodes: [["c", { rankdir: "" }], box("a", 10, 10, "c")] }]);
run("three deep", full, { rankdir: "LR" }, [{
  nodes: [["o", { rankdir: "TB" }], ["m", { rankdir: "LR" }, "o"], ["i", { rankdir: "RL" }, "m"], box("a", 10, 10, "i"), box("b", 20, 20, "i"), box("c", 30, 30, "m"), box("d", 40, 40, "o"), box("e")],
  edges: [["a", "b", null, {}], ["b", "c", null, {}], ["c", "d", null, {}], ["d", "e", null, {}], ["e", "a", null, {}]],
}]);
run("a cluster under a plain cluster", full, {}, [{
  nodes: [["o", { rankdir: "TB" }], ["m", {}, "o"], ["i", { rankdir: "LR" }, "m"], box("a", 10, 10, "i"), box("b", 20, 20, "i"), box("d")],
  edges: [["a", "b", null, {}], ["d", "a", null, {}]],
}]);
run("minlen 0", simple, {}, [{ nodes: [box("a"), box("b")], edges: [["a", "b", null, { minlen: 0 }]] }]);
run("no size", simple, { nodesep: 0, ranksep: 0 }, [{ nodes: [["a", {}], ["b", {}], ["c", {}]], edges: [["a", "b", null, {}], ["a", "c", null, {}]] }]);
run("rank none", simple, { ranker: "none" }, [{ nodes: [["a", { width: 10, height: 10, rank: 0 }], ["b", { width: 10, height: 10, rank: 2 }], ["c", { width: 10, height: 10, rank: 5 }]], edges: [["a", "b", null, {}], ["b", "c", null, {}], ["a", "c", null, {}]] }]);
run("rank none, no ranks", simple, { ranker: "none" }, [{ nodes: [box("a"), box("b")], edges: [["a", "b", null, {}]] }]);
run("rank none, one long step", simple, { ranker: "none" }, [{ nodes: [["a", { rank: 0 }], ["b", { rank: 1 }]], edges: [["a", "b", null, {}]] }]);
run("rank none in a cluster", full, { ranker: "none" }, [{ nodes: [["c", {}], ["a", { rank: 0 }, "c"]] }]);
run("ranker function", simple, { ranker: "fn:rankerByIndex" }, [{ nodes: [box("a"), box("b"), box("c")], edges: [["a", "b", null, {}], ["b", "c", null, {}], ["a", "c", null, {}]] }]);
run("NaN width", simple, {}, [{ nodes: [["a", { width: NaN, height: 5 }], box("b")], edges: [["a", "b", null, {}]] }]);
run("greedy with ties", { multigraph: true }, { acyclicer: "greedy" }, [{ nodes: ["a", "b", "c", "d"].map((v) => box(v)), edges: [["a", "b", null, {}], ["b", "c", null, {}], ["c", "a", null, {}], ["c", "a", "2", {}], ["c", "d", null, { weight: 3 }], ["d", "b", null, {}], ["d", "d", null, {}]] }]);
run("two edges there and back", { multigraph: true }, {}, [{ nodes: ["a", "b", "c"].map((v) => box(v)), edges: [["a", "b", null, { minlen: 2 }], ["b", "a", null, { minlen: 2 }], ["a", "b", "x", { minlen: 2 }], ["b", "a", "y", {}], ["b", "c", null, {}]] }, {}, {}]);
run("a chain", simple, LR, [{ nodes: Array.from({ length: 80 }, (_, i) => box(`n${i}`)), edges: Array.from({ length: 79 }, (_, i) => [`n${i}`, `n${i + 1}`, null, {}]).concat([["n0", "n79", null, {}]]) }]);
run("a fan", simple, LR, [{ nodes: Array.from({ length: 90 }, (_, i) => box(`n${i}`, 240, 96 + (i % 5) * 7)), edges: Array.from({ length: 88 }, (_, i) => ["n0", `n${i + 1}`, null, {}]).concat(Array.from({ length: 88 }, (_, i) => [`n${i + 1}`, "n89", null, { weight: 1 + (i % 3) }])) }]);
{
  const made = randomGraph({ n: 140, density: 1.3, dag: true });
  run("large", simple, LR, [made]);
}

const text = JSON.stringify(cases, (_, v) => (typeof v === "number" && Number.isNaN(v) ? "NaN" : v)).replaceAll('},{"name"', '},\n{"name"');
writeFileSync(new URL("../golden/layout.json", import.meta.url), text + "\n");
const errors = cases.filter((c) => c.out.at(-1).error);
console.log(`${cases.length} graphs, ${errors.length} errors, ${(text.length / 1e6).toFixed(1)} MB`);
const kinds = {};
for (const c of errors) (kinds[c.out.at(-1).error] ??= []).push(c.name);
console.log(kinds);
