/**
 * A desktop capture as the image an agent gets: the raw pixels from
 * `DesktopAutomation.capture()` are converted to RGB (`./pixels.ts`; their buffer is transferred
 * to the worker, so the capture's `pixels` is empty afterwards), scaled down (area average) so its
 * long edge is at most `maxSize`, then sent as PNG when its base64 fits the MCP image cap
 * ({@link DEVICE_SCREENSHOT_MAX_BASE64_CHARS}), else as a JPEG halved until it does. The work runs
 * in the daemon's image workers (`devices/image-pool.ts`), never on the event loop.
 *
 * A point (px, py) of the image is display (capture.origin.x + px * scale, capture.origin.y + py * scale).
 *
 * It rejects with `ImagePoolBusyError` when the workers' queue is full, and with a `RangeError`
 * for a `maxSize` that is not a positive integer (the routes validate 320–3840 first).
 */

import { DESKTOP_SCREENSHOT_DEFAULT_MAX } from "@orquester/api";

import { deviceImages } from "../../devices/image-pool.ts";
import { DEVICE_SCREENSHOT_MAX_BASE64_CHARS, type FittedScreenshot } from "../../devices/screenshot-image.ts";
import type { DesktopCapture } from "./types.ts";

export interface EncodedDesktopScreenshot {
  mimeType: FittedScreenshot["mimeType"];
  data: Buffer;
  /** The image's size. */
  width: number;
  height: number;
  /** Display pixels per image pixel (≥ 1): the capture's width over the image's. */
  scale: number;
}

export async function encodeDesktopScreenshot(
  capture: Pick<DesktopCapture, "width" | "height" | "pixels" | "format">,
  maxSize: number = DESKTOP_SCREENSHOT_DEFAULT_MAX
): Promise<EncodedDesktopScreenshot> {
  if (!Number.isInteger(maxSize) || maxSize < 1) throw new RangeError(`maxSize must be a positive integer, not ${maxSize}`);
  const fitted = await deviceImages.fitPixels(capture, maxSize, DEVICE_SCREENSHOT_MAX_BASE64_CHARS);
  return { ...fitted, scale: capture.width / fitted.width };
}
