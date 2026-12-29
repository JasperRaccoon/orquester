"""Orquester's runtime patch of myKG 0.4.10, loaded by the myKG child as ``sitecustomize``.

The linking runner puts this directory on the child's ``PYTHONPATH`` (``runner.ts`` ``mykgEnv``),
so Python imports this module at start-up, before myKG. Nothing of myKG is imported here: a
meta-path hook waits for the patched modules and, once each has run, replaces one function in it.

**Name normalization** (``mykg.name_normalizer``):

``run_name_normalization`` asks the LLM for its batches (one concept type each) one after the
other, so with thousands of names a run waits hours on one worker chat while the others idle. The
batches are independent (disjoint types), so they are asked at once here, up to Pass 2's
``max_workers`` calls in flight, and merged in batch order exactly as the loop merged them. The
prompts and labels are myKG's, so its answer cache and Orquester's reuse see the same tasks.

**Stable ids** (``mykg.assembler``): ``assign_stable_ids`` maps every node's local id (the one the
LLM made up in one document's answer: ``agreement-nda``, ``org-newry``) to its stable id in ONE map
for the whole corpus, the last document's mapping winning, and then resolves every document's
edges through it. Local ids repeat across documents, so a document's edges ended on another
document's node (one NDA held the parties, signatures and obligations of dozens of NDAs). Here a
document's edges resolve through that document's own nodes first; an endpoint it does not define
falls back to myKG's own resolution, unchanged. The ids also unify what is one concept:

- a type the LLM made up that the schema lacks becomes the schema type its name ends with, words
  singular ("ServiceAgreement" -> "ServicesAgreement", "ConfidentialityObligation" -> "Obligation");
- a name found under a type and under a more specific type of it (the schema's parents) is one
  concept of the more specific type ("Newry Global Media" as Organization and as Company);
- names are compared without the accents of Latin letters, case or punctuation ("Isabel García" /
  "Isabel Garcia"; a "+" or "#" that ends a word counts: "C", "C++" and "C#"), and for people and
  organizations without spaces either ("IsabelGarcia"); a group takes its most frequent name. Names
  under unrelated types ("500 EUR" as an amount and as a payment term) stay apart.

The schema's parents come from the session's ``schema.json``, read when the assemble step starts
(``mykg.steps.step_assemble``); without it the types are left as they are.

**Ids of other scripts** (``mykg.ids``): myKG's ``stable_id`` keeps only ``a-z0-9`` of a name, which
gives every Person named in Chinese or Russian the one id ``person-``, within a document (Pass 2) and
across them. An id that would lose letters or signs that way ends with a hash of what it is made of.

Only myKG 0.4.10 is patched (the functions are copied from it); any other version, or any failure
while patching, leaves myKG as it is.
"""

from __future__ import annotations

import importlib.abc
import importlib.util
import sys

_VERSION = "0.4.10"


def _parallel(module):
    from concurrent.futures import ThreadPoolExecutor

    def run_name_normalization(inventory, adapter):
        cfg = module._cfg
        json = module.json
        capped = {t: names[: cfg.NORMALIZE_NAMES_MAX_PER_TYPE] for t, names in inventory.items() if len(names) >= 2}
        if not capped:
            return {}, []

        budget = cfg.NORMALIZE_NAMES_BATCH_TOKEN_TARGET
        batches = []
        current = {}
        for t, names in capped.items():
            entry = {t: names}
            if current and module._estimate_tokens({**current, **entry}) > budget:
                batches.append(current)
                current = entry
            else:
                current.update(entry)
        if current:
            batches.append(current)

        def ask(idx, batch):
            return module.llm_complete_with_retry(
                adapter,
                module.NORMALIZE_SYSTEM_PROMPT,
                json.dumps(batch, ensure_ascii=False),
                context_label=f"normalize_names batch {idx + 1}/{len(batches)}",
            )

        workers = max(1, min(len(batches), int(getattr(cfg, "PASS2_MAX_WORKERS", 1) or 1)))
        with ThreadPoolExecutor(max_workers=workers) as pool:
            answers = list(pool.map(ask, range(len(batches)), batches))

        merged_map = {}
        all_errors = []
        for raw in answers:
            try:
                llm_output = json.loads(raw)
            except (json.JSONDecodeError, ValueError) as exc:
                all_errors.append(f"JSON parse error: {exc}")
                continue
            batch_map, errors = module.validate_normalization_output(llm_output, inventory)
            all_errors.extend(errors)
            merged_map.update(batch_map)
        return merged_map, all_errors

    return run_name_normalization


