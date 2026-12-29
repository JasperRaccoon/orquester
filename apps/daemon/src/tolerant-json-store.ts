/**
 * The base of the daemon's tolerant JSON stores:
 *
 * - a missing file is an empty store that loaded cleanly;
 * - a file whose OUTER shape does not parse is moved aside to `<file>.corrupt-<stamp>` and the
 *   store is read-only until the next start, so nothing is ever written where the owner's data
 *   may have been; a file that cannot be read at all (permissions, I/O) is read-only too;
 * - writes are chained and atomic (temp file + rename, 0600), and each serializes the state when
 *   it RUNS, so the last write always carries the latest state.
 */

import { readFile, rename } from "node:fs/promises";

import { writeFileAtomic } from "./agent-hooks.ts";

type Logger = Pick<Console, "warn" | "error">;

type JsonRead = { kind: "value"; value: unknown } | { kind: "missing" } | { kind: "unreadable"; code: string } | { kind: "corrupt"; detail: string };

/** A store's state, and what its file holds. */
export class SavedState<S> {
  saved: S;

  constructor(public current: S) {
    this.saved = current;
  }

  /** The state as read from the file. */
  reset(state: S): void {
    this.current = state;
    this.saved = state;
  }
}

/** Read a JSON file: its value, `missing`, `unreadable` (with the errno) or `corrupt` (not JSON). */
async function readJson(file: string): Promise<JsonRead> {
  let text: string;
  try {
    text = await readFile(file, "utf8");
  } catch (error) {
    const code = (error as NodeJS.ErrnoException)?.code;
    if (code === "ENOENT") return { kind: "missing" };
    return { kind: "unreadable", code: code ?? "unknown error" };
  }
  try {
    return { kind: "value", value: JSON.parse(text) };
  } catch (error) {
    return { kind: "corrupt", detail: `not JSON: ${error instanceof Error ? error.message : String(error)}` };
  }
}

export abstract class TolerantJsonStore {
  /** Why writes are refused this run, or null. */
  readOnlyReason: string | null = null;
  private writes: Promise<void> = Promise.resolve();

  protected constructor(
    protected readonly file: string,
    protected readonly logger: Logger,
    private readonly what: string
  ) {}

  /** Read the file and hand its value to `accept` (which may throw: the file is then quarantined). Never throws. */
  protected async read(accept: (value: unknown) => void, reset: () => void): Promise<void> {
    this.readOnlyReason = null;
    reset();
    const read = await readJson(this.file);
    if (read.kind === "missing") {
      return;
    }
    if (read.kind === "unreadable") {
      this.readOnlyReason = `${this.name()} could not be read (${read.code})`;
      this.logger.error(`${this.readOnlyReason}; ${this.what} are read-only until the next start.`);
      return;
    }
    if (read.kind === "corrupt") {
      await this.quarantine(read.detail);
      return;
    }
    try {
      accept(read.value);
    } catch (error) {
      reset();
      await this.quarantine(error instanceof Error ? error.message : String(error));
    }
  }

  /** Queue an atomic write of `serialize()` (called when the write runs). Never rejects. */
  protected queueWrite(serialize: () => unknown): Promise<void> {
    return this.write(serialize).then(() => undefined);
  }

  /**
   * Save a change already made to `state.current`. When the write fails this rejects and the change is
   * taken back, unless a later one stands on it: a change that would be lost at the next restart is refused.
   */
  protected async saveChange<S>(state: SavedState<S>, serialize: (state: S) => unknown): Promise<void> {
    const change = state.current;
    let written = change;
    const failed = await this.write(() => serialize((written = state.current)));
    if (failed === null) {
      state.saved = written;
      return;
    }
    if (state.current === change) state.current = state.saved;
    throw new Error(`${this.name()} could not be written (${failed})`);
  }

  /** Queue a write; resolves with why it failed (logged), or null. */
  private write(serialize: () => unknown): Promise<string | null> {
    const written = this.writes.then(async () => {
      if (this.readOnlyReason !== null) return null;
      try {
        await writeFileAtomic(this.file, `${JSON.stringify(serialize(), null, 2)}\n`, 0o600, false);
        return null;
      } catch (error) {
        this.logger.error(`Failed to write ${this.name()}`, error);
        return (error as NodeJS.ErrnoException)?.code ?? "unknown error";
      }
    });
    this.writes = written.then(() => undefined);
    return written;
  }

  /** Resolves once every queued write has run. */
  flush(): Promise<void> {
    return this.writes;
  }

  private name(): string {
    return this.file.split("/").pop() ?? this.file;
  }

  private async quarantine(detail: string): Promise<void> {
    const aside = `${this.file}.corrupt-${new Date().toISOString().replace(/[:.]/g, "-")}`;
    try {
      await rename(this.file, aside);
      this.readOnlyReason = `${this.name()} was corrupt (${detail}) and was moved to ${aside}`;
    } catch (error) {
      const code = (error as NodeJS.ErrnoException)?.code;
      this.readOnlyReason = `${this.name()} is corrupt (${detail}) and could not be moved aside (${code ?? "unknown error"})`;
    }
    this.logger.error(`${this.readOnlyReason}; ${this.what} are read-only until the next start.`);
  }
}
