/**
 * Field and draft checks of a request body or query, shared by the agent-profile and session-profile routes.
 * Every refusal is 400 `INVALID_REQUEST` naming the field, never its value.
 */

import type { HookDraft, MarkdownDocumentDraft, SecretEntryDraft } from "@orquester/api";
import { profileErrors } from "./errors.ts";

/** A JSON body carrying a skill, a command or an instruction file: room for large markdown. */
export const BODY_LIMIT = 4 * 1024 * 1024;
export const TEXT_MAX = BODY_LIMIT;
export const URL_MAX = 4096;
export const LIST_MAX = 500;

/** Longest name, and the default limit of {@link stringField}. */
export const NAME_MAX = 256;

const invalid = profileErrors.invalid;

export function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function objectBody(body: unknown): Record<string, unknown> {
  if (!isRecord(body)) throw invalid("The request body must be a JSON object.");
  return body;
}

interface StringRule {
  allowEmpty?: boolean;
  max?: number;
  multiline?: boolean;
}

export function stringField(value: unknown, field: string, { allowEmpty, max = NAME_MAX, multiline }: StringRule = {}): string {
  if (typeof value !== "string") throw invalid(`${field} must be a string.`);
  if (!allowEmpty && value.trim() === "") throw invalid(`${field} is required.`);
  if (value.length > max) throw invalid(`${field} is longer than ${max} characters.`);
  // eslint-disable-next-line no-control-regex
  if (!multiline && /[\u0000-\u001f\u007f]/.test(value)) throw invalid(`${field} must not contain control characters.`);
  return value;
}

export function optionalString(value: unknown, field: string, rule: StringRule = {}): string | undefined {
  return value === undefined ? undefined : stringField(value, field, rule);
}

/** The 413 text of a JSON body over its route's `bodyLimit`. */
export function bodyTooLargeText(bodyLimit: number): string {
  return `The request body is larger than ${bodyLimit / 1024 / 1024} MiB.`;
}

export function uploadName(value: unknown): string {
  const name = stringField(value, "name query parameter", { max: NAME_MAX });
  if (/[\\/]/.test(name) || name === "." || name === "..") {
    throw invalid("name must be a file name, not a path.");
  }
  return name;
}

/**
 * `{key, value}` (set or replace) or `{key, keep: true}` (unchanged); an
 * absent key is removed. Messages name the key and the index,
 * NEVER the value.
 */
export function parseSecretEntries(raw: unknown, field: string): SecretEntryDraft[] {
  if (!Array.isArray(raw)) throw invalid(`${field} must be an array of {key, value} or {key, keep: true}.`);
  if (raw.length > LIST_MAX) throw invalid(`${field} has more than ${LIST_MAX} entries.`);
  const seen = new Set<string>();
  return raw.map((entry, index): SecretEntryDraft => {
    const at = `${field}[${index}]`;
    if (!isRecord(entry)) throw invalid(`${at} must be {key, value} or {key, keep: true}.`);
    const key = stringField(entry.key, `${at}.key`);
    if (seen.has(key)) throw invalid(`${field} names the key "${key}" twice.`);
    seen.add(key);
    const hasValue = entry.value !== undefined;
    const keep = entry.keep;
    if (hasValue && keep !== undefined) throw invalid(`${at} must carry either value or keep, not both.`);
    if (hasValue) {
      if (typeof entry.value !== "string") throw invalid(`${at}.value must be a string.`);
      if (entry.value.length > URL_MAX * 4) throw invalid(`${at}.value is too long.`);
      return { key, value: entry.value };
    }
    if (keep !== true) throw invalid(`${at} must carry a value or keep: true.`);
    return { key, keep: true };
  });
}

export function parseDocumentDraft(raw: unknown, field: string): MarkdownDocumentDraft {
  if (!isRecord(raw)) throw invalid(`${field} must be an object.`);
  const name = stringField(raw.name, `${field}.name`);
  const frontmatter = raw.frontmatter === undefined ? {} : raw.frontmatter;
  if (!isRecord(frontmatter)) throw invalid(`${field}.frontmatter must be an object.`);
  const body = stringField(raw.body, `${field}.body`, { allowEmpty: true, max: TEXT_MAX, multiline: true });
  return { name, frontmatter: { ...frontmatter }, body };
}

export function parseHookDraft(raw: unknown, field: string): HookDraft {
  if (!isRecord(raw)) throw invalid(`${field} must be an object.`);
  const draft: HookDraft = {
    event: stringField(raw.event, `${field}.event`),
    command: stringField(raw.command, `${field}.command`, { max: TEXT_MAX, multiline: true })
  };
  const matcher = optionalString(raw.matcher, `${field}.matcher`, { allowEmpty: true, max: URL_MAX });
  if (matcher !== undefined) draft.matcher = matcher;
  if (raw.timeoutSec !== undefined) {
    if (typeof raw.timeoutSec !== "number" || !Number.isFinite(raw.timeoutSec) || raw.timeoutSec <= 0) {
      throw invalid(`${field}.timeoutSec must be a positive number of seconds.`);
    }
    draft.timeoutSec = raw.timeoutSec;
  }
  return draft;
}
