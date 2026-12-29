/**
 * The words a repo-identity failure is shown with: the daemon's own message
 * when it sent one (an `ApiError`'s `serverMessage`), else a text for the HTTP
 * status, else the error's own message. Duck-typed, so this stays importable without the client.
 */

import { errorStatus } from "../error-text";

export function repoIdentityErrorText(error: unknown): string {
  if (typeof error === "object" && error !== null) {
    const server = (error as { serverMessage?: unknown }).serverMessage;
    if (typeof server === "string" && server.trim().length > 0) return server.trim();
    const status = errorStatus(error);
    if (status === 404) return "This daemon doesn't support repo icons yet — update it.";
    if (status !== null) return `The daemon refused the change (${status}).`;
    const message = (error as { message?: unknown }).message;
    if (typeof message === "string" && message.trim().length > 0) return message.trim();
  }
  return "Something went wrong.";
}
