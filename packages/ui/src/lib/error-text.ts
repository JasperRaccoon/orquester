/** What to show for a failed call: the daemon's own reason when it sent one, else the error's message. */
export function errorText(error: unknown): string {
  const message = (error as { serverMessage?: unknown } | null | undefined)?.serverMessage;
  if (typeof message === "string" && message) return message;
  return error instanceof Error ? error.message : String(error);
}
