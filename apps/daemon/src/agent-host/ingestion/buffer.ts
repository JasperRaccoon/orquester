/**
 * The write-side delta buffer.
 *
 * Assistant, reasoning and plan deltas buffer per message and flush every
 * **250 ms or 8 KB, whichever first**, preferring a paragraph or closed-fence
 * boundary so a flush never splits a code block. Command and file-change
 * output deltas use the same buffer keyed by item id.
 *
 * It is a write reducer, not just a wire one: it sits upstream of
 * `events.ndjson`, so a token-by-token provider becomes a few appended events
 * per second per message.
 *
 * *T3: `ProviderRuntimeIngestion.ts:117-122` — `MIN_ASSISTANT_DELIVERY_INTERVAL_MS = 400`,
 * `MAX_BUFFERED_ASSISTANT_CHARS = 24_000`; `:1325-1370` — paragraph split, pacing check and the
 * over-budget flush valve. differs: 250 ms / 8 KB here, and a real timer rather than
 * flush-on-next-delta, so a model that stops mid-paragraph still delivers within one window.*
 */

import { hasRenderableText, splitBufferedText } from "./text-boundary.ts";

/** Flush every 250 ms … */
const BATCH_INTERVAL_MS = 250;
/** … or 8 KB, whichever first. Measured in UTF-16 code units, the cheap bound. */
const BATCH_MAX_CHARS = 8 * 1024;

type TimerHandle = ReturnType<typeof setTimeout>;

/**
 * One buffered stream. Owned by {@link DeltaBufferSet}; the set is what
 * ingestion holds, because a flush has to know which message it belongs to.
 */
interface BufferEntry {
  text: string;
  /** Stamp the first delta of the block carried, so "Thought for …" measures the model. */
  openedAt: string;
  timer: TimerHandle | null;
}

export interface BufferFlush {
  key: string;
  text: string;
  openedAt: string;
}

/**
 * A set of independently paced buffers, keyed by message id (or item id for
 * tool output).
 */
export class DeltaBufferSet {
  readonly #now: () => number;
  readonly #onTimerFlush: (flush: BufferFlush) => void;
  readonly #entries = new Map<string, BufferEntry>();
  /**
   * Epoch millis of the last delivery per key. Deliberately NOT on the entry:
   * a delivery that empties the buffer disposes the entry, and losing the
   * stamp with it would make the very next delta unpaced — turning a
   * paragraph-per-token model back into one event per token.
   */
  readonly #lastDeliveredAtMs = new Map<string, number>();

  constructor(options: {
    now: () => number;
    /** Called when the 250 ms window expires. `append` returns its flush instead. */
    onTimerFlush: (flush: BufferFlush) => void;
  }) {
    this.#now = options.now;
    this.#onTimerFlush = options.onTimerFlush;
  }

  /** Whether anything but blank text is buffered under `key`. */
  hasText(key: string): boolean {
    return hasRenderableText(this.#entries.get(key)?.text);
  }

  keys(): string[] {
    return [...this.#entries.keys()];
  }

  /**
   * Append a delta. Returns what to deliver now, or `null` when it stays
   * buffered. Delivers early on a paragraph/fence boundary once the 250 ms
   * pacing window has passed, and unconditionally once the buffer passes 8 KB.
   */
  append(key: string, delta: string, createdAt: string): BufferFlush | null {
    const entry = this.#entries.get(key) ?? {
      text: "",
      openedAt: createdAt,
      timer: null
    };
    entry.text += delta;
    this.#entries.set(key, entry);

    const nowMs = this.#now();
    const { ready, rest } = splitBufferedText(entry.text);
    const lastDeliveredAtMs = this.#lastDeliveredAtMs.get(key);
    const paced =
      lastDeliveredAtMs === undefined || nowMs - lastDeliveredAtMs >= BATCH_INTERVAL_MS;

    if (paced && ready.trim().length > 0 && rest.length <= BATCH_MAX_CHARS) {
      this.#lastDeliveredAtMs.set(key, nowMs);
      if (rest.length > 0) {
        entry.text = rest;
        this.#arm(key, entry);
      } else {
        this.#dispose(key, entry);
      }
      return { key, text: ready, openedAt: entry.openedAt };
    }

    if (entry.text.length > BATCH_MAX_CHARS) {
      // Safety valve: the 8 KB bound is memory, so it wins over the fence rule.
      this.#lastDeliveredAtMs.set(key, nowMs);
      this.#dispose(key, entry);
      return { key, text: entry.text, openedAt: entry.openedAt };
    }

    this.#arm(key, entry);
    return null;
  }

  /** Take everything buffered for a key and forget it; `null` when nothing is buffered. */
  take(key: string): BufferFlush | null {
    const entry = this.#entries.get(key);
    if (entry === undefined) {
      return null;
    }
    this.#dispose(key, entry);
    // A take is a finalisation: the next stream under this key is a new block.
    this.#lastDeliveredAtMs.delete(key);
    return { key, text: entry.text, openedAt: entry.openedAt };
  }

  /** {@link take}, but blank text stays buffered and answers `null`. */
  takeText(key: string): BufferFlush | null {
    return this.hasText(key) ? this.take(key) : null;
  }

  /** Drop a key's buffer without delivering it. */
  discard(key: string): void {
    const entry = this.#entries.get(key);
    if (entry !== undefined) {
      this.#dispose(key, entry);
    }
    this.#lastDeliveredAtMs.delete(key);
  }

  /**
   * Every pending timer, cancelled, and every key forgotten — including the
   * pacing stamps, which are otherwise kept for a key that never gets a
   * `take`/`discard`.
   */
  clear(): void {
    for (const [key, entry] of [...this.#entries]) {
      this.#dispose(key, entry);
    }
    this.#lastDeliveredAtMs.clear();
  }

  #arm(key: string, entry: BufferEntry): void {
    if (entry.timer !== null) {
      return;
    }
    entry.timer = setTimeout(() => {
      const current = this.#entries.get(key);
      if (current === undefined) {
        return;
      }
      current.timer = null;
      const { ready, rest, openFence } = splitBufferedText(current.text);
      if (ready.trim().length > 0) {
        this.#lastDeliveredAtMs.set(key, this.#now());
        const openedAt = current.openedAt;
        if (rest.length > 0) {
          current.text = rest;
          this.#arm(key, current);
        } else {
          this.#dispose(key, current);
        }
        this.#onTimerFlush({ key, text: ready, openedAt });
        return;
      }
      if (openFence || current.text.trim().length === 0) {
        // "a flush never splits a code block": hold the block one more window.
        // The 8 KB valve in `append` still bounds the buffer, and the timer is
        // NOT re-armed — a provider that stops mid-fence would otherwise keep
        // a 250 ms timer alive for the life of the host. The next
        // `append` re-arms it, which is the only thing that can change the
        // buffer anyway.
        return;
      }
      const text = current.text;
      const openedAt = current.openedAt;
      this.#lastDeliveredAtMs.set(key, this.#now());
      this.#dispose(key, current);
      this.#onTimerFlush({ key, text, openedAt });
    }, BATCH_INTERVAL_MS);
  }

  #dispose(key: string, entry: BufferEntry): void {
    if (entry.timer !== null) {
      clearTimeout(entry.timer);
      entry.timer = null;
    }
    this.#entries.delete(key);
  }
}
