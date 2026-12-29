import { headChars } from "@orquester/api/agent-chat";

/** What a caught value says: an error's message, anything else as a string. */
export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** A TOML parser's complaint without the line it quotes, which can hold a secret (an MCP server's env value). */
export function tomlErrorText(error: unknown): string {
  const at = /\((\d+), (\d+)\)/.exec(errorText(error));
  return at === null ? "Not valid TOML." : `Not valid TOML (line ${at[1]}, column ${at[2]}).`;
}

/** A string from outside quoted in a message, bounded. */
export function excerpt(value: string, max = 120): string {
  return value.length > max ? `${headChars(value, max)}…` : value;
}
