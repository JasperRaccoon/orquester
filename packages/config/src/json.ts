/** Whether `value` is a plain JSON object: not `null`, not an array. */
export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** `value` when it is a plain JSON object, else `null`. */
export const asRecord = (value: unknown): Record<string, unknown> | null => (isRecord(value) ? value : null);

/** `value` when it is a plain JSON object, else `undefined`. */
export const recordOrUndefined = (value: unknown): Record<string, unknown> | undefined => (isRecord(value) ? value : undefined);
