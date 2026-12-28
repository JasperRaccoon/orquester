// Adapted from T3 Code (MIT, Copyright 2026 T3 Tools Inc.): apps/web/src/components/device/DeviceDuoViewport.tsx
import { useEffect, useMemo, useRef } from "react";
import { flushSync } from "react-dom";
import type { DuoCommand, DuoControlState } from "../stream/duoControl.ts";
import type { DuoViewer } from "./duoViewer.ts";
import type { createPhoneInteraction } from "./phoneInteraction.ts";
import { createDuoPinch, duoDeviceOrientation, duoView } from "./duoControl.ts";
import type { DeviceScreenSize } from "./types.ts";
import { mountDeviceViewer, type DeviceViewerFailure } from "./mountDeviceViewer.ts";
import { DeviceCanvas, type DeviceViewerBindings } from "./DeviceCanvas.tsx";

const loadDuoViewer = () =>
  Promise.all([import("./duoViewer.ts"), import("../models/registry.ts")]);

/** An iPhone Duo's hinge: the simulator's, or the 3D model's own when the stream reports none. */
export interface DeviceDuoBinding {
  /** Where the 3D model is folded, 0..180; read only for a screen without `supportsHingeAngle`. */
  readonly modelAngle: number | null;
  /** The hinge command under way, or refused. */
  readonly control: DuoControlState;
  /** Touch in the lit display's raw framebuffer coordinates (0..1). */
  readonly onRawTouch: (phase: "begin" | "move" | "end", x: number, y: number) => void;
  readonly onCommand: (command: DuoCommand) => void;
}

export function DeviceDuoViewport(props: {
  readonly source: HTMLCanvasElement;
  readonly screen: DeviceScreenSize | null;
  readonly duo: DeviceDuoBinding;
  readonly onUnavailable: (failure: DeviceViewerFailure) => void;
  readonly bindings: DeviceViewerBindings;
}) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const viewerRef = useRef<DuoViewer | null>(null);
  const interactionRef = useRef<ReturnType<typeof createPhoneInteraction> | null>(null);
  const pinchRef = useRef<ReturnType<typeof createDuoPinch> | null>(null);
  const rejectRef = useRef<(() => void) | null>(null);
  const { source, screen, duo } = props;
  const { modelAngle, control } = duo;
  const view = useMemo(() => (screen ? duoView(screen, modelAngle) : null), [screen, modelAngle]);
  const hingePreview = control.requested?.control === "angle" ? control.requested.value : null;
  const latest = useRef({ ...props, view, hingePreview });
  latest.current = { ...props, view, hingePreview };

  const drawFrame = () => {
    const { view, source } = latest.current;
    if (view) viewerRef.current?.frameUpdated(view.panel, source);
  };

  useEffect(() => {
    interactionRef.current?.end();
    viewerRef.current?.setScreen(view?.screen ?? null);
    // A still picture sends no new frame, and a changed screen takes no touch before one is drawn.
    drawFrame();
  }, [view]);

  useEffect(() => {
    if (!pinchRef.current?.active) viewerRef.current?.setHingePreview(hingePreview);
  }, [hingePreview]);

  useEffect(() => {
    if (control.error) rejectRef.current?.();
  }, [control]);

  // The 3D viewer lives as long as its canvas and source; later prop changes are pushed above.
  useEffect(() => {
    const canvas = canvasRef.current;
    const host = canvas?.parentElement;
    if (!canvas || !host) return;
    const { bindings } = latest.current;
    const command = (next: DuoCommand) => latest.current.duo.onCommand(next);
    return mountDeviceViewer(canvas, host, {
      load: () =>
        loadDuoViewer().then(
          ([{ createDuoViewer }, registry]) =>
            () =>
              createDuoViewer({
                canvas,
                onUnavailable: () => latest.current.onUnavailable("render-failed"),
                onPanelRequested: (panel) =>
                  command({ control: "physical", value: panel === 1 ? "facedown" : "faceup" }),
                onOrientationRequested: (value) => {
                  const { view } = latest.current;
                  command({
                    control: "orientation",
                    value: view ? duoDeviceOrientation(view, value) : value,
                  });
                },
                onModelError: (cause) => console.warn("Device 3D asset could not load", cause),
                model: registry.deviceModelSource("iphone-duo"),
              }),
        ),
      touch: (phase, point) => latest.current.duo.onRawTouch(phase, point.x, point.y),
      viewerRef,
      interactionRef,
      onInputCancel: bindings.onInputCancel,
      onResetReady: bindings.onResetReady,
      onProjectReady: bindings.onProjectReady,
      onFrameListener: bindings.onFrameListener,
      onUnavailable: (failure) => latest.current.onUnavailable(failure),
      cancelInput: (viewer) => viewer.cancelInput(),
      ready: ({ viewer, cancelTrackpad }) => {
        rejectRef.current = () => {
          cancelTrackpad();
          viewer.rejectOrientation();
        };
        viewer.setScreen(latest.current.view?.screen ?? null);
        viewer.setHingePreview(latest.current.hingePreview);
        const pinch = createDuoPinch({
          angle: () => {
            const { hingePreview, view } = latest.current;
            return hingePreview ?? view?.screen.hingeAngle ?? (view?.screen.screenId === 1 ? 0 : 180);
          },
          contains: (x, y) => !!latest.current.view && viewer.beginHinge(x, y),
          change: (angle) => {
            viewer.setHingePreview(angle ?? latest.current.hingePreview, true);
            // Rendered at once: the gesture's end reads the angle asked for, and Safari ends it right away.
            if (angle !== null) flushSync(() => command({ control: "angle", value: angle }));
          },
        });
        pinchRef.current = pinch;
        return {
          frame: drawFrame,
          pinch: {
            begin(x, y) {
              interactionRef.current?.end();
              return pinch.begin(x, y);
            },
            move: pinch.move,
            end: pinch.end,
          },
          dispose: () => {
            pinchRef.current = null;
            rejectRef.current = null;
          },
        };
      },
    });
  }, [source]);

  return (
    <DeviceCanvas
      canvasRef={canvasRef}
      interactionRef={interactionRef}
      label="Interactive 3D iPhone Duo. Drag the screen to interact. Drag outside it or swipe with two fingers to turn. Pinch over the device to open or close its hinge."
    />
  );
}
