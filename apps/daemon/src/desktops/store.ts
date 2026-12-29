import {
  type DesktopRecord,
  type DesktopsFile,
  type RecentLaunchRecord,
  createDefaultDesktopsFile,
  parseDesktopsFile,
  serializeDesktopsFile
} from "@orquester/config";
import { TolerantJsonStore } from "../tolerant-json-store.ts";

/** What the store writes: the live records and the recent launches, read when the write RUNS. */
export interface DesktopsSnapshot {
  desktops: DesktopRecord[];
  recent: Record<string, RecentLaunchRecord[]>;
}

export interface DesktopStoreOptions {
  /** `<appdir>/daemon/desktops.json`. */
  file: string;
  logger?: Pick<Console, "warn" | "error">;
}

/**
 * `desktops.json` ({@link TolerantJsonStore}): records and top-level keys this build cannot use are
 * kept verbatim and written back by every write.
 *
 * `loaded` is false after any read failure: the manager then never reaps a live desktop session it
 * cannot find a record for (the `sessions.ts` rule).
 */
export class DesktopStore extends TolerantJsonStore {
  /** The file as last read: what of it this build cannot use goes back into every write. */
  private lastRead = createDefaultDesktopsFile();
  private snapshot: (() => DesktopsSnapshot) | null = null;
  /** The index was read cleanly (or did not exist). */
  loaded = false;

  constructor(options: DesktopStoreOptions) {
    super(options.file, options.logger ?? console, "desktops");
  }

  /** Read the index; never throws. The records returned are the usable ones. */
  async load(): Promise<DesktopsFile> {
    this.loaded = false;
    await this.read(
      (value) => {
        this.lastRead = parseDesktopsFile(value);
      },
      () => {
        this.lastRead = createDefaultDesktopsFile();
      }
    );
    this.loaded = this.readOnlyReason === null;
    const rejected = this.lastRead.rejected.length;
    if (rejected > 0) {
      this.logger.warn(`desktops.json: ${rejected} desktop record(s) this build cannot read are kept in the file untouched.`);
    }
    return this.lastRead;
  }

  /** Ids of the records kept verbatim because this build cannot read them. */
  rejectedIds(): string[] {
    return this.lastRead.rejected.flatMap((entry) => {
      const id = entry && typeof entry === "object" ? (entry as { id?: unknown }).id : undefined;
      return typeof id === "string" && id.length > 0 ? [id] : [];
    });
  }

  /** The state every write serializes (set once by the manager). */
  setSnapshot(snapshot: () => DesktopsSnapshot): void {
    this.snapshot = snapshot;
  }

  /** Queue a write of the current snapshot. Never rejects; a failure is logged. */
  persist(): Promise<void> {
    const { snapshot } = this;
    if (!snapshot) return this.flush();
    return this.queueWrite(() => serializeDesktopsFile({ ...this.lastRead, ...snapshot() }));
  }
}
