/**
 * Field checks of a request body or query, shared by the agent-profile and session-profile routes.
 * Every refusal is 400 `INVALID_REQUEST` naming the field, never its value.
 */

import { profileErrors } from "./errors.ts";

/** Longest name, and the default limit of {@link stringField}. */
export const NAME_MAX = 256;

export function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function objectBody(body: unknown): Record<string, unknown> {
  if (!isRecord(body)) throw profileErrors.invalid("The request body must be a JSON object.");
  return body;
}

interface StringRule {
  allowEmpty?: boolean;
  max?: number;
  multiline?: boolean;
}

export function stringField(value: unknown, field: string, { allowEmpty, max = NAME_MAX, multiline }: StringRule = {}): string {
  if (typeof value !== "string") throw profileErrors.invalid(`${field} must be a string.`);
  if (!allowEmpty && value.trim() === "") throw profileErrors.invalid(`${field} is required.`);
  if (value.length > max) throw profileErrors.invalid(`${field} is longer than ${max} characters.`);
  // eslint-disable-next-line no-control-regex
  if (!multiline && /[\u0000-\u001f\u007f]/.test(value)) throw profileErrors.invalid(`${field} must not contain control characters.`);
  return value;
}

export function optionalString(value: unknown, field: string, rule: StringRule = {}): string | undefined {
  return value === undefined ? undefined : stringField(value, field, rule);
}
