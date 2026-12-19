/**
 * Secrets — a refusal in words. The daemon's messages never quote a value, so its own message is
 * shown when it sent one; otherwise the code or status says what happened.
 */

import type { SecretsErrorCode } from "@orquester/api";

const BY_CODE: Partial<Record<SecretsErrorCode, string>> = {
  SECRETS_DISABLED: "Turn on Secrets management in Settings → Plugins to change secrets.",
  SECRETS_UNAVAILABLE: "Orquester can't read its secrets file right now, so secrets can't be changed.",
  SECRET_NOT_FOUND: "That secret no longer exists.",
  SECRET_EXISTS: "A secret with that name already exists here.",
  SECRETS_FULL: "There are too many secrets or allowed commands.",
  OWNER_ONLY: "Only the owner can change secrets."
};

function record(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value) ? (value as Record<string, unknown>) : null;
}

export function secretsErrorText(error: unknown, fallback = "Something went wrong."): string {
  const failure = record(error);
  if (!failure) return fallback;
  const server = typeof failure.serverMessage === "string" && failure.serverMessage.trim() ? failure.serverMessage.trim() : null;
  if (server) return server;
  const body = record(failure.body);
  const code = typeof body?.code === "string" ? (body.code as SecretsErrorCode) : null;
  const known = code ? BY_CODE[code] : undefined;
  if (known) return known;
  const status = typeof failure.status === "number" ? failure.status : null;
  if (status === 404) return "This Orquester server doesn't support secrets yet: update it.";
  if (status !== null) return `The daemon refused the request (${status}).`;
  return error instanceof Error && error.message ? error.message : fallback;
}
