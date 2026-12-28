import { classifyConnectionError } from "../connection/failure";

/**
 * What to say of a failed boxes request: the daemon's own text (`ApiError.serverMessage`), else that it
 * answered an error or could not be reached, else the error's own text, else `fallback`.
 */
export function boxesErrorText(err: unknown, fallback = "The request failed."): string {
  const server = (err as { serverMessage?: unknown } | null)?.serverMessage;
  if (typeof server === "string" && server) return server;
  const { kind, status } = classifyConnectionError(err);
  if (status !== undefined) return `Orquester answered ${status}.`;
  if (kind === "unreachable" || kind === "refused" || kind === "dns") return "Could not reach Orquester.";
  return err instanceof Error && err.message ? err.message : fallback;
}
