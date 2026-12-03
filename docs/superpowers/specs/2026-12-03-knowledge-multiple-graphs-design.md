# Knowledge Graph plugin: several independent graphs

Status: approved 2026-12-03; implemented.

Builds on `2026-10-23-knowledge-graph-plugin-design.md` (the plugin),
`2026-10-27-knowledge-retrieval-phase0-1-design.md` (search) and
`2026-10-27-knowledge-phase2-cross-graph-design.md` (insights, merges). Where this text is vague,
the current code and wire contracts win.

## Intent

Today the plugin holds one knowledge base per server. The user's holds 144 entries about SaaS,
mobile apps, SEO and AI agents, in 6 collections. They now want to keep knowledge about
completely different things, and gave one example: the legal documents of their company, of
which there are many.

Collections do not give them that. Collections are labels over one base: the tab and Agent
Profiles filter by them, but there is one myKG graph, one schema, one search index and one set
of insights. Legal concepts would link to and merge with SaaS concepts, insights would mix both,
and every chat without a profile would see the contracts.

So the plugin gets **graphs**: several knowledge bases side by side, each complete and
independent, with the user choosing which chats see which.

## Terms

- **Graph:** one independent knowledge base: its entries, its collections, its myKG concept
  graph and schema, its search index, its insights, its linking state. What the plugin called
  "the knowledge base" until now is one graph.
- **Open graph:** a graph with "Visible to chats without a profile" on. It behaves exactly as
  the single knowledge base does today.
- **Private graph:** a graph with that switch off. Only chats whose Agent Profile selects it
  know it exists.
- **Default graph:** the first graph: the root graph while it exists, else the oldest (see "Storage"). It is what a caller that names no graph
  gets where exactly one answer is needed (older clients, see "Compatibility").

## Goals (user decisions unless marked)

1. **Several graphs, fully separate.** The user creates, renames and deletes graphs. Nothing
   crosses between two graphs: no shared concepts, links, merges, schema, duplicates, similarity
   or insights.
2. **Visibility by Agent Profile.** A profile selects what its chats see, per graph. A graph
   also has the switch "Visible to chats without a profile" (on for the existing graph, off by
   default for a new one).
3. **A chat that does not see a graph does not learn it exists** *(my call)*: not in its
   instructions, not in any tool result, and it cannot save into it.
4. **The existing knowledge base becomes the first graph untouched** *(my call)*: no files
   move, nothing is re-linked or re-embedded, and its behaviour for every existing chat and
   profile is unchanged.
5. **A chat that can search one graph pays nothing extra** *(my call)*: same instructions line,
   same tool calls, same results as today, and it never has to name a graph.
6. **Linking spends the subscription as it does today** *(my call)*: one graph does LLM work at
   a time, so the "worker sessions at once" setting still bounds the total.
7. **A new graph is indexed for its own subject** *(user decision)*: the
   extraction prompts are written for saved posts about SaaS, apps, SEO and ads. A legal graph
   indexed with them would be pushed towards tactics, tools and metrics.

## Non-goals

- Importing documents in bulk, or reading PDF/DOCX (the user ruled this out explicitly).
  Entries still arrive as text through a chat or the Knowledge tab.
- Moving or copying entries or collections between graphs.
- Searching several graphs in one query, or links between graphs. Search ranks by position
  within one index (reciprocal-rank fusion), so the best hit of every graph would score the
  same; fused results would be misleading.
- Binding a graph to a project or a workspace. Visibility is by profile only (user decision).
- Per-graph settings. The indexing accounts, model and concurrency stay plugin-wide.
- A security boundary. A private graph is hidden from the knowledge tools and the chat's
  instructions. Its files are still plain files in the appdir, so a chat with shell access on
  the host can read them. The user in the Knowledge tab sees every graph.

## Anti-goals (would make it a failure even if it works)

- A chat receiving, from any knowledge tool or its instructions, an entry, concept, collection
  name or graph name of a graph it does not see.
