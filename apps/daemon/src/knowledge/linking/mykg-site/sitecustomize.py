"""Orquester's runtime patch of myKG 0.4.10, loaded by the myKG child as ``sitecustomize``.

The linking runner puts this directory on the child's ``PYTHONPATH`` (``runner.ts`` ``mykgEnv``),
so Python imports this module at start-up, before myKG. Nothing of myKG is imported here: a
meta-path hook waits for ``mykg.name_normalizer`` and, once it has run, replaces one function.

``run_name_normalization`` asks the LLM for its batches (one concept type each) one after the
other, so with thousands of names a run waits hours on one worker chat while the others idle. The
batches are independent (disjoint types), so they are asked at once here, up to Pass 2's
``max_workers`` calls in flight, and merged in batch order exactly as the loop merged them. The
prompts and labels are myKG's, so its answer cache and Orquester's reuse see the same tasks.

Only myKG 0.4.10 is patched (the function is copied from it); any other version, or any failure
while patching, leaves myKG as it is.
"""

from __future__ import annotations

import importlib.abc
import importlib.util
import sys

_TARGET = "mykg.name_normalizer"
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


def _patch(module):
    try:
        from importlib.metadata import version

        if version("mykg") != _VERSION:
            return
        module.run_name_normalization = _parallel(module)
    except Exception as exc:  # noqa: BLE001 - never stop myKG over its patch
        print(f"orquester: myKG's name normalization stays sequential ({exc!r})", file=sys.stderr)


class _Hook(importlib.abc.MetaPathFinder):
    def find_spec(self, name, path=None, target=None):
        if name != _TARGET:
            return None
        sys.meta_path.remove(self)
        spec = importlib.util.find_spec(name)
        if spec is None or spec.loader is None or not hasattr(spec.loader, "exec_module"):
            return spec
        exec_module = spec.loader.exec_module

        def run_then_patch(module):
            exec_module(module)
            _patch(module)

        spec.loader.exec_module = run_then_patch
        return spec


sys.meta_path.insert(0, _Hook())
