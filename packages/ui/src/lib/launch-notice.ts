import { ApiError } from "./api-client";
import { errorText } from "./error-text";
import { useAppStore } from "../store/app";

/**
 * Wait for an action started by a click, and show a notice under `title` when it fails: a click
 * handler can only `void` the promise, and a `void`ed rejection shows nothing on screen.
 * Resolves to whether the action succeeded; it never rejects.
 */
export async function noticeOnFailure(action: Promise<unknown>, title: string): Promise<boolean> {
  try {
    await action;
    return true;
  } catch (error) {
    const message =
      error instanceof ApiError ? (error.serverMessage ?? `The daemon answered ${error.status}.`) : errorText(error);
    useAppStore.getState().setNotice({ title, message });
    return false;
  }
}

/**
 * {@link noticeOnFailure} for a tab launch. `openTab` handles the one recoverable create failure
 * itself (a refused resume becomes the ResumeErrorToast) and rethrows everything else, such as a
 * daemon that is down, out of PTYs or refusing the launch.
 */
export function launchWithNotice(promise: Promise<unknown>, what: string): void {
  void noticeOnFailure(promise, `Could not start ${what}`);
}
