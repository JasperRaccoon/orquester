/** Load a string-to-string map persisted under `key`; non-string values are dropped, any failure reads as empty. */
export function loadStringMap(key: string): Record<string, string> {
  try {
    if (typeof localStorage === "undefined") {
      return {};
    }
    const raw = localStorage.getItem(key);
    if (!raw) {
      return {};
    }
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    const result: Record<string, string> = {};
    for (const [name, value] of Object.entries(parsed)) {
      if (typeof value === "string") {
        result[name] = value;
      }
    }
    return result;
  } catch {
    return {};
  }
}

/** Persist a string map under `key`; a storage failure is non-fatal. */
export function saveStringMap(key: string, map: Record<string, string>): void {
  try {
    if (typeof localStorage === "undefined") {
      return;
    }
    localStorage.setItem(key, JSON.stringify(map));
  } catch {
    /* ignore quota/availability errors — the map stays in-memory only */
  }
}
