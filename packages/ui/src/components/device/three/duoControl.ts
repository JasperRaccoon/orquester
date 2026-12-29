// Adapted from T3 Code (MIT, Copyright 2026 T3 Tools Inc.): packages/client-runtime/src/device/duoControl.ts
import type { DuoCommand } from "../stream/duoControl.ts";
import type { DuoPose } from "../stream/types.ts";
import type { DeviceOrientation, DeviceScreenSize } from "./types.ts";

/** The Duo's displays by the simulator's own numbers: 1 is the cover, 3 the inner one. */
export type DuoPanelId = 1 | 3;

const PANEL_ASPECT: Record<DuoPanelId, number> = { 1: 1398 / 2034, 3: 2007 / 2853 };

/** The display on the stream: the one the simulator names, else the one the picture fits. */
function duoPanel(device: DeviceScreenSize): DuoPanelId {
  if (device.screenId === 1 || device.screenId === 3) return device.screenId;
  const aspect = Math.min(device.width, device.height) / Math.max(device.width, device.height);
  return Math.abs(aspect - PANEL_ASPECT[1]) < Math.abs(aspect - PANEL_ASPECT[3]) ? 1 : 3;
}

/** The inner display is mounted a quarter turn from the cover: the same held phone, read on each. */
const COVER_ORIENTATION: Record<DeviceOrientation, DeviceOrientation> = {
  landscape_left: "portrait",
  portrait: "landscape_right",
  landscape_right: "portrait_upside_down",
  portrait_upside_down: "landscape_left",
};
const INNER_ORIENTATION = Object.fromEntries(
  Object.entries(COVER_ORIENTATION).map(([inner, cover]) => [cover, inner]),
) as Record<DeviceOrientation, DeviceOrientation>;

export interface DuoView {
  /** What the 3D phone does: `screenId` is the display it turns to the front. */
  readonly screen: DeviceScreenSize;
  /** The display that has the stream's picture. */
  readonly panel: DuoPanelId;
}

/**
 * The 3D phone for what the simulator reports. One that reports its hinge is shown as it is. For any
 * other, `modelAngle` folds the 3D model alone: the picture stays on the display it comes from, and
 * a model closed over the inner display shows its dark cover.
 */
export function duoView(device: DeviceScreenSize, modelAngle: number | null): DuoView {
  const panel = duoPanel(device);
  if (device.supportsHingeAngle) return { panel, screen: { ...device, screenId: panel } };
  const hingeAngle = modelAngle ?? (panel === 1 ? 0 : 180);
  if (panel === 3 && hingeAngle === 0)
    return {
      panel,
      screen: {
        ...device,
        screenId: 1,
        hingeAngle,
        orientation: COVER_ORIENTATION[device.orientation],
      },
    };
  return { panel, screen: { ...device, screenId: panel, hingeAngle } };
}

/** An orientation asked for on the front display, as the simulator's display calls it. */
export function duoDeviceOrientation(view: DuoView, front: DeviceOrientation): DeviceOrientation {
  return view.panel === 3 && view.screen.screenId === 1 ? INNER_ORIENTATION[front] : front;
}

/** The pose the fold controls show: the one asked for until the device confirms it, else the device's. */
export function duoPose(screen: DeviceScreenSize, requested: DuoCommand | null): DuoPose {
  if (requested?.control === "pose") return requested.value;
  if (requested?.control !== "angle" && (screen.hingePose === "laptop" || screen.hingePose === "tent"))
    return screen.hingePose;
  const angle =
    requested?.control === "angle"
      ? requested.value
      : (screen.hingeAngle ?? (screen.screenId === 1 ? 0 : 180));
  return angle === 0 ? "closed" : angle === 180 ? "open" : "book";
}

/**
 * A fold across the closed position hands off in steps, and the outgoing display first reports
 * the incoming one's orientation, so an unsettled screen's orientation does not say how the
 * phone is held. Stands such as Tent can also rest unsettled on the cover.
 */
export function duoScreenSettled(screen: Pick<DeviceScreenSize, "screenId" | "hingeAngle">) {
  const angle = screen.hingeAngle ?? (screen.screenId === 1 ? 0 : 180);
  return (screen.screenId === 1) === (angle === 0);
}

export function createDuoPinch(options: {
  angle: () => number;
  contains: (x: number, y: number) => boolean;
  change: (angle: number | null) => void;
}) {
  let angle: number | null = null;
  return {
    begin(x: number, y: number) {
      if (!options.contains(x, y)) return false;
      angle = Math.max(0, Math.min(180, options.angle()));
      return true;
    },
    move(logScale: number) {
      if (angle === null || !Number.isFinite(logScale)) return;
      const next = Math.max(0, Math.min(180, angle + logScale * 120));
      if (next === angle) return;
      angle = next;
      options.change(next);
    },
    end() {
      if (angle === null) return;
      angle = null;
      options.change(null);
    },
    get active() {
      return angle !== null;
    },
  };
}
