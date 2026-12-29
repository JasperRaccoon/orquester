/**
 * The iPhone Duo's hinge in the Device panel: what the 3D view needs to show and fold it, and the
 * toolbar's fold controls. A simulator that reports its hinge is folded itself (serve-sim's hinge
 * commands: input like a touch). Any other keeps its hinge, and folding moves the 3D model alone.
 */

import React from "react";

import type { DeviceStreamHandle } from "./stream";
import type { DuoCommand } from "./stream/duoControl";
import type { DuoPose } from "./stream/types";
import type { ToolbarFold } from "./DeviceToolbar";
import type { DeviceDuoBinding } from "./three/DeviceDuoViewport";
import { duoPose, duoView } from "./three/duoControl";

const FOLDS: readonly DuoPose[] = ["closed", "book", "open"];
const FOLDS_AND_STANDS: readonly DuoPose[] = [...FOLDS, "laptop", "tent"];
const FOLD_ANGLE: Partial<Record<DuoPose, number>> = { closed: 0, book: 90, open: 180 };

export interface DuoFold {
  binding: DeviceDuoBinding;
  toolbar: ToolbarFold;
}

export function useDuoFold(options: {
  stream: Pick<DeviceStreamHandle, "screenConfig" | "inputReady" | "duoControl" | "controlDuo">;
  /** The 3D view is what shows. */
  in3d: boolean;
  /** Input reached the device (the user takes control). */
  onInput: () => void;
  onTouch: (phase: "begin" | "move" | "end", x: number, y: number) => void;
  /** The device took a fold the toolbar asked for. */
  onFolded: (pose: DuoPose) => void;
  notReady: string;
}): DuoFold {
  const { stream, in3d } = options;
  const { screenConfig, duoControl, controlDuo } = stream;
  const reported = screenConfig?.supportsHingeAngle === true;
  const [modelAngle, setModelAngle] = React.useState<number | null>(null);
  const latest = React.useRef(options);
  latest.current = options;

  const onCommand = React.useCallback(
    (command: DuoCommand) => {
      if (command.control === "angle" && !reported) {
        setModelAngle(command.value);
        return;
      }
      latest.current.onInput();
      controlDuo(command);
    },
    [reported, controlDuo]
  );
  const asked = React.useRef<DuoPose | null>(null);
  React.useEffect(() => {
    if (duoControl.requested || !asked.current) return;
    // A connection that ends forgets its commands without an error.
    if (!duoControl.error && latest.current.stream.inputReady) latest.current.onFolded(asked.current);
    asked.current = null;
  }, [duoControl]);
  const onRawTouch = React.useCallback<DeviceDuoBinding["onRawTouch"]>((phase, x, y) => latest.current.onTouch(phase, x, y), []);
  const binding = React.useMemo<DeviceDuoBinding>(
    () => ({ modelAngle, control: duoControl, onRawTouch, onCommand }),
    [modelAngle, duoControl, onRawTouch, onCommand]
  );

  const pose = screenConfig ? duoPose(duoView(screenConfig, modelAngle).screen, duoControl.requested) : null;
  const toolbar: ToolbarFold = {
    poses: reported ? FOLDS_AND_STANDS : FOLDS,
    pose,
    modelOnly: !reported,
    enabled: reported ? stream.inputReady : in3d,
    reason: reported ? options.notReady : "This simulator doesn't report its hinge: only the 3D model folds",
    error: duoControl.error,
    onChange: (next) => {
      const angle = FOLD_ANGLE[next];
      // A stand also tilts the phone: only a pose takes it back upright.
      const standing = pose === "laptop" || pose === "tent";
      if (reported) asked.current = next;
      onCommand(angle === undefined || standing ? { control: "pose", value: next } : { control: "angle", value: angle });
    }
  };
  return { binding, toolbar };
}
