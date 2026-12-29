/** What every list of a provider's per-cwd overlays keeps. */

/** At most this many per-cwd overlays are retained per provider. */
export const MAX_WORKSPACE_SNAPSHOTS = 16;

/**
 * A probe that comes back empty never blanks a non-empty cached list. Asked per
 * list: a transient failure recovers to `[]` in one (an `EACCES` on a skills
 * dir, a `skills/list` timeout) while the others are still good.
 */
export function keepNonEmpty<T>(next: readonly T[], previous: readonly T[] | undefined): T[] {
  return [...(next.length > 0 ? next : (previous ?? []))];
}
