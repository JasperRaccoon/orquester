# Knowledge Graph plugin: update an imported graph from a newer graph file

Status: approved 2026-12-12; implemented.

Builds on `2026-12-03-knowledge-graph-export-import-design.md` (graph files) and
`2026-12-03-knowledge-multiple-graphs-design.md` (graphs). Where this text is vague, the current
code and wire contracts win.

## Intent

The user exported a graph and their business partner imported it on another Orquester. The user
keeps adding to their graph and exports it again. When the partner imports the new file, their
copy should come up to date with the user's, instead of being refused ("this graph is already on
this server", today's behaviour) or arriving as a second graph.

The partner chooses how, at import time, after seeing in readable form what would change:

- **Keep their own** (default): the file's documents are brought up to date; what the partner
  saved in their copy stays and is linked on top of the new concept graph.
- **Mirror**: the copy becomes exactly the file; what the partner saved or changed is lost.

Approved mockup (Dec 12, shown in the conversation; not in the repo): the update dialog with the two choices side by side, three figures
(documents before → after, concepts before → after, what will be linked here), "What changed in
the file" (new, updated with the changed paragraphs, removed, collections), "What changed here
since the last update" (documents saved here, the file's documents edited here, the file's
documents deleted here) with what each choice does to them, and a line "Stays as it is here: the
name, who can see it, and the Agent Profiles that select it".

## Terms

- **Source**: the server and graph a file was exported from. **Copy**: the graph on the
  receiving server that came from an import of that source.
- **Baseline**: what the copy received from the source the last time (the first import or the
  last update): for every document from the file, a fingerprint of it as received.
- **Their own**: documents in the copy that did not come from the source.
- **Update**: applying a newer file of the same source to its copy.

## Goals

1. "Import graph…" recognises a file whose graph is already here as a copy, and offers to update
   it instead of refusing. Nothing changes until the partner confirms.
2. A preview, computed on the server from one upload, says in plain language what the file
   changes and what happens to what was changed here, per choice, with document titles and, for
   updated documents, the changed paragraphs.
3. **Keep their own**: the file's documents, collections, concept graph and derived files replace
   the copy's; the partner's own documents stay, keep their collections and are linked on top
   (myKG extracts only them). The file's documents are never linked again here.
4. **Mirror**: the copy becomes the file, exactly as a fresh import would make it, under the same
   graph id. Nothing is linked.
5. The copy keeps its graph id, its name, its visibility and the Agent Profiles that select it or
   its collections. Description and subject follow the file.
6. Copies imported before this feature can be updated too (no re-import, nothing lost).

## Non-goals

- Syncing, automatic or scheduled updates, server-to-server transfer.
- Sending the partner's changes back to the source.
- Choosing per document what to keep (two choices for the whole graph only).
- Merging two concept graphs. The file's concept graph replaces the copy's.
- Updating the source's own graph, the root graph or a graph created here from a file (see
  "Which graph a file updates").

## Anti-goals

- Anything of the partner's lost without them having chosen Mirror, or without the preview having
  said so (their edits to the file's documents and the file's documents they deleted are the
  stated exceptions under Keep their own).
- The file's documents linked again on the receiving server (the reason graph files exist).
- An Agent Profile losing the graph, or a collection the file still has, because of an update; or
  losing any other collection without the preview naming that profile.
- A crash or a refusal halfway leaving the copy missing, half-replaced, or read as two graphs.
- A preview that says one thing and an update that does another.

## Approaches

**Preview from one upload, held, then applied (picked).** The file is uploaded once, unpacked and
checked into the transfer scratch area exactly as an import does, compared with the copy, and kept
there for a while under a preview id. Confirming applies from what was kept: the new graph
directory is built beside the copy and swapped in. One upload; the preview and the update read the
same unpacked file, so they cannot disagree.

Rejected: computing the comparison in the browser (it would have to download the copy too);
uploading twice, once to preview and once to apply (hundreds of MB twice for a large legal graph,
and the second file could differ from the first).

## What the user sees

- **"Import graph…"** as today. When the file's graph is already here (see below), the import
  dialog becomes the update preview of the mockup, for that copy. With no copy here, the import
  runs as today.
- **The choice** is two cards, "Keep their own" marked. Switching updates the figures and what
  each "changed here" line will do. The button reads "Update" or "Mirror the file".
- **Notices at the top of the preview**, when they apply:
  - the file is older than the copy's last update ("This file was exported before the version
    you have: updating goes back to it");
  - the file holds nothing new and nothing changed here ("Nothing to update");
  - the copy was imported before updates existed, so who changed what cannot be told this once
    (see "Copies imported before updates").
