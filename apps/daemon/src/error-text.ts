import { headChars } from "@orquester/api/agent-chat";

/** What a caught value says: an error's message, anything else as a string. */
export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** A string from outside quoted in a message, bounded. */
export function excerpt(value: string, max = 120): string {
  return value.length > max ? `${headChars(value, max)}…` : value;
}