_assembly = {"parents": None}


def _schema_parents(path):
    import json

    try:
        concepts = json.loads(path.read_text(encoding="utf-8")).get("concepts", [])
    except Exception:  # noqa: BLE001 - no schema: the types stay as they are
        return None
    return {c["type"]: c.get("parent") for c in concepts if isinstance(c, dict) and isinstance(c.get("type"), str)}


def _patch_step_assemble(module):
    run_assemble = module.run_assemble

    def run_with_schema(ctx):
        _assembly["parents"] = _schema_parents(ctx.intermediate_dir / "schema.json")
        try:
            return run_assemble(ctx)
        finally:
            _assembly["parents"] = None

    module.run_assemble = run_with_schema


def _type_words(name):
    import re

    words = re.findall(r"[A-Z]+(?![a-z])|[A-Z]?[a-z0-9]+", name)
    return tuple(w.lower()[:-1] if len(w) > 3 and w.lower().endswith("s") and not w.lower().endswith("ss") else w.lower() for w in words)


def _plain(text):
    """The text without the accents of its Latin letters; in other scripts a mark makes another letter."""
    import unicodedata

    out = []
    latin = False
    for ch in unicodedata.normalize("NFKD", text):
        if not unicodedata.combining(ch):
            latin = ch.isascii()
        elif latin:
            continue
        out.append(ch)
    return unicodedata.normalize("NFC", "".join(out))


def _folded(text):
    """What names are compared by: letters, digits and marks of any script; a name of signs only is kept."""
    import re
    import unicodedata

    plain = _plain(text).lower()
    words = re.sub(r"(?<![\w+#])[+#]+|[+#]+(?=\w)", " ", plain)
    words = "".join(ch if ch in "+#" or unicodedata.category(ch)[0] in "LMN" else " " for ch in words)
    return " ".join(words.split()) or " ".join(plain.split())


def _distinct_ids(module):
    import hashlib
    import re

    mykg_id = module.stable_id

    def stable_id(node_type, name):
        own = mykg_id(node_type, name)
        key = f"{node_type.lower()}\n{_folded(name)}"
        if re.fullmatch(r"[ -~]*\n[a-z0-9 ]*", key):
            return own
        return f"{own.rstrip('-')}-{hashlib.sha256(key.encode('utf-8', 'replace')).hexdigest()[:12]}"

    return stable_id


def _unify(entries, parents):
    """entries: [{"type", "name"}] (mutated: final "type", "name", "key")."""
    from collections import Counter, defaultdict

    def ancestors(t):
        out, seen = [], set()
        while parents and parents.get(t) and parents[t] not in seen:
            t = parents[t]
            seen.add(t)
            out.append(t)
        return out

    if parents:
        known = {t: _type_words(t) for t in parents}
        made_up = {}
        for entry in entries:
            t = entry["type"]
            if t in parents or t in made_up:
                continue
            words = _type_words(t)
            best = None
            for schema_type, schema_words in known.items():
                if 0 < len(schema_words) <= len(words) and words[-len(schema_words):] == schema_words:
                    if best is None or len(schema_words) > len(known[best]):
                        best = schema_type
            made_up[t] = best or t
        for entry in entries:
            entry["type"] = made_up.get(entry["type"], entry["type"])

    entity_roots = {"Person", "Organization"}

    def key(t, name):
        folded = _folded(name)
        if t in entity_roots or entity_roots.intersection(ancestors(t)):
            return folded.replace(" ", "")
        return folded

    if parents:
        types_of = defaultdict(Counter)
        for entry in entries:
            types_of[key(entry["type"], entry["name"])][entry["type"]] += 1
        for entry in entries:
            present = types_of[key(entry["type"], entry["name"])]
            deeper = [d for d in present if entry["type"] in ancestors(d)]
            if not deeper:
                continue
            deepest = [d for d in deeper if not any(d in ancestors(o) for o in deeper if o != d)]
            deepest.sort(key=lambda d: -present[d])
            if len(deepest) == 1 or present[deepest[0]] > present[deepest[1]]:
                entry["type"] = deepest[0]

    groups = defaultdict(Counter)
    for entry in entries:
        entry["key"] = (entry["type"], key(entry["type"], entry["name"]))
        groups[entry["key"]][entry["name"]] += 1
    for entry in entries:
        names = groups[entry["key"]]
        entry["name"] = sorted(names, key=lambda n: (-names[n], -len(n), n))[0]