- **After the update**: the copy is shown, with a notice of what happened ("Updated “Main (2)”:
  18 added, 6 updated, 2 removed; 12 documents of yours are being linked").
- **Refusals**: a copy being linked ("Update it once linking has finished"); a preview that
  expired or whose copy changed since ("Import the file again"); the root graph or the source's own
  graph (see below).

Exact wording, how many titles a list shows before "…and N more", and how the paragraph diff is
laid out are the builder's, following the mockup.

## Behaviour

### Which graph a file updates

- **A graph's lineage id.** Graph ids cannot name a source: every root graph has the same fixed
  id (`kg_root000000`) on every server. So every graph gets a random **lineage id**, minted the
  first time it is exported (or imported) and kept in its record. A file carries its graph's
  lineage id in the marker (`graph.lineageId`). *(My call, from the builder check.)*
- **A copy records the lineage id of its source** (`sourceLineageId` in its record), written by
  the import and by every update. A copy has its own lineage id too, so a file exported from a
  copy (the partner passing it on) has the copy as its source, never the original.
- **Matching:**
  1. A graph here whose `sourceLineageId` equals the file's lineage id is the copy to update.
  2. Otherwise, for a file or a copy from before updates (either side without the ids): a graph
     that **came from an import** (its record says so; today's imports record an explicit
     `prompts`, graphs created here and the root graph do not) and holds any of the file's entry
     ids, and has no `sourceLineageId` of another lineage.
  3. Anything else that holds the file's entry ids refuses the import as today ("already on this
     server"): the root graph, a graph created here (the user importing their own export, or a
     partner's copy sent back to the source), a copy of another lineage (a copy of a copy
     receiving the original's file). *(My call: restoring one's own graph from a file, and taking
     a partner's changes back, are different features.)*
  4. A file matching two graphs is refused.
  5. A file exported from a copy carries its own source's lineage id (`graph.sourceLineageId`), and
     is never matched by documents alone (rule 2): a partner's copy sent back to a graph that is
     itself an import from before updates, or a sibling copy, is refused as today. *(From review.)*

### The baseline

- An import and every update write the copy's baseline: per document from the file, a fingerprint
  of its body hash and the fields a person edits (title, kind, author, handle, url, posted date,
  and its memberships in **the file's** collections, by their source ids). It also records the
  file's `exportedAt` and the mapping from source collection ids to the copy's own collection ids.
- Memberships in collections created here are not part of the fingerprint: they are the partner's,
  and are carried over (see "Keep their own").
- It is the copy's own file, never exported, and deleted with the graph. A later export of the copy
  (the partner passing it on) is a file whose source is the copy.

### The comparison (what the preview shows)

For each document id:

| In the file | In the copy | In the baseline | Shown as |
|---|---|---|---|
| yes | no | no | new in the file |
| yes | no | yes | the file's document, deleted here (comes back) |
| yes | yes | — | updated in the file when the file's fingerprint differs from the baseline; edited here when the copy's differs from the baseline; both are possible |
| no | yes | yes | removed in the file |
| no | yes | no | saved here (their own) |

Collections: new in the file, renamed in the file, removed in the file, created here, by the
mapping in the baseline. **A collection that will go, and that an Agent Profile selects, is named
with those profiles** ("Agent Profile “Sales” selects it"): removed in the file (both choices,
unless kept as below), or created here (Mirror). *(My call: an update may remove a collection,
but never without the preview saying which profiles it affects.)* Figures: documents before → after for each choice; concepts before →
after (the file's concept count); what will be linked here (Keep their own: their own documents
and the tasks the rebuild estimate's rule gives for them; Mirror: nothing).

Updated documents carry their changes: the fields that changed, and the body as a paragraph diff
(removed and added paragraphs, unchanged ones collapsed). A document edited here and updated in
the file shows the file's version winning.

### Keep their own

The new graph directory is the file's, as an import would unpack it, plus:
- the partner's own documents, unchanged, marked to be linked (myKG's next update run sees them as
  new files against the file's concept graph and extracts only them);
- collections created here, kept with their ids, **and every document's membership in them**,
  the file's documents included (a partner filing the user's documents into their own
  collections is the most likely change, and Agent Profiles may select those collections);
- the file's collections under the copy's ids from the mapping (new ones minted); a collection
  removed in the file is removed, unless one of the partner's own documents is in it (then it
  stays);
- concept merges the partner undid stay undone; everything else of the derived files is the
  file's.
The file's documents arrive as the file has them: edits made here to them are replaced, and the
file's documents deleted here come back. The preview says both.

### Mirror

The new graph directory is exactly what a fresh import of the file makes, except that the file's
collections keep the copy's ids from the mapping (so Agent Profiles keep them). Their own
documents, collections created here and every change made here are gone.

### Applying

- Refused while the copy has a linking run recorded, as an export is; the preview is kept, so the
  update can be asked again once linking has finished. No run starts on the copy between the
  confirmation and the swap. An export and an update of one graph never run at once.
- Refused when the copy holds documents or collection records this build cannot read (written by
  a newer Orquester): the update could neither keep nor show them. *(From review.)*
- The preview is applied only if the copy has not changed since it was computed (any save, edit,
  delete or collection change, or another update): otherwise "Import the file again".
- The new directory is built in the transfer scratch area, then swapped with the copy's in one
  step under the copy's graph id: the copy's modules close, its directory is moved aside, the new
  one moved into place, the modules reopen, the old directory is removed. A daemon that stops
  between the two moves finds the copy aside and no copy in place at its next start, and puts the
  copy back. Requests for the copy during the swap wait or are answered "busy".
- Graph record: name, visibility, creation date and id unchanged; description, subject and prompt
  set from the file; source id and baseline updated.
- After the swap: the graphs event, the copy's status and a changed event (every view refetches),
  a manifest push if collection names changed. The search index is rebuilt locally as after an
  import.

### Previews

- One upload makes one preview. It lives in the transfer scratch area under a preview id, for 30
  minutes, or until it is applied or cancelled, or the daemon restarts (the scratch area is
  cleaned at start). At most one preview per copy: a new one replaces the old.
- The preview answer carries everything the dialog shows for both choices, so switching between
  them asks nothing of the server.

## Copies imported before updates

They have no baseline. Their first update:
- matches by entry ids;
- counts every document only in the copy as their own (kept under Keep their own);
- shows documents that differ from the file as "different from the file" without saying who
  changed them; the file's version wins;
- cannot tell "the file's document deleted here" from "new in the file": both show as new;
- maps collections by name (case-insensitive) between the file and the copy; an unmatched one is
  new in the file, or created here.
The preview says this in one line. That update writes the baseline, so the next one is exact.

## Compatibility

- The marker's new field (`graph.lineageId`) is optional and the format version stays 1: an older
  Orquester imports a new file as before (ignoring it). A file from before updates works for
  updates (entry-id matching, rule 2).
- The graph record gains optional fields (`lineageId`, `sourceLineageId`, and an explicit
  "imported" mark for copies made from now on); the baseline is a new file of the graph's own. An older daemon ignores both, and its export of the copy is a plain file.
- New routes only for preview, apply and cancel; the import route's answer for a known graph
  changes from a 409 refusal to "this is an update" for clients that ask for it. An older client
  keeps getting today's 409.

## Constraints

- Everything the import path guarantees still holds for the unpacked file (zip rules, allowlists,
  nothing of the source server kept, private files, worker-thread unpacking).
- Persisted-data shapes go in `packages/config`, tolerant of other versions; wire shapes in
  `packages/api` first.
- The comparison runs on the server, off the event loop for large graphs (thousands of
  documents), like unpacking.
- Nothing here is verified by driving the live daemon.

## Left to the builder

- Route paths, wire types, error codes and messages; where the baseline file lives and its shape.
- The fingerprint's exact recipe and the paragraph diff algorithm (no diff library is in the
  repo today).