- The upgrade losing, moving, re-linking or re-embedding the existing knowledge base.
- A chat that can search one graph paying more tokens than today, or having to name a graph.
- A lost or unreadable record making a graph's entries disappear, or turning a private graph
  into an open one.
- Two graphs' linking running LLM work at the same time.
- Deleting a graph touching another graph's data or the shared runtime.

## Approaches

**A. Each graph is a complete, independent base (chosen).** Each graph has its own directory
with today's file layout and its own in-memory stack (store, concept graph, search, merges,
summaries, linking). The runtime (myKG, the embedding model) and the settings are shared.
Isolation holds by construction: no module reads another graph's files or memory. Today each
module derives its own paths from the appdir through the `packages/config` helpers
(`store/store.ts`, `linking/service.ts`, `service.ts`, `index.ts`), so each of them needs a
graph directory passed in. It also costs a graph dimension through the routes, tools and UI,
and some memory per open graph.

**B. A graph as a label above collections, over the single myKG graph.** Far less work: one
more field and a filter. Rejected because it does not separate anything that matters: concepts
of unrelated domains would still link and merge, the schema would be induced from both, and
insights and concept summaries would mix them. It also keeps "hidden" as a filter applied at
query time, which the first spec already called a filter against clutter, not a boundary.

**C. Independent graphs, searched together with fused results.** Rejected for the ranking
reason under Non-goals.

The user handed the how to me; A is my pick.

## Design

### Storage

- **Every graph directory describes itself.** A graph's record is a tolerant `graph.json`
  inside its own directory (unknown keys kept on rewrite; schema and path helpers in
  `packages/config`). There is no central list to lose: the graphs are the directories that
  hold a record or data.
- A graph record: `id` (`kg_` + 10 lowercase alphanumeric characters), `name` (unique
  case-insensitively, trimmed, 1..60), `description` (one line, ≤ 200, may be empty),
  `globalChats` (boolean), `subject` (see "Indexing prompts"), `createdAt`, `updatedAt`.
- **The existing base stays where it is**, in the plugin directory
  (`<appdir>/daemon/plugins/knowledge-graph/`). It is the *root graph*: its id is a fixed
  constant, so it never changes even if its record is lost. On the first start of this build
  (no `graphs/` directory yet) the daemon creates `graphs/` and writes the root record: name
  "Main", `globalChats: true`. A build from before this change keeps reading that same base in
  place and ignores `graph.json` and `graphs/`.
- Every other graph lives in `graphs/<graphId>/` under the plugin directory, with the same
  layout the plugin directory has today: `entries/`, `collections.json`, `index/`, `mykg/`,
  `mykg-home/`, `state.json`, `concept-merges.json`, `pair-checks.json`, `pair-checks/`,
  `cluster-labels.json`, `concept-summaries.json`, `concept-families.json`.
- **A graph whose record is missing or unreadable is still a graph.** A directory under
  `graphs/` named like a graph id comes back named after its id and **private**. The root
  directory, when it holds entries or collections but no readable record and `graphs/` already
  exists, comes back as "Main" and **private** (it fails closed: the user turns the switch back
  on). An unreadable record is moved aside, not overwritten. The status says what happened.
- Deleting the root graph removes its record and its own files. Afterwards there is no root
  graph, and new graphs are never created in the plugin directory itself.
- Graphs are listed with the root graph first, then oldest first (`createdAt`, then id); the first
  is the default graph.
- A deletion marks the record first (`deletedAt`), so a daemon that stops half-way finishes it at
  its next start. A directory under `graphs/` with no record and no entries or collections is what
  an unfinished creation or deletion left, and is removed.
- Shared, never per graph: `runtime/` (uv, the myKG venv, the embedding model), the plugin's
  settings on its `plugins.json` record, the worker chats' working directory, the hidden
  "Knowledge indexer" Agent Profile.
- Limits *(my call)*: at most 20 graphs; at least one graph always exists (the last one cannot
  be deleted).
