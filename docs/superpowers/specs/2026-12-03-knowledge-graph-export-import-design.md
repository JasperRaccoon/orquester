# Knowledge Graph plugin: export a graph to a file, import it on another Orquester

Status: approved 2026-12-03; implemented.

Builds on `2026-12-03-knowledge-multiple-graphs-design.md` (graphs) and
`2026-10-23-knowledge-graph-plugin-design.md` (the plugin). Where this text is vague, the current
code and wire contracts win.

## Intent

The user wants to hand one of their knowledge graphs to their business partner, who runs their
own Orquester on another server. The partner should get the whole thing as one more graph beside
their own, and use it at once.

It is a **one-time copy**. After the import the two graphs are unrelated: each side keeps adding
its own documents, and nothing is ever sent back or refreshed.

The copy has to carry the finished work, not only the documents. Linking the user's "Main" graph
(144 entries, 3,314 concepts) cost about 145 million input tokens and 6.4 million output tokens.
A copy that made the partner's Orquester link everything again would be useless.

## Terms

- **Graph file:** the `.zip` an export produces; one graph, complete.
- **Source / receiving server:** the Orquester that exported the file / the one importing it.
- **Concept graph:** myKG's session directory for a graph (`mykg/mykg_sessions/<session>/`):
  nodes, edges, schema and the intermediate files incremental linking needs.
- **Derived files:** what Orquester computed over the concept graph with LLM work:
  `concept-merges.json`, `pair-checks.json`, `cluster-labels.json`, `concept-summaries.json`,
  `concept-families.json`.

## Goals

1. **Export:** from the graph selector, the user downloads the shown graph as one file.
2. **Import:** from the graph selector, the user picks a graph file; it becomes a new graph on
   that server, with the same entries, collections, concepts, links, merges, summaries and
   insights the source had.
3. **No tokens to open it.** After an import, search and every view work without any LLM call.
   The only local work is rebuilding the search vectors (local embedder, no tokens).
4. **Linking continues on top.** A document the partner saves later is linked incrementally:
   myKG processes that document only, exactly as it would have on the source server.
