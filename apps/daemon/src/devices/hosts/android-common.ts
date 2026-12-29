/** What every Android device host shares: `local-android.ts` (this machine) and `box/android-host-base.ts` (another one). */

import { posix } from "node:path";

import { deviceKey, deviceProfile, type DeviceProfile, type DeviceSummary } from "@orquester/api";

import { avdName } from "../android/avd-config.ts";
import type { DeviceExecutor } from "../android/executor.ts";
import type { GoldenDeps } from "../android/golden.ts";
import type { EmulatorRecord } from "../android/state.ts";
import { DeviceError } from "../errors.ts";

/** An uploaded file keeps its base name, made safe. */
export function safeFileName(name: string): string {
  return posix.basename(name).replace(/[^A-Za-z0-9._-]/g, "_").replace(/^\.+/, "").slice(0, 120) || "upload";
}

/** The helper APKs of the agent-device package at `pkg`, pre-installed into golden snapshots (its first snapshot then skips the install). */
export async function helperApks(x: DeviceExecutor, pkg: string): Promise<string[]> {
  const apks: string[] = [];
  for (const helper of ["snapshot-helper", "ime-helper"]) {
    const dir = posix.join(pkg, "android", helper, "dist");
    for (const file of await x.list(dir).catch(() => [] as string[])) if (file.endsWith(".apk")) apks.push(posix.join(dir, file));
  }
  return apks;
}

/** A golden boot as the state file records it: no lease holds it. */
export function goldenRecord(record: Parameters<GoldenDeps["track"]>[0], profileId: string): EmulatorRecord {
  return { ...record, profile: profileId, avd: avdName(profileId), leaseId: null, golden: true, startedAt: new Date().toISOString() };
}

/** What the agent reads; the details (paths, emulator output) go to the daemon log. */
export function notPrepared(profile: DeviceProfile): DeviceError {
  return new DeviceError("UNAVAILABLE", `Preparing ${profile.label} for first use failed. Try again; if it keeps failing, ask the owner to check Settings → Devices (the daemon log has the details).`);
}

export function notStarted(profile: DeviceProfile): DeviceError {
  return new DeviceError("UNAVAILABLE", `${profile.label} did not start. Try opening it again; if it keeps failing, ask the owner to check Settings → Devices (the daemon log has the details).`);
}

/** A profile's AVD in the device list. */
export function shutdownDevice(hostId: string, profile: DeviceProfile): DeviceSummary {
  const name = avdName(profile.id);
  return { key: deviceKey(hostId, name), hostId, id: name, platform: "android", name: profile.label, osVersion: profile.os, profile: profile.id, booted: false, leaseId: null };
}

/** A running emulator in the device list. */
export function runningDevice(hostId: string, record: EmulatorRecord): DeviceSummary {
  const profile = deviceProfile(record.profile);
  return {
    key: deviceKey(hostId, record.serial),
    hostId,
    id: record.serial,
    platform: "android",
    name: profile?.label ?? record.avd,
    osVersion: profile?.os ?? "Android",
    profile: record.profile,
    booted: true,
    leaseId: record.leaseId
  };
}