- Entry ids (`ke_…`) and collection ids (`kc_…`) stay unique across all graphs: a mint checks
  every graph. That is what lets a citation, an entry-id tool call and a profile's ticked
  collection ids work without naming a graph. Concept ids are myKG's and are only unique within
  a graph.

### The daemon

- `KnowledgeService` owns the list of graphs and one open stack per graph (today's single
  `Opening`, once per graph). As today, the stacks open the first time the plugin is on and are
  kept until the daemon stops; with the plugin switched off the data routes refuse, linking
  pauses and the embedder is released. A graph created later opens when it is created.
- One embedder is shared by every graph, so the model is loaded once.
- Creating a graph mints its id, creates its directory and record and opens it. Its first save
  starts a `full` myKG run, which induces a schema from that graph's own entries (see
  "Indexing prompts").
- Deleting a graph cancels its linking run or round and ends their worker chats, closes its
  stack, then removes its record and its files. For the graph stored in the plugin
  directory itself, only that graph's own files and directories are removed (never `runtime/`
  or `graphs/`). Collection ids that profiles still tick are ignored, as for a
  deleted collection today. Deletion is permanent.
- Renaming a graph, changing its description, its subject or its switch changes only its
  record.
- Any change to the set of graphs, their names or their switches refreshes the chats' tool
  manifests, the way a collection change does today.

### Linking across graphs

- Each graph has its own linking service, state, myKG session and inboxes, as today.
- **One graph does LLM work at a time.** A linking run and an idle round (pair checks, concept
  merge checks, cluster names, summaries) both count. A graph that wants to start while another
  holds the turn waits and starts when the turn is free.
- **Runs go before rounds, across graphs too.** Today a run that wants to start ends its own
  graph's idle round first; likewise it ends another graph's idle round, so a save never waits
  behind up to 30 background tasks of another graph. Runs wait for each other in the order
  they asked; rounds start only when no graph has a run waiting.
- A run holds the turn from its start to its end, including while it is paused for a usage
  limit or a missing account (every graph uses the same accounts, so the others would pause
  too). A run that fails releases the turn; its retry asks again.
- A waiting graph's status says it is queued behind another graph, by name. The mechanism is
  the builder's call.
- Worker tools (`knowledge_worker_next_task`, `knowledge_worker_submit`) reach the graph whose
  run or round the calling chat belongs to. Run and round ids are already unique.
- The debounce, schema growth, re-linking, link gaps and rebuild all work per graph, unchanged.
- Token counts are kept per graph; the plugin section shows the total.

### Who sees what

For one chat and one graph, the answer is one of: **nothing** (the chat does not know the graph
exists), **all of it**, or **some collections**.

| Chat | Open graph | Private graph |
|------|-----------|---------------|
| No session (the user in the Knowledge tab) | all | all |
| No profile (Global) | all, Unfiled included | nothing |
| Profile that selects the whole graph | all, Unfiled included | all, Unfiled included |
| Profile that ticks some of its collections | those collections | those collections |
| Profile that selects nothing in it | no collection, but may save into it (today's rule) | nothing |
| Profile deleted, unknown session, unreadable profile | as a profile that selects nothing | nothing |
| The plugin's worker sessions | nothing | nothing |

- A chat **knows** a graph when the graph is open or its profile selects something in it.
  Knowing a graph means: it may be named in the chat's instructions, `knowledge_collections`
  lists its collections, and `knowledge_save` may file into any of its collections or create
  one. This keeps today's rule (collections are chosen by content, and a profile chat may save
  into collections it cannot search) and limits it to graphs the chat knows.
- A chat **searches** what the table says. `knowledge_search`, `knowledge_get`,
  `knowledge_insights`, `knowledge_update`, `knowledge_delete` and `knowledge_merge` are
  advertised only to a chat that can search something in some graph, as today.
- **Agent Profiles.** `knowledgeCollections` (collection ids) stays as it is and keeps its
  meaning; ids are unique across graphs, so no migration. A new optional setting
  `knowledgeGraphs` (graph ids) selects whole graphs: every collection, including ones created
  later, and Unfiled entries *(my call: without it, a "Legal" profile would have to be edited
  every time an agent creates a collection in the legal graph)*. Both are tolerated when
  missing and ids of deleted graphs or collections are ignored.
