// Adapted from T3 Code (MIT, Copyright 2026 T3 Tools Inc.): packages/client-runtime/src/device/stream.ts
// (the screen description shared by the viewers; the stream itself lives in ../stream).
import type { WebGLRenderer } from "three";

export type { DevicePlatform } from "@orquester/api";
export type { DeviceOrientation, DeviceScreenConfig as DeviceScreenSize } from "../stream/types.ts";

/** The part of three's `WebGLRenderer` the viewers use; tests substitute a recorder. */
export type DeviceRenderer = Pick<
  WebGLRenderer,
  "outputColorSpace" | "setDrawingBufferSize" | "render" | "dispose" | "forceContextLoss"
>;