- How the import route tells the client "this is an update" while staying a 409 for old clients.
- How the swap is made crash-safe and how requests behave during it.
- How "the copy has not changed since the preview" is detected.
- How many titles the preview carries per list, and the size limit of a body diff.

## Verification the builder owes

1. **Round trip with changes on both sides** (end-to-end harness, two servers): import; source adds,
   edits and removes documents and collections; copy saves its own, edits one of the file's,
   deletes one; export again; preview figures and lists are as the table says; Keep their own
   leaves exactly the expected documents and collections, links only the partner's own documents
   (myKG tasks for those only), and the Agent Profiles still see the graph and its collections;
   Mirror leaves exactly the file. A version of the test with the baseline ignored must fail.
2. **No re-linking of the file's documents** after either choice.
3. **A copy imported before updates** (a graph record and directory as today's import makes them)
   updates without losing its own documents.
4. **Matching and refusals**: two root graphs' files never match each other's copies; the
   source's own graph, a copy sent back to the source and a copy of another lineage are refused as
   today; a run recorded, a stale or expired preview, a file matching two graphs are refused; none
   changes anything.
5. **Crash safety**: a daemon stopped between the moves restores the copy at its next start.
6. **UI**: the update preview from Import graph…, switching choices, the notices, applying, a
   refusal; DOM tests; the web build.
7. One-off check on a temporary copy of the user's real base: export, import, export again with a
   change, update both ways; counts and no myKG tasks for the file's documents.