- Visibility is still read fresh on every tool call and enforced inside search and traversal,
  never by filtering results afterwards.

### Agent tools

- **Instructions line.** It names what the chat can search, as today. A chat that can search
  in one graph gets today's line, unchanged, with no graph name. A chat that can search in
  several gets the graphs by name, each with its collections, within a byte cap the builder
  sets (names that do not fit collapse to a count, as today).
- **A `graph` input** (name or id, optional) on the tools that are not addressed by an entry
  id: `knowledge_search`, `knowledge_save`, `knowledge_collections`, `knowledge_insights`, and
  `knowledge_get` when given a concept id. Left out, it means:
  - for the tools that read entries: the one graph the chat can search in. If it can search in
    several, the tool refuses in one line that lists them.
  - for `knowledge_save`: the one graph the chat can search in; if it can search in none, the
    one graph it knows. Otherwise the tool refuses in one line that lists the graphs it knows.
  - for `knowledge_collections`: every graph the chat knows, grouped by graph when there are
    several (this is how a chat learns it may save into a graph it does not search).
  So the user's example works with no graph named: a "Legal" profile that selects the private
  Legal graph searches and saves in Legal, even though Main is open and the chat could save
  into it by naming it. The input's description is a few words; the tool descriptions
  otherwise stay as they are.
- Tools addressed by entry id (`knowledge_get`, `knowledge_update`, `knowledge_delete`,
  `knowledge_merge`) find the graph from the id. An id in a graph the chat does not see is
  answered exactly like an unknown id. `knowledge_merge` and `similarTo`/`unlike` refuse ids
  from different graphs.
- A graph name the chat does not know is refused exactly like a name that does not exist.
- Duplicate detection at save is per graph: the same URL or text may exist in two graphs.
- Citations (`orquester-knowledge:entry/<id>`) do not change.
- Agents do not create, rename or delete graphs. The user does that in the Knowledge tab.
- The tool-use eval cases (`apps/daemon/src/evals/tool-use/cases/knowledge.ndjson`) gain cases
  for a chat that knows two graphs.

### Indexing prompts

myKG's prompts are overlaid inside the shared runtime with versions written for one subject:
saved posts about SaaS, mobile apps, SEO, AI search and paid ads, with suggested concept types
(Person, Tactic, Tool, Organization, Product, Metric, Channel). myKG reads them from its
installed package and has no setting to replace them, and the runtime stays shared.

- **The root graph keeps exactly today's prompts**, so its indexing does not change (goal 4).
- **Every other graph is indexed with neutral prompts plus its own subject.** A graph record
  has a `subject`: a few lines (≤ 600 characters, may be empty) saying what the material is and
  what is worth modelling in it, for example "Legal documents of my company: contracts, bylaws,
  powers of attorney. Parties, obligations, dates, amounts, governing law." The daemon ships a
  second, subject-neutral version of each overlaid prompt (same output contract, no SaaS
  wording or examples, no suggested types), with a place for the subject.
- **Where they are applied:** in what the worker chats are shown, not in the runtime. The inbox
  broker already shows a task differently from its file (the neighbour-context block of phase
  2); for a graph that is not the root graph it shows the neutral prompt with the subject in
  place of the overlaid one, keeping whatever myKG appended after the prompt's closing header
  (a schema lock, for example). Task files, task ids and myKG's answer cache are untouched, and
  the runtime needs no reinstall.
- Changing a graph's subject does not re-link anything by itself. "Rebuild" for that graph
  applies it.
- The daemon's own rules that name concept types (the entity and author types used for cluster
  names, the pair-check ordering by author and Tool) are left as they are. In another graph they
  simply match less often; the builder checks that nothing depends on those types existing.
- The neutral prompts ship tested against fixtures only. How well they extract from real legal
  documents can only be judged once the user has saved some; tuning them is expected follow-up.