5. **Nothing of the source server travels** except the knowledge itself (see "What never
   travels").

## Non-goals

- Updating a graph that was imported before, syncing, or merging a file into an existing graph.
- Duplicating a graph on the same server (an import of a graph that is already there is refused).
- Importing anything but a graph file (no folders of documents, no other tools' formats).
- Exporting several graphs into one file.
- Server-to-server transfer, share links or codes.
- Encrypting or password-protecting the file. It holds the documents in clear; how it is sent is
  the user's business. The export notice says so.
- Agent (MCP) tools for export or import. Both are user actions, like creating a graph.

## Anti-goals

- The receiving server links again what the source already linked (in full, or because one
  changed path made myKG think every document is new).
- The file carries chat ids, account ids, worker records, token counts, run logs or server paths.
- An import changes, slows or breaks a graph that was already on the receiving server.
- A crash or a refused file leaves a half-imported graph visible, or leftovers that are read as
  a graph at the next start.
- An imported graph is visible to chats before the partner decided who sees it.

## Approaches

**A. Complete copy (picked by the user).** The file carries documents, collections, the graph's
name, description and subject, the concept graph and the derived files. It leaves out what is
local (who saved what, runs, workers, tokens, profiles) and what the receiver rebuilds for free
(search vectors). "Main" compresses to about 10 MB. The partner searches at once and spends
nothing. Cost: the concept graph stores the source server's input path in two files, and those
must be rewritten on import or myKG treats the folder as a second source and re-extracts
everything.

**B. Documents only.** Documents, collections and subject; 0.3 MB for "Main" and trivially
portable. Rejected: the receiving server links from zero, about 145 million input tokens for
"Main".

**C. Direct transfer between servers.** The source issues a code and the receiver downloads the
graph. Rejected for a one-time copy: it needs the source reachable from the receiver, plus
codes, expiry and a new remote surface, to save moving one file.

## What the user sees

The graph selector in the Knowledge tab gains two items:

```
Main ▾
  ✓ Main        144 entries
    Legal        12 entries
  ─────────────
  New graph…
  Import graph…
  Edit graph…
  Export graph…
  Delete graph…
```

- **Export graph…** downloads `<graph name>.orquester-graph.zip` for the graph shown. While the
  file is prepared the item shows it is working. When done, a notice: `Exported "Main". The file
  holds its documents in clear.`
- **Import graph…** opens a file picker (`.zip`). The upload shows progress, then the new graph
  is selected and a notice says what arrived: `Imported "Main": 144 entries, 3,314 concepts. No
  chat sees it yet: open it to chats or pick it in an Agent Profile.`
- A refusal is shown as an error with the reason, in the user's terms (see "Refusals").
- On a connection that cannot move bytes, or against a daemon too old to have the routes, the
  item answers with a message that says so (as the Agent Profile export does).

Wording, placement inside the menu and whether Import asks for a confirmation step are the
builder's, following the existing graph dialog and the Agent Profile import.

## Behaviour

### Export

- Only the user may export; a request from an agent chat is refused like the other graph
  mutations.
- **Refused while the graph has a linking run in progress** (the state holds a current run:
  running, paused mid-run or waiting to resume). The message says to export once linking
  finishes. Idle rounds (pair checks, summaries, cluster names) do not block: their files are
  written atomically. *(My call: a mid-run concept graph is recoverable in principle, but a copy
  of one is the worst place to find out it is not.)*
- **Nothing else blocks.** A graph whose last run failed (an error pause with a retry time, no
  current run) exports. The file carries the **last completed concept graph only**: the session
  the state names, never a second session an interrupted full run or rebuild left beside it.
  A rebuild that was requested and not finished, a pause and a last error do not travel. The
  receiving server therefore never starts by re-extracting the graph; entries the source had
  not linked yet arrive as pending and are linked there. *(My call, from the anti-goal.)*
- A graph that was never linked exports too: documents and collections, no concept graph. The
  import notice then shows 0 concepts and the receiving server links it from zero.
- Entries that are saved but not yet linked travel as they are; the receiving server links them.
- The file is a **consistent snapshot**: a save, edit or delete racing with the export is fully
  in or fully out, no entry names a collection the file lacks, and no linking run starts on that
  graph while its files are being read.
- An export never changes the graph.

### Import

- Only the user may import. The plugin must be enabled; the myKG runtime need not be installed
  (reading a concept graph needs no Python; linking waits for the install as it does today).
- The import always creates a **new graph** with a **new graph id**. Name, description and
  subject come from the file. A name already in use gets a number: `Main (2)`.
- The new graph is **private** (`globalChats: false`) and in no Agent Profile.
- Entry ids are kept as they are (they appear throughout the concept graph). They must be free
  on the receiving server; if any is in use the import is refused and names the graph that
  holds it, a graph that could not be opened included. *(My call. This is what makes a second
  import of the same file, or an import on the source server, a refusal instead of a duplicate.
  Rewriting ids across myKG's files is the alternative and is not worth its risk for a one-time
  copy.)*
- **Collection ids are minted again.** They live only in `collections.json` and the entries'
  frontmatter, never in the concept graph. Agent Profiles keep the collection ids they ticked
  after a collection is deleted, so a graph arriving under ids a profile already ticks (the same
  graph imported before and deleted, a profile brought from the source server) would be visible
  to that profile's chats at once. *(Found in review; it is what keeps "always private" true.)*
- **What waits to be linked is read from the entries too.** An entry saved or edited while the
  graph was being exported is in the file as `pending` whether or not the state lists it. An
  entry marked `failed` that the concept graph holds arrives `linked` (a failed rebuild marks
  every entry failed and asks for a rebuild, which does not travel); one the concept graph does
  not hold waits to be linked; one myKG gave up on stays `failed`.
- **The graph keeps the prompt set it was built with.** Today the root graph links with myKG's
  own prompts and every other graph with the subject-neutral set plus its subject. An imported
  "Main" is not the root graph on the receiving server, so without a rule its later documents
  would be extracted with different prompts than its first 144. The file records which set the
  graph used; the graph record on the receiving server keeps that, and linking picks the prompts
  from the record instead of from "is this the root graph". A record without the field behaves
  as today. The prompt set is fixed for the life of the graph: there is no control to switch it.
- **No dead Subject field.** A graph that links with myKG's own prompts ignores its subject, so
  the graph dialog hides Subject for it, as it does for the root graph today. For that the graph
  info on the wire gains one optional field saying which prompt set the graph uses; a client
  that does not know it shows the field as before. *(My call.)*
- The concept graph's two path files (`intermediate/raw_input_folder.json`,
  `intermediate/working_directory.json`) do not travel: an export leaves them out and an import
  removes them if a file brings them. myKG 0.4.10 then registers the new graph's input folder
  as the session's first, unprefixed folder and writes both files again (`folder_registry.py`
  `load`/`register`, `cli.py`). *(Built this way instead of rewriting them: nothing of myKG's
  file shapes is written by Orquester.)*
- Search vectors (entries and concepts) are rebuilt in the background by the existing indexing.
  Until they are ready the graph behaves as any graph whose vectors are still being computed.
- All or nothing: the file is unpacked and checked in a place the graph registry never reads
  as a graph, and becomes a graph in one rename. Leftovers of an interrupted import are removed
  at the next start, like the leftovers of a deletion.
- After the import the graphs event fires, so every open client shows the new graph.

### Refusals (import)

Each with a message that says what to do, never a stack or a path:

- not a zip, or not a graph file (no marker, or a marker of another kind);
- made by a newer Orquester (format version above this build's): update this Orquester;
- anything in the file that is not on the format's list, an unsafe entry (absolute path, `..`,
  symlink, encrypted), or a file over the size and count limits;
- an entry or collections file that does not read; a concept graph named in the state whose
  nodes or edges file is missing;
- an entry id already in use on this server (names the graph);
- the server already holds the maximum number of graphs (20): refused before the upload is read.

A failure of the receiving server itself while unpacking (no space, no permission) is answered
as that, not as a bad file.

## The graph file

A zip with a marker, following the Agent Profile export (`session-profiles/export.ts`):

