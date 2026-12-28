/**
 * What to show for a failed call: the daemon's own reason when it sent one, else the error's
 * message. With a `fallback`, an API error without a reason (its message only names the route and
 * status) and an error without a message give the fallback.
 */
export function errorText(error: unknown, fallback?: string): string {
  const reason = (error as { serverMessage?: unknown } | null | undefined)?.serverMessage;
  if (typeof reason === "string" && reason) return reason;
  if (fallback === undefined) return error instanceof Error ? error.message : String(error);
  return error instanceof Error && reason === undefined && error.message ? error.message : fallback;
}

/** The HTTP status an `ApiError` carries (duck-typed, so stores import it without the client), else null. */
export function errorStatus(error: unknown): number | null {
  const status = (error as { status?: unknown } | null | undefined)?.status;
  return typeof status === "number" ? status : null;
}
