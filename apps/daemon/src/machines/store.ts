/**
 * `machines.json` (`machinesStorePath`): the owner's policy per machine, read through
 * `parseMachinesFile` and written through `serializeMachinesFile` (`@orquester/config` machines.ts).
 *
 * {@link TolerantJsonStore} reads and writes it: while the store is read-only, changes are refused
 * rather than written over the owner's data. Records this build cannot read, and unknown keys, are
 * written back verbatim.
 */

import { createDefaultMachinesFile, parseMachinesFile, serializeMachinesFile, type StoredMachine } from "@orquester/config";

import { SavedState, TolerantJsonStore } from "../tolerant-json-store.ts";

/** A change that is not in `machines.json`: refused while the store is read-only, or its write failed. */
export class MachineStoreError extends Error {
  constructor(
    readonly readOnly: boolean,
    message: string
  ) {
    super(message);
  }
}

export class MachinePolicyStore extends TolerantJsonStore {
  private readonly state = new SavedState(createDefaultMachinesFile());

  constructor(options: { path: string; logger?: Pick<Console, "warn" | "error"> }) {
    super(options.path, options.logger ?? console, "machine settings");
    // Until `load` ran nothing may be written over the file.
    this.readOnlyReason = "machines.json has not been read yet";
  }

  /** Read the file; never throws. */
  async load(): Promise<void> {
    await this.read(
      (value) => this.state.reset(parseMachinesFile(value)),
      () => this.state.reset(createDefaultMachinesFile())
    );
  }

  /** Every readable record, by machine id (a copy). */
  all(): Record<string, StoredMachine> {
    return structuredClone(this.state.current.machines);
  }

  /**
   * Apply `mutate` to a copy of the records and persist the result. Throws {@link MachineStoreError}
   * while read-only (nothing changes then) and when the write failed (the change is taken back, unless
   * a later one stands on it). `mutate` may delete, add or move records; returning false skips the write.
   */
  async update(mutate: (machines: Record<string, StoredMachine>) => boolean | void): Promise<void> {
    if (this.readOnlyReason !== null) {
      throw new MachineStoreError(true, `Machine settings can't be saved: ${this.readOnlyReason}. Fix or remove the file and restart Orquester.`);
    }
    const machines = structuredClone(this.state.current.machines);
    if (mutate(machines) === false) return;
    // A record now readable under an id replaces the unreadable one kept there.
    const rejected = Object.fromEntries(Object.entries(this.state.current.rejected).filter(([id]) => !Object.hasOwn(machines, id)));
    this.state.current = { ...this.state.current, machines, rejected };
    try {
      await this.saveChange(this.state, serializeMachinesFile);
    } catch (error) {
      throw new MachineStoreError(false, `Machine settings can't be saved: ${error instanceof Error ? error.message : String(error)}.`);
    }
  }
}
