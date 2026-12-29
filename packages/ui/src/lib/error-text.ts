import { UnexpectedResponseError, classifyConnectionError } from "./connection/failure";

const nonBlank = (text: unknown): string | null => (typeof text === "string" && text.trim() ? text.trim() : null);

/**
 * What to say of a failed request: the daemon's own reason (`ApiError.serverMessage`), else that it
 * answered an error or could not be reached, else the error's own text, else `fallback`. An
 * `ApiError` is told by its fields, so stores import this without the client.
 */
export function errorText(error: unknown, fallback = "The request failed."): string {
  const reason = nonBlank((error as { serverMessage?: unknown } | null | undefined)?.serverMessage);
  if (reason) return reason;
  // Its text names the answer: a proxy's or a portal's page is not Orquester's.
  if (error instanceof UnexpectedResponseError) return error.message;
  const { kind, status } = classifyConnectionError(error);
  if (status !== undefined) return `Orquester answered ${status}.`;
  if (kind === "unreachable" || kind === "refused" || kind === "dns") return "Could not reach Orquester.";
  return nonBlank(typeof error === "string" ? error : (error as { message?: unknown } | null | undefined)?.message) ?? fallback;
}

/** The HTTP status an `ApiError` carries (duck-typed, so stores import it without the client), else null. */
export function errorStatus(error: unknown): number | null {
  const status = (error as { status?: unknown } | null | undefined)?.status;
  return typeof status === "number" ? status : null;
}