### Routes and events

- New routes list, create, update and delete graphs. The list carries each graph's record, its
  counts and its linking state, enough for the selector and the plugin section.
- Every existing data route and the status route take a graph. Routes addressed by an entry id
  may omit it (the daemon finds the graph). The exact shape (a query parameter or a path
  segment) is the builder's call; the contracts go in `packages/api/src/knowledge.ts` first.
- Events on the `knowledge` channel say which graph they are about.
- Plugin-wide facts (enabled, installed, the embedding model, settings) stay graph-less.

### Compatibility

- **An older client on a new daemon** (a desktop app not yet updated) keeps working on the
  default graph: the routes and events it knows answer for the default graph only, and it is
  never shown another graph's entries, counts or linking state as its own.
- **A new client on an older daemon** shows the single knowledge base with no graph selector.
- **An older daemon on new files** (a downgrade) reads the base in the plugin directory as
  before and ignores `graph.json` and `graphs/`.
- A profile written by a newer build keeps `knowledgeGraphs` through an older build's rewrite
  (profile settings are already tolerant).

### Knowledge tab

A graph selector sits at the left of the tab's top bar, before the search box:

```
[ Main ▾ ]  [ Search by meaning…        ]  Concepts | Similarity   (All) (SEO & AI Search) …
  ├ Main            144 entries
  ├ Legal            37 entries · private · linking
  ├ ─────────────
  ├ New graph…
  └ Edit "Main"…
```

- Everything below it (graph, list, insights, collection chips, the status bar, the entry and
  concept panels, the collection dialog, the editor for a new entry) shows the selected graph.
- **New graph… / Edit…** open a dialog like the collection dialog: name, description, subject
  (not shown for the root graph, which keeps its own prompts), the switch "Visible to chats
  without a profile" with one line explaining it, and, when editing, **Delete graph**. Delete asks for confirmation, naming the graph and its entry count, and
  says it cannot be undone.
- With one graph the selector is still shown, so "New graph…" is discoverable.
- The selected graph is remembered per client (validated on read; an unknown id falls back to
  the default graph).
- A citation clicked in a chat opens the entry in its own graph, switching the selector.
- A private graph is marked as such in the selector.

### Agent Profile editor

The "Knowledge" section groups its checkboxes by graph:

```
Knowledge
  Main
    [ ] Whole graph (also future collections)
    [x] SEO & AI Search      [x] SaaS Growth      [ ] Mobile Apps & Games …
  Legal · private
    [x] Whole graph (also future collections)
```

Ticking "Whole graph" replaces that graph's individual ticks in the UI (they are shown ticked
and disabled); the stored collection ids are left as they are. With one graph the section reads as
before, with the "Whole graph" tick above its collections.

### Settings → Plugins → Knowledge Graph

With several graphs, the Activity block lists one line per graph (name, entries, concepts,
collections, its linking state) instead of the single "Knowledge" line. Picking a line shows that
graph's details below (linking, the last run, errors, worker sessions) and makes "Rebuild" rebuild
it; it is the same graph the Knowledge tab shows. The tokens are every graph's together. Version,
updates and settings stay plugin-wide.

## Left to the builder

- The record's exact shape, the route shapes and the event payloads, within "Compatibility".
- How the linking turn is implemented and how a waiting graph is shown in its status.
- The instructions line's format and byte cap for a chat that knows several graphs.
- How the per-graph stacks are factored out of `KnowledgeService` and how the path helpers in
  `packages/config` take a graph.
- The wording of the neutral prompts and how the broker swaps them in.
- The order of the work. A sensible split: graph records and per-graph stacks behind the
  unchanged API (the default graph only); then routes, visibility and tools; then the UI; the
  neutral prompts can land any time after the first.
- Tests, following AGENTS.md "Writing tests". The behaviours that most need one: a chat never
  receives anything of a graph it does not see; the existing base opens as the default graph
  with no file moved and no entry re-linked; deleting a graph leaves the others and the runtime
  intact; two graphs never do LLM work at once.
