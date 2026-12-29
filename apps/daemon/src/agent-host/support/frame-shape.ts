/**
 * Provider frames as the adapters may read them. A provider's CLI changes on
 * its own schedule, so a declared type is a hope: a field of another type is
 * read as a missing one, and never reaches a row, a key or a string method.
 */

import { isRecord } from "@orquester/config/json";

/**
 * What a field must hold to be read. `string`, `number`, `boolean`, `[S]` (a
 * list; an item of another shape is left out) and `{ … }` (a record; a field
 * it does not name is not checked) leave a field of another type out.
 * `string?` and `number?` are declared `| null`, and `null` stands for a
 * missing one. `text` and `count` are read as they come: "" and 0 when missing.
 */
export type FrameShape =
  | "string"
  | "number"
  | "boolean"
  | "string?"
  | "number?"
  | "text"
  | "count"
  | readonly [FrameShape]
  | { readonly [field: string]: FrameShape };

/** The frame each checked copy was made from. */
const received = new WeakMap<object, unknown>();

/** `value` as `shape` reads it: the value itself when nothing in it is off, else a copy; `undefined` for another type. */
export function shaped(value: unknown, shape: FrameShape): unknown {
  if (typeof shape === "string") {
    return shapedScalar(value, shape);
  }
  if (isList(shape)) {
    if (!Array.isArray(value)) {
      return undefined;
    }
    const items = value.map((item) => shaped(item, shape[0])).filter((item) => item !== undefined);
    return items.length === value.length && items.every((item, index) => item === value[index]) ? value : items;
  }
  if (!isRecord(value)) {
    return undefined;
  }
  let copy: Record<string, unknown> | undefined;
  for (const [field, inner] of Object.entries(shape)) {
    const read = shaped(value[field], inner);
    if (read === value[field]) {
      continue;
    }
    copy ??= { ...value };
    if (read === undefined) {
      delete copy[field];
    } else {
      copy[field] = read;
    }
  }
  if (copy === undefined) {
    return value;
  }
  received.set(copy, value);
  return copy;
}

function shapedScalar(value: unknown, shape: Extract<FrameShape, string>): unknown {
  switch (shape) {
    case "string?":
    case "number?":
      return typeof value === shape.slice(0, -1) ? value : null;
    case "text":
      return typeof value === "string" ? value : "";
    case "count":
      return typeof value === "number" ? value : 0;
    default:
      return typeof value === shape ? value : undefined;
  }
}

/** A whole frame as `shape` reads it: a record always, an empty one for a frame that is none. */
export function shapedFrame(frame: unknown, shape: FrameShape): Record<string, unknown> {
  if (isRecord(frame)) {
    return shaped(frame, shape) as Record<string, unknown>;
  }
  const empty = shaped({}, shape) as Record<string, unknown>;
  received.set(empty, frame);
  return empty;
}

/** The frame as the provider sent it, for the forensic `raw` and `detail` of a row. */
export function asReceived(frame: unknown): unknown {
  return typeof frame === "object" && frame !== null && received.has(frame) ? received.get(frame) : frame;
}

function isList(shape: FrameShape): shape is readonly [FrameShape] {
  return Array.isArray(shape);
}
