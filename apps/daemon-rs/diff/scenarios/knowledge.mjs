// The knowledge base without a linking model: graphs, collections, entries, search, transfer, settings.
import { byName, unordered, until } from "../lib/side.mjs";
import { seedProject } from "../lib/seed.mjs";

const K = "/api/knowledge";

async function knowledge(d) {
  seedProject(d);
  // An imported graph lists its entries by their random ids.
  d.pickFile = (path, entry) => {
    if (/graphs\/[^/]+\/origin\.json$/.test(path) && entry.json?.entries) return { ...entry, json: { ...entry.json, entries: byName(entry.json.entries) } };
    if (/graphs\/[^/]+\/state\.json$/.test(path) && entry.json?.pendingEntryIds) return { ...entry, json: { ...entry.json, pendingEntryIds: unordered(entry.json.pendingEntryIds) } };
    return entry;
  };
  await d.start();
  await d.events();
  await d.all([["GET", `${K}/graphs`], ["GET", `${K}/collections`], ["GET", `${K}/status`], ["GET", `${K}/settings`]]);
  await d.put("/api/plugins/knowledge-graph", { enabled: true });
  // A graph that is being opened is "idle" until the linking has looked at it.
  const opened = (what) => until(what, async () => (await d.get(`${K}/graphs`, { quiet: true })).json?.graphs.every((graph) => graph.linking.state !== "idle"));
  await opened("the graph is open");
  await d.all([["GET", `${K}/graphs`], ["GET", `${K}/collections`], ["GET", `${K}/status`], ["GET", `${K}/settings`], ["GET", `${K}/entries`], ["GET", `${K}/insights`], ["GET", `${K}/similarity-graph`], ["GET", `${K}/graph`]]);
  const collection = (await d.post(`${K}/collections`, { name: "Cooking", description: "Recipes and tricks", color: "chart-3" })).json;
  const cooking = collection?.collection?.id ?? collection?.id;
  await d.all([
    ["POST", `${K}/collections`, { name: "Cooking", description: "again" }], ["POST", `${K}/collections`, { name: "", description: "" }], ["POST", `${K}/collections`, {}], ["POST", `${K}/collections`, { name: "Green", description: "x", color: "green" }], ["POST", `${K}/collections`, { name: "Gardens", description: "Plants" }],
    ["GET", `${K}/collections/${cooking}`], ["GET", `${K}/collections/none`], ["PATCH", `${K}/collections/${cooking}`, { description: "Recipes, tricks and tools" }], ["PATCH", `${K}/collections/${cooking}`, { color: "nope" }]
  ]);
  const entries = [
    { title: "Rest the dough", body: "Let the dough rest for thirty minutes before you roll it: the gluten relaxes.", kind: "article", author: "Ada", url: "https://example.com/dough", postedAt: "2025-03-04", collections: ["Cooking"] },
    { title: "Salt the water", body: "Salt the pasta water until it tastes like the sea. The dough of the pasta takes it up.", collections: ["Cooking"] },
    { title: "Prune in winter", body: "Prune apple trees in late winter, before the buds open.", kind: "thread", handle: "@gardener", collections: ["Gardens"] },
    { title: "Knives", body: "A sharp knife is safer than a dull one.\n\n- stone\n- strop", collections: ["Cooking", "Tools"] }
  ];
  // One by one, each in a millisecond of its own: entries saved in the same one are listed by their random ids.
  const saved = [];
  for (const entry of entries) {
    saved.push(await d.post(`${K}/save`, { entries: [entry], ...(entry.collections.includes("Tools") ? { newCollections: [{ name: "Tools", description: "What one works with" }] } : {}) }, { step: `save ${entry.title}` }));
    const at = Date.now();
    await until("the clock shows another millisecond", () => Date.now() > at, { everyMs: 1 });
  }
  const ids = saved.map((answer) => answer.json?.results?.[0]?.entryId);
  await d.all([
    ["POST", `${K}/save`, { entries: [{ title: "Rest the dough", body: "Let the dough rest for thirty minutes before you roll it: the gluten relaxes.", collections: ["Cooking"] }] }],
    ["POST", `${K}/save`, { entries: [] }], ["POST", `${K}/save`, { entries: [{ body: "", collections: ["Cooking"] }] }], ["POST", `${K}/save`, { entries: [{ body: "x", collections: ["Nowhere"] }] }],
    ["GET", `${K}/entries`], ["GET", `${K}/entries?collection=${cooking}&limit=1`], ["GET", `${K}/entries/${ids[0]}`], ["GET", `${K}/entries/none`], ["GET", `${K}/items/${ids[0]}`], ["GET", `${K}/items/none`],
    ["PATCH", `${K}/entries/${ids[1]}`, { title: "Salt the pasta water" }], ["PATCH", `${K}/entries/${ids[1]}`, { collections: [] }], ["PATCH", `${K}/entries/none`, { title: "x" }]
  ]);
  const rows = [
    { query: "dough" }, { query: "dough", limit: 1 }, { query: "\"sharp knife\"" }, { query: "nothing like it" }, { query: "dough", collections: ["Gardens"] }, { query: "dough", collections: ["Nowhere"] }, { query: "the", filters: { authors: ["Ada"] } },
    { query: "the", filters: { kinds: ["thread"] }, facets: true }, { similarTo: [ids[0]] }, { query: "" }, {}, { query: "the", sort: "newest" }, { query: "the", cursor: "rubbish" }
  ];
  for (const body of rows) await d.post(`${K}/search`, body, { step: `search ${JSON.stringify(body).replace(/ke_\w+/g, "<id>")}` });
  await d.all([
    ["POST", `${K}/facets`, {}], ["POST", `${K}/facets`, { collections: ["Cooking"] }], ["GET", `${K}/graph`], ["GET", `${K}/graph?focus=${ids[0]}&depth=2`], ["GET", `${K}/similarity-graph?k=2`], ["GET", `${K}/insights?limit=3`], ["GET", `${K}/insights?limit=900`],
    ["POST", `${K}/entries/merge`, { ids: [ids[0], ids[1]], keep: ids[0], title: "Dough and water" }], ["POST", `${K}/entries/merge`, { ids: [ids[0]] }], ["GET", `${K}/entries/${ids[1]}`],
    ["GET", `${K}/concepts/merges`], ["DELETE", `${K}/concepts/merges/none`], ["DELETE", `${K}/entries/${ids[3]}`], ["DELETE", `${K}/entries/${ids[3]}`],
    ["GET", `${K}/rebuild/estimate`], ["POST", `${K}/rebuild`, {}], ["POST", `${K}/worker/next`, {}], ["POST", `${K}/worker/submit`, { taskId: "none", answer: "x" }], ["POST", `${K}/worker/submit`, {}],
    ["PUT", `${K}/settings`, { searchMode: "nope" }], ["PUT", `${K}/settings`, {}], ["PUT", `${K}/settings`, { unknown: 1 }], ["GET", `${K}/status`]
  ]);
  // Several graphs, and one taken out and brought in again.
  const first = (await d.get(`${K}/graphs`, { quiet: true })).json?.graphs?.[0];
  const second = (await d.post(`${K}/graphs`, { name: "Second", description: "Another" })).json;
  const secondId = second?.graph?.id ?? second?.id;
  await d.all([["POST", `${K}/graphs`, { name: "Second" }], ["POST", `${K}/graphs`, {}], ["PATCH", `${K}/graphs/${secondId}`, { name: "The second" }], ["PATCH", `${K}/graphs/none`, { name: "x" }], ["GET", `${K}/graphs`], ["GET", `${K}/graphs/none/export`]]);
  const file = await d.get(`${K}/graphs/${first?.id}/export`, { step: "export the first graph", quiet: true });
  d.record("the export", { status: file.status, type: file.headers["content-type"], disposition: file.headers["content-disposition"], zip: file.body.subarray(0, 2).toString() });
  await d.call("POST", `${K}/graphs/import?name=Copy`, { body: file.body, contentType: "application/octet-stream", step: "import it beside itself", timeoutMs: 60_000 });
  await d.call("POST", `${K}/graphs/import`, { body: "not a zip", contentType: "application/octet-stream", step: "import rubbish" });
  await d.call("POST", `${K}/graphs/import`, { json: {}, step: "import JSON" });
  const raw = (path, step) => d.call("POST", `${K}/graphs/${path}`, { body: file.body, contentType: "application/octet-stream", step, timeoutMs: 60_000 });
  await d.call("POST", `${K}/graphs/${first?.id}/update`, { body: file.body, contentType: "application/octet-stream", step: "update a graph with a file where a preview's name belongs" });
  // Gone and brought in again; changed since, it can be updated from the file it came from.
  await d.delete(`${K}/graphs/${first?.id}`, { step: "delete the first graph" });
  const back = (await raw("import", "import it again")).json?.graph?.id ?? first?.id;
  await opened("the graph is back");
  const copied = (await d.get(`${K}/entries?graph=${back}`, { quiet: true })).json?.entries ?? [];
  await d.patch(`${K}/entries/${copied[0]?.id}?graph=${back}`, { title: "Changed since" }, { step: "change an entry of the copy" });
  await d.post(`${K}/save?graph=${back}`, { entries: [{ title: "Only here", body: "Nothing of this is in the file.", collections: ["Gardens"] }], graph: back }, { step: "add an entry to the copy" });
  const offer = async (step) => (await raw("import?offerUpdate=1", step)).json?.update?.previewId ?? "none";
  const preview = await offer("offer an update from the file");
  await d.post(`${K}/graphs/${back}/update`, { previewId: preview, mode: "nope" }, { step: "update in an unknown mode" });
  await d.post(`${K}/graphs/${back}/update`, { previewId: preview, mode: "keep-own" }, { step: "update and keep what is its own" });
  await d.post(`${K}/graphs/${back}/update`, { previewId: preview, mode: "keep-own" }, { step: "the same update again" });
  const mirror = await offer("offer it once more");
  await d.post(`${K}/graphs/${back}/update`, { previewId: mirror, mode: "mirror" }, { step: "make it what the file is" });
  await d.get(`${K}/entries?graph=${back}`, { step: "the entries after the updates" });
  await d.all([["DELETE", `${K}/graphs/${first?.id}/update/${preview}`], ["DELETE", `${K}/graphs/${first?.id}/update/none`], ["GET", `${K}/graphs`], ["DELETE", `${K}/graphs/${secondId}`], ["DELETE", `${K}/graphs/none`], ["DELETE", `${K}/collections/${cooking}`], ["GET", `${K}/collections`], ["GET", `${K}/entries`]]);
  const { json: lists } = await d.get(`${K}/collections`, { quiet: true });
  await d.delete(`${K}/collections/${(lists?.collections ?? []).find((row) => row.name === "Cooking")?.id}`, { step: "delete a collection of the copy" });
  await d.get(`${K}/entries`, { step: "the entries without their collection" });
  d.recordEvents("events", { collapse: ["knowledge.changed", "knowledge.updated", "knowledge.status"] });
  await d.restart();
  await opened("the graphs are open again");
  await d.all([["GET", `${K}/graphs`], ["GET", `${K}/entries`], ["POST", `${K}/search`, { query: "dough" }]]);
  await d.put("/api/plugins/knowledge-graph", { enabled: false });
  await d.get(`${K}/graphs`, { step: "graphs with the plugin off" });
  await d.stop();
  d.recordAppdir();
  d.recordLogs();
}

export default [{ name: "knowledge", about: "graphs, collections, entries, search without the model, merge, export, import, settings, worker routes", run: knowledge }];
