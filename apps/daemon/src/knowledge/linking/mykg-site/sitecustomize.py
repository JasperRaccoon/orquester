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
falls back to myKG's own resolution, unchanged.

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


def _per_document_ids(module):
    from copy import deepcopy

    def assign_stable_ids(raw):
        updated = deepcopy(raw)
        global_id_map = {}
        all_stable_ids = set()
        document_maps = {}
        for name, file_data in updated.items():
            own = {}
            for node in file_data["nodes"]:
                raw_name = node["attributes"].get("name", {})
                name_val = module._coerce_attr(raw_name)["value"] if raw_name else None
                name_val = name_val or node["id"]
                new_id = module._stable_id(node["type"], str(name_val))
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


def _patch_normalizer(module):
    module.run_name_normalization = _parallel(module)


def _patch_assembler(module):
    module.assign_stable_ids = _per_document_ids(module)


_PATCHES = {"mykg.name_normalizer": _patch_normalizer, "mykg.assembler": _patch_assembler}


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
