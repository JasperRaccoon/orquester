// Runs the real @dagrejs/graphlib on random programs and graphs and writes tests/golden/graphlib.json.
// Run from anywhere: node tests/oracle/graphlib.mjs
import { createRequire } from "node:module";
import { writeFileSync } from "node:fs";

const require = createRequire(new URL("../../../../../../packages/api/package.json", import.meta.url));
const dagre = require("@dagrejs/dagre");
const { layout, debug } = dagre;
const graphlib = createRequire(require.resolve("@dagrejs/dagre"))("@dagrejs/graphlib");
const { Graph, alg, json } = graphlib;

let seed = 7;
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const int = (from, to) => from + Math.floor(random() * (to - from + 1));
const pick = (list) => list[Math.floor(random() * list.length)];
const chance = (p) => random() < p;
const caught = (f) => {
  try {
    return f() ?? null;
  } catch (error) {
    return { error: String(error) };
  }
};
const IDS = ["a", "b", "c", "10", "9", "2", "01", "é", "😀", "ﬀ", "x y", ""];

// Programs: [method, ...arguments], and what each returned (or threw).
const programs = [];
for (let i = 0; i < 250; i++) {
  const options = { directed: chance(0.7), multigraph: chance(0.6), compound: chance(0.6) };
  const g = new Graph(options);
  const steps = [];
  if (chance(0.3)) {
    g.setDefaultNodeLabel((v) => `node ${v}`);
    g.setDefaultEdgeLabel((v, w, name) => `edge ${v} ${w} ${name}`);
    steps.push([["defaults"], null]);
  }
  const ids = IDS.slice(0, int(3, IDS.length));
  for (let k = 0; k < int(5, 40); k++) {
    const [v, w] = [pick(ids), pick(ids)];
    const name = options.multigraph || chance(0.1) ? pick([undefined, "p", "1", "é"]) : undefined;
    const e = name === undefined ? { v, w } : { v, w, name };
    const step = pick([
      ["setNode", v], ["setNode", v, k], ["setNodes", [v, w]], ["setNodes", [v, w], k], ["setEdge", e], ["setEdge", e, k], ["setEdge", e, k], ["setEdge", e, k],
      ["removeNode", v], ["removeEdge", e], ["setParent", v, w], ["setParent", v, w], ["setParent", v], ["setPath", [v, w, pick(ids)]], ["setPath", [v, w, pick(ids)], k],
      ["hasNode", v], ["hasEdge", e], ["node", v], ["edge", e], ["isLeaf", v], ["edgesBetween", v, w], ["filter", v],
    ]);
    const result = caught(() => {
      const [method, a, ...rest] = step;
      if (method === "edgesBetween") return [g.inEdges(a, w) ?? null, g.outEdges(a, w) ?? null, g.nodeEdges(a, w) ?? null];
      if (method === "filter") return json.write(g.filterNodes((n) => n !== a));
      const back = g[method](a, ...rest);
      return back === g ? null : back;
    });
    steps.push([step, result]);
  }
  const state = {
    json: json.write(g), readBack: json.write(json.read(JSON.parse(JSON.stringify(json.write(g))))),
    nodes: g.nodes().map((v) => [v, g.predecessors(v), g.successors(v), g.neighbors(v), g.inEdges(v), g.outEdges(v), g.nodeEdges(v), g.children(v), g.isLeaf(v)]),
    top: g.children(), sources: g.sources(), sinks: g.sinks(), counts: [g.nodeCount(), g.edgeCount()],
  };
  programs.push({ options, steps, state });
}

const path = (paths) => Object.entries(paths).map(([v, p]) => [v, String(p.distance), p.predecessor]);
const algorithms = [];
for (let i = 0; i < 200; i++) {
  const n = int(0, 12);
  const g = new Graph({ directed: chance(0.75), multigraph: true });
  const nodes = Array.from({ length: n }, (_, k) => (chance(0.5) ? `v${k}` : String(20 - k)));
  nodes.forEach((v) => g.setNode(v));
  const low = chance(0.3) ? -3 : 0;
  if (n) for (let k = 0; k < Math.round(n * pick([0.7, 1.3, 2.5])); k++) {
    let [a, b] = [int(0, n - 1), int(0, n - 1)];
    if (i % 2 && a > b) [a, b] = [b, a];
    if (i % 2 && a === b) continue;
    g.setEdge(nodes[a], nodes[b], chance(0.2) ? int(1, 9) + 0.5 : int(low, 9), chance(0.2) ? `e${k}` : undefined);
  }
  const weight = (e) => g.edge(e);
  // A relaxed edge has lost its name.
  const loose = (e) => g.edge(e) ?? 1;
  const source = n ? pick(nodes) : "none";
  algorithms.push({
    graph: json.write(g), source,
    components: alg.components(g), tarjan: alg.tarjan(g), findCycles: alg.findCycles(g), topsort: caught(() => alg.topsort(g)), isAcyclic: alg.isAcyclic(g),
    preorder: caught(() => alg.preorder(g, [source])), postorder: caught(() => alg.postorder(g, g.nodes())),
    dijkstra: caught(() => path(alg.dijkstra(g, source, weight))), dijkstraUnit: caught(() => path(alg.dijkstra(g, source))),
    dijkstraNodeEdges: caught(() => path(alg.dijkstra(g, source, weight, (v) => g.nodeEdges(v)))),
    dijkstraAll: caught(() => Object.entries(alg.dijkstraAll(g, weight)).map(([v, p]) => [v, path(p)])),
    bellmanFord: caught(() => path(alg.bellmanFord(g, source, loose))),
    floydWarshall: caught(() => Object.entries(alg.floydWarshall(g, weight)).map(([v, p]) => [v, path(p)])),
    shortestPaths: caught(() => path(alg.shortestPaths(g, source, loose))),
    prim: caught(() => json.write(alg.prim(g, weight))),
  });
}

const debugged = [];
for (let i = 0; i < 12; i++) {
  const g = new Graph({ multigraph: true }).setGraph({});
  const n = int(i ? 1 : 0, 7);
  for (let k = 0; k < n; k++) g.setNode(`n${k}`, { width: 10 + k, height: 10 });
  if (n) for (let k = 0; k < n; k++) g.setEdge(`n${int(0, n - 1)}`, `n${int(0, n - 1)}`, {}, chance(0.3) ? "x" : undefined);
  const input = json.write(g);
  for (const e of input.edges) e.value = {};
  const before = JSON.stringify(input);
  layout(g);
  // Layouts leave every other rank empty, which debug fails on.
  if (chance(0.7)) for (const v of g.nodes()) g.node(v).rank /= 2;
  const ranks = g.nodes().map((v) => [v, g.node(v).rank, g.node(v).order]);
  debugged.push({ input: JSON.parse(before), ranks, output: caught(() => json.write(debug(g))) });
}

const version = [graphlib.version, dagre.version];
const text = JSON.stringify({ version, programs, algorithms, debugged }).replaceAll('},{"options"', '},\n{"options"').replaceAll('},{"graph"', '},\n{"graph"');
writeFileSync(new URL("../golden/graphlib.json", import.meta.url), text + "\n");
const errors = {};
for (const p of programs) for (const [, r] of p.steps) if (r?.error) errors[r.error.replace(/Setting .* as parent of .* would/, "Setting … would")] = 1;
for (const a of algorithms) for (const r of Object.values(a)) if (r?.error) errors[r.error] = 1;
console.log(`${(text.length / 1e6).toFixed(1)} MB`, version, Object.keys(errors));
