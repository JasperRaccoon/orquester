/**
 * Minimal per-key TTL memoizer for provider listings. Bitbucket Cloud's REST
 * budget has a ~1,000 req/h floor and the repo picker re-lists workspaces +
 * repos on every open — a short TTL absorbs that without ever serving stale
 * data for long. Failed fetches are not cached, nor one an `invalidate()` overtook.
 */
export class TtlCache<T> {
  private readonly entries = new Map<string, { at: number; value: T }>();
  /** Counts every key's: a fetch in flight under another key only loses its caching. */
  private invalidations = 0;

  constructor(private readonly ttlMs: number) {}

  async get(key: string, fetcher: () => Promise<T>): Promise<T> {
    const hit = this.entries.get(key);
    if (hit && Date.now() - hit.at <= this.ttlMs) {
      return hit.value;
    }
    const before = this.invalidations;
    const value = await fetcher();
    if (this.invalidations === before) {
      this.entries.set(key, { at: Date.now(), value });
    }
    return value;
  }

  /** Forget `key`, also what a fetch in flight is about to answer. */
  invalidate(key: string): void {
    this.invalidations += 1;
    this.entries.delete(key);
  }
}
