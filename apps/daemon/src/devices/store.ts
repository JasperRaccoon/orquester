/**
 * The device service's tolerant stores ({@link TolerantJsonStore}): records, fields and top-level
 * keys this build cannot use are kept verbatim and written back.
 *
 * {@link DeviceSettingsStore}: `devices.json`. {@link DeviceLeaseStore}: `device-leases.json`, the
 * durable record of every live lease (the service rebuilds its view from it after a restart).
 * {@link DevicePoolStore}: `device-pool.json`, the pool's rentals, learned capacity, drains
 * and cache warms.
 */

import {
  createDefaultDeviceLeasesFile,
  createDefaultDevicePoolStateFile,
  createDefaultDevicesSettingsFile,
  mergeDevicesSettings,
  parseDeviceLeasesFile,
  parseDevicePoolStateFile,
  parseDevicesSettingsFile,
  serializeDeviceLeasesFile,
  serializeDevicePoolStateFile,
  serializeDevicesSettingsFile,
  type DevicePoolState,
  type DevicesSettings,
  type DevicesSettingsPatch,
  type StoredDeviceLease
} from "@orquester/config";

import { SavedState, TolerantJsonStore } from "../tolerant-json-store.ts";

type Logger = Pick<Console, "warn" | "error">;

/** `devices.json`: Settings → Devices. */
export class DeviceSettingsStore extends TolerantJsonStore {
  private readonly state = new SavedState(createDefaultDevicesSettingsFile());

  constructor(options: { file: string; logger?: Logger }) {
    super(options.file, options.logger ?? console, "device settings");
  }

  /** Read the file; never throws. The settings are the defaults when it is missing or unusable. */
  async load(): Promise<DevicesSettings> {
    await this.read(
      (value) => this.state.reset(parseDevicesSettingsFile(value)),
      () => this.state.reset(createDefaultDevicesSettingsFile())
    );
    return this.settings();
  }

  settings(): DevicesSettings {
    return this.state.current.settings;
  }

  /**
   * Apply a validated patch and persist it. Throws when the store is read-only (the owner's file was
   * unreadable) or the write failed: a change that cannot be saved is refused rather than lost at the
   * next restart.
   */
  async update(patch: DevicesSettingsPatch): Promise<DevicesSettings> {
    if (this.readOnlyReason !== null) throw new Error(`Device settings cannot be saved: ${this.readOnlyReason}.`);
    // A machine the patch names (set or forgotten) is no longer one of the entries kept verbatim.
    const dropped = this.state.current.droppedVphoneHosts;
    const named = patch.research?.vphoneHosts;
    const keep = dropped && named ? Object.fromEntries(Object.entries(dropped).filter(([key]) => !Object.hasOwn(named, key))) : dropped;
    const { droppedVphoneHosts: _previous, ...file } = this.state.current;
    this.state.current = { ...file, settings: mergeDevicesSettings(this.state.current.settings, patch), ...(keep && Object.keys(keep).length > 0 ? { droppedVphoneHosts: keep } : {}) };
    try {
      await this.saveChange(this.state, serializeDevicesSettingsFile);
    } catch (error) {
      throw new Error(`Device settings cannot be saved: ${error instanceof Error ? error.message : String(error)}.`);
    }
    return this.settings();
  }
}

/** `device-leases.json`: the live leases. */
export class DeviceLeaseStore extends TolerantJsonStore {
  private rejected: unknown[] = [];
  private extra: Record<string, unknown> = {};
  private snapshot: (() => readonly StoredDeviceLease[]) | null = null;

  constructor(options: { file: string; logger?: Logger }) {
    super(options.file, options.logger ?? console, "device leases");
  }

  /** Read the file; never throws. The leases returned are the usable ones. */
  async load(): Promise<StoredDeviceLease[]> {
    let leases: StoredDeviceLease[] = [];
    await this.read(
      (value) => {
        const file = parseDeviceLeasesFile(value);
        leases = file.leases;
        this.rejected = file.rejected;
        this.extra = file.extra;
        if (file.rejected.length > 0) {
          this.logger.warn(`device-leases.json: ${file.rejected.length} lease record(s) this build cannot read are kept in the file untouched.`);
        }
      },
      () => {
        leases = [];
        const empty = createDefaultDeviceLeasesFile();
        this.rejected = empty.rejected;
        this.extra = empty.extra;
      }
    );
    return leases;
  }

  /** The leases every write serializes (set once by the service). */
  setSnapshot(snapshot: () => readonly StoredDeviceLease[]): void {
    this.snapshot = snapshot;
  }

  /** Queue a write of the current snapshot (none before `setSnapshot`). Never rejects; a failure is logged. */
  persist(): Promise<void> {
    const snapshot = this.snapshot;
    if (!snapshot) return this.flush();
    return this.queueWrite(() => serializeDeviceLeasesFile({ version: 1, leases: [...snapshot()], rejected: this.rejected, extra: this.extra }));
  }
}

/**
 * `device-pool.json`: the pool's own record (rentals, learned capacity, drains, cache warms).
 * `file: null` keeps it in memory only (a service built without one).
 */
export class DevicePoolStore extends TolerantJsonStore {
  private file_ = createDefaultDevicePoolStateFile();
  private readonly memoryOnly: boolean;

  constructor(options: { file: string | null; logger?: Logger }) {
    super(options.file ?? "device-pool.json", options.logger ?? console, "device pool records");
    this.memoryOnly = options.file === null;
  }

  /** Read the file; never throws. The state is empty when it is missing or unusable. */
  async load(): Promise<DevicePoolState> {
    if (this.memoryOnly) {
      return this.state();
    }
    await this.read(
      (value) => {
        this.file_ = parseDevicePoolStateFile(value);
      },
      () => {
        this.file_ = createDefaultDevicePoolStateFile();
      }
    );
    return this.state();
  }

  /** The live state: change it in place, then {@link persist}. */
  state(): DevicePoolState {
    return this.file_.state;
  }

  /** Queue a write of the current state. Never rejects. */
  persist(): Promise<void> {
    if (this.memoryOnly) return this.flush();
    return this.queueWrite(() => serializeDevicePoolStateFile(this.file_));
  }
}