```
orquester-export.json      marker: format name, format version, exportedAt, the graph's name,
                           description, subject and prompt set, counts (entries, collections,
                           concepts), the myKG version that wrote the concept graph, its session
entries/<entryId>.md       as stored, without the saving chat's id
collections.json
state.json                 reduced: the myKG session name, the schema counters, the pending
                           entries and the re-link bookkeeping (so nothing is re-linked twice);
                           never a current run, a rebuild request, a resume session, a pause,
                           an error, runs, workers or tokens
concept-merges.json, pair-checks.json, cluster-labels.json,
concept-summaries.json, concept-families.json
mykg/mykg_sessions/<session>/…   the concept graph, without run.log and the two path files
```

Import accepts exactly this list and reads `state.json` through an allowlist of fields.

### What never travels

- which chat saved an entry (`savedFrom.sessionId`); `by` stays;
- `graph.json` itself (the id, `globalChats`, dates), Agent Profile selections;
- linking runs, worker records, token counts, pauses, last errors, `run.log`;
- the search index (`index/`), `mykg-home/`, `pair-checks/` (the round broker's inbox/outbox),
  `mykg/mykg_config.yaml` (rewritten before every run), `mykg/input/` (the store writes it
  again from the entries when the graph opens, byte for byte);
- the two path files of the concept graph (see "Import");
- anything outside the graph's own files (`runtime/`, `workers/`, settings, other graphs).

The export is built from an allowlist, so a file a later version adds does not travel until it
is added on purpose. The builder checks the result against a real export: no appdir path, no
chat or account id anywhere in the zip.

## Constraints

- **Size.** "Main" is about 3,900 files and 55 MB before compression for 144 entries; a legal
  graph with thousands of documents will pass 65,535 files. The existing in-memory zip writer
  (`buildZip`) has no zip64 and builds the whole file in memory. The graph file must not have
  those two limits: no ceiling at 65,535 entries or 4 GB, and neither side holds the whole graph
  in daemon memory. The import's compressed size is capped by the shared upload limit (500 MB).
- **Transport.** Upload as a raw `application/octet-stream` body streamed to a temp file
  (AGENTS.md); download as an attachment. Routes live with the other graph routes, in the shared
  API contracts first.
- **Zip safety.** The importer's rules from `agent-profile/import/zip.ts` (no absolute paths,
  `..`, symlinks, encrypted entries; counted declared and inflated sizes) with limits sized for
  a graph.
- **Persisted data.** The new graph-record field for the prompt set is optional and tolerant, in
  `packages/config`; an older daemon that reads the record ignores it (the graph then links with
  the neutral prompts, which is today's behaviour for a non-root graph).
- **Compatibility.** New routes, plus optional fields added to the graph record and the graph
  info; nothing existing is renamed, removed or made required. The partner's Orquester must run
  a version that has this feature (and so multiple graphs).
- **Live daemon.** Nothing here is verified by driving the live daemon.

## Left to the builder

- Route paths, wire types, error codes, limits (entries, inflated bytes) and their messages.
- How the zip is written without the two limits above (a streaming writer with zip64, or
  another approach that keeps one `.zip` the importer's rules can read).
- How the export holds linking off and reads a consistent snapshot of the store.
- How the registry adopts an unpacked directory (the temp name must be one the registry and a
  downgraded daemon both ignore).
- Whether `agent_inbox/` and `agent_outbox/` inside the concept graph can be left out. They are
  half the file. Keep them unless a test shows that an incremental run after an import asks no
  more tasks without them.
- Where the myKG version in the marker comes from, and what a mismatch with the receiver's
  runtime means. Today nothing in linking compares versions; the default is to record it and
  treat the imported graph like the server's own graphs.
- The exact UI states (working, progress, notices), following the Agent Profile import/export.

## Verification the builder owes

1. **Round trip, different appdir:** build a graph in one appdir, export, import into another
   appdir at a different path; entries, collections, concepts, links, merges, summaries and
   insights answer the same on both.
2. **Incremental linking after import** (the anti-goal): with the end-to-end harness that runs a
   real myKG child against scripted answers, save one new document on the imported graph and
   assert myKG asks tasks for that document only. The harness's myKG is a stand-in that does
   not model the folder registry, so the path files are also checked once by hand against the
   installed myKG on a temporary copy of the real base (item 5).
3. **Prompt set:** an imported root-built graph still shows worker chats myKG's own prompts; an
   imported neutral graph the neutral ones with its subject. A source graph with a rebuild
   requested or a failed last run imports without a rebuild or a full run starting.
4. **Refusals:** each one in "Refusals", plus an interrupted import leaving nothing behind after
   a restart, and an existing graph untouched by a refused import.
5. **Privacy:** a test that the zip holds no saving-chat id, worker, token or run data; and a
   one-off check on a temporary copy of the user's real base: export, import into a scratch
   appdir, same counts (144 entries, 3,314 concepts, 6 collections, 173 merges), no appdir path
   or chat id in the file. No linking run on real data.
6. **UI:** the two menu items, the notices and a refusal, in DOM tests; both frontends build.
