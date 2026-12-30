/**
 * A copy on this device of each recording not transcribed yet, second by second, so one that a reload,
 * a crash or a phone closing the app cut short can still be transcribed. Gone once it is delivered or
 * discarded.
 */

interface Kept {
  id: string;
  /** The connection its chat belongs to. */
  server: string;
  sessionId: string;
  at: number;
}

export interface KeptRecording {
  add(frame: Int16Array<ArrayBuffer>): void;
  /** Nothing more is added: keep the last frames too. */
  end(): void;
  drop(): void;
}

const MAX_AGE_MS = 7 * 24 * 60 * 60 * 1000;
/** Frames of 100 ms: at most this many are lost. */
const CHUNK_FRAMES = 10;

let opened: Promise<IDBDatabase> | undefined;
function open(): Promise<IDBDatabase> {
  return opened ??= new Promise((resolve, reject) => {
    const request = indexedDB.open("orquester-voice", 1);
    request.onupgradeneeded = () => {
      request.result.createObjectStore("recordings", { keyPath: "id" });
      request.result.createObjectStore("chunks");
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

/** Without the locks a recording in progress in another tab would look abandoned. */
const supported = (): boolean => typeof indexedDB !== "undefined" && typeof navigator !== "undefined" && !!navigator.locks;

let last: Promise<unknown> = Promise.resolve();
/** One after the other, in order. A device that keeps nothing (a private window, a full disk) still dictates. */
function write(change: (recordings: IDBObjectStore, chunks: IDBObjectStore) => void): Promise<unknown> {
  return last = last.then(open).then(db => new Promise<void>((resolve, reject) => {
    const transaction = db.transaction(["recordings", "chunks"], "readwrite");
    change(transaction.objectStore("recordings"), transaction.objectStore("chunks"));
    transaction.oncomplete = () => resolve();
    transaction.onerror = transaction.onabort = () => reject(transaction.error);
  })).catch(() => {});
}

const chunksOf = (id: string): IDBKeyRange => IDBKeyRange.bound([id], [id, []]);
function remove(id: string): Promise<unknown> {
  return write((recordings, chunks) => {
    recordings.delete(id);
    chunks.delete(chunksOf(id));
  });
}

/** Resolves to the release, or null when another tab has it. */
function hold(id: string): Promise<(() => void) | null> {
  return new Promise(resolve => {
    navigator.locks.request(`orquester-voice:${id}`, { ifAvailable: true }, lock =>
      lock ? new Promise<void>(release => resolve(release)) : resolve(null)
    ).catch(() => resolve(null));
  });
}

export function keepRecording(recording: Omit<Kept, "at">): KeptRecording {
  if (!supported()) return { add() {}, end() {}, drop() {} };
  const held = hold(recording.id);
  let pending: Int16Array<ArrayBuffer>[] = [];
  let count = 0;
  let dropped = false;
  void write(recordings => recordings.put({ ...recording, at: Date.now() } satisfies Kept));
  const end = () => {
    if (pending.length === 0 || dropped) return;
    const chunk = pending;
    pending = [];
    void write((_, chunks) => chunks.put(chunk, [recording.id, count++]));
  };
  return {
    add(frame) {
      pending.push(frame);
      if (pending.length >= CHUNK_FRAMES) end();
    },
    end,
    drop() {
      if (dropped) return;
      dropped = true;
      void remove(recording.id).then(() => held).then(release => release?.());
    }
  };
}

/** The recordings of `server` that a page left behind. This one has them from now on. */
export async function takeLeftRecordings(server: string): Promise<{ id: string; sessionId: string; frames: Int16Array<ArrayBuffer>[]; kept: KeptRecording }[]> {
  if (!supported()) return [];
  const read = async <T>(request: (recordings: IDBObjectStore, chunks: IDBObjectStore) => IDBRequest<T>): Promise<T> => {
    const transaction = (await open()).transaction(["recordings", "chunks"]);
    const asked = request(transaction.objectStore("recordings"), transaction.objectStore("chunks"));
    return new Promise((resolve, reject) => {
      asked.onsuccess = () => resolve(asked.result);
      asked.onerror = () => reject(asked.error);
    });
  };
  const left = [];
  try {
    await last;
    for (const { id, at, server: owner, sessionId } of await read<Kept[]>(recordings => recordings.getAll())) {
      const old = Date.now() - at > MAX_AGE_MS;
      if (owner !== server && !old) continue;
      const release = await hold(id);
      if (!release) continue;
      const frames = old ? [] : (await read<Int16Array<ArrayBuffer>[][]>((_, chunks) => chunks.getAll(chunksOf(id)))).flat();
      const drop = () => void remove(id).then(release);
      if (frames.length === 0) drop();
      else left.push({ id, sessionId, frames, kept: { add() {}, end() {}, drop } });
    }
  } catch {
    /* nothing to recover */
  }
  return left;
}

/** Signing out leaves none of them on the device. */
export function clearRecordings(): void {
  if (supported()) void write((recordings, chunks) => {
    recordings.clear();
    chunks.clear();
  });
}
