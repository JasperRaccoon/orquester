import { COMPOSER_OUTBOX_KEY } from "../components/agent-chat/composer/composer-outbox";
import { DRAFTS_KEY } from "./agent-chat/composer.logic";

/**
 * Text the user wrote that exists nowhere else: chat drafts, and this tab's
 * undelivered messages. Their readers validate every field, so keeping them
 * cannot keep a broken payload alive.
 */
const KEPT_KEYS: readonly string[] = [DRAFTS_KEY, COMPOSER_OUTBOX_KEY];

/** Forget what this browser stores — layout, preferences, sign-in — except {@link KEPT_KEYS}. */
export function resetLocalData(): void {
  try {
    for (const storage of [localStorage, sessionStorage]) {
      const keys = Array.from({ length: storage.length }, (_, index) => storage.key(index));
      for (const key of keys) {
        if (key !== null && !KEPT_KEYS.includes(key)) storage.removeItem(key);
      }
    }
  } catch {
    /* storage unavailable — a reload alone may still recover */
  }
}
