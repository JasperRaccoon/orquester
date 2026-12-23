/** The new-tab launcher's filter: which entries a query keeps, and which one Enter runs. */

export interface LaunchEntry {
  id: string;
  label: string;
  /** Other words it answers to ("terminal" for a shell, an agent's id). */
  keywords?: string;
}

const fold = (text: string): string => text.normalize("NFKD").replace(/\p{M}/gu, "").toLowerCase();

/** The entries holding every word of `query`, in their own order. */
export function filterEntries<T extends LaunchEntry>(entries: readonly T[], query: string): T[] {
  const words = fold(query).split(/\s+/).filter(Boolean);
  if (words.length === 0) return [...entries];
  return entries.filter((entry) => {
    const text = fold(`${entry.label} ${entry.keywords ?? ""}`);
    return words.every((word) => text.includes(word));
  });
}

/** The one Enter runs after typing: a name the query starts, else a word of a name it starts, else the first. */
export function bestEntry<T extends LaunchEntry>(shown: readonly T[], query: string): T | null {
  const text = fold(query).trim();
  if (text === "") return shown[0] ?? null;
  return (
    shown.find((entry) => fold(entry.label).startsWith(text)) ??
    shown.find((entry) => fold(entry.label).includes(` ${text}`)) ??
    shown[0] ??
    null
  );
}
