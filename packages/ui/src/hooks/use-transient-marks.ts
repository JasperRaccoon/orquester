import { useEffect, useRef, useState } from "react";

/**
 * The marks an agent overlay shows: one per entry that arrives while `active`, for `ttlMs` each.
 * What is there at the first look, and what arrives while inactive, never draws; becoming inactive
 * clears the marks. A burst draws its last `fresh` entries, and at most `kept` marks show at once.
 */
export function useTransientMarks<E extends { id: string }, M extends { id: string }>(
  entries: readonly E[],
  active: boolean,
  toMark: (entry: E) => M | null,
  { fresh: maxFresh, kept, ttlMs }: { fresh: number; kept: number; ttlMs: number }
): M[] {
  const seen = useRef<Set<string> | null>(null);
  const [marks, setMarks] = useState<M[]>([]);
  const latestToMark = useRef(toMark);
  latestToMark.current = toMark;
  const timers = useRef(new Set<ReturnType<typeof setTimeout>>());

  useEffect(() => {
    if (seen.current === null || !active) {
      seen.current = new Set(entries.map((entry) => entry.id));
      return;
    }
    const known = seen.current;
    const fresh = entries.filter((entry) => !known.has(entry.id));
    if (fresh.length === 0) return;
    for (const entry of fresh) known.add(entry.id);
    const next = fresh
      .slice(-maxFresh)
      .map((entry) => latestToMark.current(entry))
      .filter((mark): mark is M => mark !== null);
    if (next.length === 0) return;
    setMarks((current) => [...current, ...next].slice(-kept));
    const ids = new Set(next.map((mark) => mark.id));
    const timer = setTimeout(() => {
      timers.current.delete(timer);
      setMarks((current) => current.filter((mark) => !ids.has(mark.id)));
    }, ttlMs);
    timers.current.add(timer);
  }, [entries, active, maxFresh, kept, ttlMs]);

  useEffect(() => {
    if (!active) setMarks([]);
  }, [active]);

  useEffect(
    () => () => {
      for (const timer of timers.current) clearTimeout(timer);
      timers.current.clear();
    },
    []
  );

  return marks;
}
