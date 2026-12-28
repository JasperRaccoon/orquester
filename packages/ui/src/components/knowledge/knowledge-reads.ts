// How the Knowledge view's graph and insights views read the daemon: a read that keeps its last
// answer in sight, the tick that repeats it when the knowledge changes, and whether the daemon has
// a route at all (one that predates it answers 404).

import { useCallback, useEffect, useRef, useState } from "react";

import { isMissingRoute, knowledgeStore } from "../../lib/knowledge/store";
import { knowledgeErrorText } from "./knowledge.logic";

type Load<T> = { status: "loading"; answer: T | null } | { status: "ready"; answer: T } | { status: "error"; message: string; answer: T | null };

/**
 * Reads one layer's answer while `enabled`: again when `read` (memoized on what it asks for) or
 * `tick` moves. Coming back to the layer reads again only when one of them moved meanwhile.
 * `onRefused` may take a refusal over (true: no error is shown).
 */
export function useLayerLoad<T>(
  enabled: boolean,
  read: ((signal: AbortSignal) => Promise<T>) | null,
  tick: number,
  onRefused: (error: unknown) => boolean
): Load<T> {
  const [load, setLoad] = useState<Load<T>>({ status: "loading", answer: null });
  const onRefusedRef = useRef(onRefused);
  onRefusedRef.current = onRefused;
  const fetched = useRef<{ read: unknown; tick: number } | null>(null);
  useEffect(() => {
    if (!enabled || !read || (fetched.current?.read === read && fetched.current.tick === tick)) return;
    const controller = new AbortController();
    setLoad((l) => ({ status: "loading", answer: l.answer }));
    read(controller.signal)
      .then((answer) => {
        if (controller.signal.aborted) return;
        fetched.current = { read, tick };
        setLoad({ status: "ready", answer });
      })
      .catch((error: unknown) => {
        if (controller.signal.aborted || onRefusedRef.current(error)) return;
        setLoad((l) => ({ status: "error", message: knowledgeErrorText(error), answer: l.answer }));
      });
    return () => controller.abort();
  }, [enabled, read, tick]);
  return load;
}

/** Bumped when the graph changes (`knowledge.changed`, through the store's revisions), and with `entriesToo` when entries do. */
export function useRevisionTick(entriesToo: boolean): [number, () => void] {
  const [tick, setTick] = useState(0);
  useEffect(
    () =>
      knowledgeStore.subscribe((state, previous) => {
        if (state.graphRevision !== previous.graphRevision || (entriesToo && state.entriesRevision !== previous.entriesRevision)) setTick((t) => t + 1);
      }),
    [entriesToo]
  );
  return [tick, useCallback(() => setTick((t) => t + 1), [])];
}

/**
 * Whether the daemon serves a route: null until known, false for a client without it (`probeOf`
 * gives none). A small read asks, unless `skip` (the view's own read will tell); what is learnt is
 * remembered per client in `cache`. `probeOf` must keep its identity between renders.
 */
export function useRouteSupport<A extends object>(
  api: A | null,
  cache: WeakMap<object, boolean>,
  probeOf: (api: A) => ((signal: AbortSignal) => Promise<unknown>) | undefined,
  skip: boolean
): [boolean | null, (supported: boolean) => void] {
  const known = (): boolean | null => (api ? (probeOf(api) ? (cache.get(api) ?? null) : false) : null);
  const [supported, setSupported] = useState<boolean | null>(known);
  const record = useCallback(
    (value: boolean) => {
      if (api) cache.set(api, value);
      setSupported(value);
    },
    [api, cache]
  );
  useEffect(() => {
    setSupported(known());
    const probe = api ? probeOf(api) : undefined;
    if (!api || !probe || cache.has(api) || skip) return;
    const controller = new AbortController();
    probe(controller.signal)
      .then(() => {
        if (!controller.signal.aborted) record(true);
      })
      .catch((error: unknown) => {
        // Any answer but "no such route" means the daemon has it (a refusal shows when it is used).
        if (!controller.signal.aborted) record(!isMissingRoute(error));
      });
    return () => controller.abort();
    // `known` reads `api`, `cache` and `probeOf`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [api, cache, probeOf, skip, record]);
  return [supported, record];
}
