// How the tolerant stores of this package read a list: record by record, so one record another build
// wrote costs that record and never the file.

import { z } from "zod";

/**
 * The records of `list` that read (`good`) and the entries that do not, exactly as found (`bad`), both
 * in file order. A record that repeats an earlier good one under any of `keysOf` is `bad` too. Anything
 * but a list has no records.
 */
export function readRecords<T>(
  list: unknown,
  schema: z.ZodType<T, z.ZodTypeDef, unknown>,
  ...keysOf: Array<(record: T) => string>
): { good: T[]; bad: unknown[] } {
  const good: T[] = [];
  const bad: unknown[] = [];
  const seen = keysOf.map((keyOf) => ({ keyOf, keys: new Set<string>() }));
  for (const entry of Array.isArray(list) ? list : []) {
    const parsed = schema.safeParse(entry);
    if (parsed.success && !seen.some(({ keyOf, keys }) => keys.has(keyOf(parsed.data)))) {
      for (const { keyOf, keys } of seen) keys.add(keyOf(parsed.data));
      good.push(parsed.data);
    } else {
      bad.push(entry);
    }
  }
  return { good, bad };
}

/**
 * A version-1 store whose list `key` is read by {@link readRecords}: the entries it could not use go to
 * `rejected`, and every other top-level key to `extra`, both exactly as found. The OUTER shape throws, a
 * `version` other than 1 included.
 */
export function readRecordStore<T>(
  raw: unknown,
  what: string,
  key: string,
  schema: z.ZodType<T, z.ZodTypeDef, unknown>,
  ...keysOf: Array<(record: T) => string>
): { records: T[]; rejected: unknown[]; extra: Record<string, unknown> } {
  const outer = z.object({ version: z.literal(1).default(1), [key]: z.array(z.unknown()).default([]) }).safeParse(raw);
  if (!outer.success) {
    throw new Error(`Not a version-1 ${what} file (${firstProblem(outer.error)})`);
  }
  const { good: records, bad: rejected } = readRecords(outer.data[key], schema, ...keysOf);
  // `fromEntries`, not assignment: a key such as `__proto__` stays an own key.
  const extra = Object.fromEntries(Object.entries(raw as Record<string, unknown>).filter(([name]) => name !== "version" && name !== key));
  return { records, rejected, extra };
}

/** `<where>: <message>` of the first issue; an issue with no path is about "the file". */
export function firstProblem(error: z.ZodError): string {
  const issue = error.issues[0];
  return `${issue?.path.join(".") || "the file"}: ${issue?.message ?? "invalid"}`;
}
