// Runs the real @dagrejs/graphlib on random programs and graphs and writes tests/golden/graphlib.json.
// Run from anywhere: node tests/oracle/graphlib.mjs
import { createRequire } from "node:module";
import { writeFileSync } from "node:fs";
import { mulberry } from "../../../rt-js/tests/oracle/lib.mjs";

const require = createRequire(new URL("../../../../../../packages/api/package.json", import.meta.url));
const dagre = require("@dagrejs/dagre");
const graphlib = createRequire(require.resolve("@dagrejs/dagre"))("@dagrejs/graphlib");
const { Graph, alg, json } = graphlib;

const random = mulberry(7);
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
  const ids = IDS.slice(0, int(3, IDS.length));
  for (let k = 0; k < int(5, 40); k++) {
    const [v, w] = [pick(ids), pick(ids)];
    const name = options.multigraph || chance(0.1) ? pick([undefined, "p", "1", "é"]) : undefined;
    const e = name === undefined ? { v, w } : { v, w, name };
    const step = pick([
      ["setNode", v], ["setNode", v, k], ["setEdge", e], ["setEdge", e, k], ["setEdge", e, k], ["setEdge", e, k],
      ["removeNode", v], ["removeEdge", e], ["setParent", v, w], ["setParent", v, w], ["setParent", v],
      ["hasNode", v], ["hasEdge", e], ["node", v], ["edge", e],
    ]);
    const result = caught(() => {
      const [method, a, ...rest] = step;
      const back = g[method](a, ...rest);
      return back === g ? null : back;
    });
    steps.push([step, result]);
  }
  const state = {
    json: json.write(g), readBack: json.write(json.read(JSON.parse(JSON.stringify(json.write(g))))),
    nodes: g.nodes().map((v) => [v, g.predecessors(v), g.successors(v), g.neighbors(v), g.inEdges(v), g.outEdges(v), g.nodeEdges(v), g.children(v)]),
    top: g.children(), sources: g.sources(), count: g.nodeCount(),
  };
  programs.push({ options, steps, state });
}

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
  const source = n ? pick(nodes) : "none";
  algorithms.push({
    graph: json.write(g), source,
    preorder: caught(() => alg.preorder(g, [source])), postorder: caught(() => alg.postorder(g, g.nodes())),
  });
}

const version = [graphlib.version, dagre.version];
const text = JSON.stringify({ version, programs, algorithms }).replaceAll('},{"options"', '},\n{"options"').replaceAll('},{"graph"', '},\n{"graph"');
writeFileSync(new URL("../golden/graphlib.json", import.meta.url), text + "\n");
const errors = {};
for (const p of programs) for (const [, r] of p.steps) if (r?.error) errors[r.error.replace(/Setting .* as parent of .* would/, "Setting … would")] = 1;
for (const a of algorithms) for (const r of Object.values(a)) if (r?.error) errors[r.error] = 1;
console.log(`${(text.length / 1e6).toFixed(1)} MB`, version, Object.keys(errors));