def _per_document_ids(module):
    from copy import deepcopy

    def assign_stable_ids(raw):
        updated = deepcopy(raw)
        entries = []
        for file_data in updated.values():
            for node in file_data["nodes"]:
                raw_name = node["attributes"].get("name", {})
                name_val = module._coerce_attr(raw_name)["value"] if raw_name else None
                entries.append({"node": node, "type": node["type"], "name": str(name_val or node["id"]), "named": bool(name_val)})
        _unify(entries, _assembly["parents"])
        final = {id(entry["node"]): entry for entry in entries}

        global_id_map = {}
        all_stable_ids = set()
        document_maps = {}
        for name, file_data in updated.items():
            own = {}
            for node in file_data["nodes"]:
                entry = final[id(node)]
                node["type"] = entry["type"]
                if entry["named"] and isinstance(node["attributes"].get("name"), dict):
                    node["attributes"]["name"]["value"] = entry["name"]
                # myKG's own id, of the name without its accents (myKG drops an accented letter: "garca").
                new_id = module._stable_id(entry["type"], _plain(entry["name"]))
                own[node["id"]] = new_id
                global_id_map[node["id"]] = new_id
                all_stable_ids.add(new_id)
                node["id"] = new_id
            document_maps[name] = own

        name_slug_index = {}
        for stable_id in all_stable_ids:
            parts = stable_id.split("-", 1)
            name_slug = parts[1] if len(parts) == 2 else stable_id
            name_slug_index.setdefault(name_slug, []).append(stable_id)

        def resolve(endpoint, own):
            if endpoint in own:
                return own[endpoint]
            if endpoint in global_id_map:
                return global_id_map[endpoint]
            if endpoint in all_stable_ids:
                return endpoint
            parts = endpoint.split("-", 1)
            name_slug = parts[1] if len(parts) == 2 else endpoint
            candidates = name_slug_index.get(name_slug, [])
            if len(candidates) == 1:
                return candidates[0]
            if len(candidates) > 1:
                module.log.warning(
                    "Ambiguous cross-file reference '%s': matches %s — leaving unresolved",
                    endpoint,
                    candidates,
                )
            return endpoint

        for name, file_data in updated.items():
            own = document_maps[name]
            for edge in file_data["edges"]:
                edge["from"] = resolve(edge["from"], own)
                edge["to"] = resolve(edge["to"], own)
        return updated

    return assign_stable_ids


def _patch_ids(module):
    module.stable_id = _distinct_ids(module)


def _patch_normalizer(module):
    module.run_name_normalization = _parallel(module)


def _patch_assembler(module):
    module.assign_stable_ids = _per_document_ids(module)


_PATCHES = {
    "mykg.ids": _patch_ids,
    "mykg.name_normalizer": _patch_normalizer,
    "mykg.assembler": _patch_assembler,
    "mykg.steps.step_assemble": _patch_step_assemble,
}


def _patch(name, module):
    try:
        from importlib.metadata import version

        if version("mykg") != _VERSION:
            return
        _PATCHES[name](module)
    except Exception as exc:  # noqa: BLE001 - never stop myKG over its patch
        print(f"orquester: {name} is left as myKG wrote it ({exc!r})", file=sys.stderr)


class _Hook(importlib.abc.MetaPathFinder):
    def __init__(self):
        self.waiting = set(_PATCHES)

    def find_spec(self, name, path=None, target=None):
        if name not in self.waiting:
            return None
        self.waiting.discard(name)
        sys.meta_path.remove(self)
        try:
            spec = importlib.util.find_spec(name)
        finally:
            if self.waiting:
                sys.meta_path.insert(0, self)
        if spec is None or spec.loader is None or not hasattr(spec.loader, "exec_module"):
            return spec
        exec_module = spec.loader.exec_module

        def run_then_patch(module):
            exec_module(module)
            _patch(name, module)

        spec.loader.exec_module = run_then_patch
        return spec


sys.meta_path.insert(0, _Hook())
