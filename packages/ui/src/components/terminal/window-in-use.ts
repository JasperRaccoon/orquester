/**
 * Which of the windows showing a terminal speaks for it when a program asks
 * something every one of them would answer (its colours).
 *
 * The focused one does. With none focused it is the one used last, if it is
 * still on screen: the windows of one browser agree through localStorage, and
 * another device answers only while it is in front of someone. Two devices,
 * both on screen and neither focused, can still answer twice.
 */
const KEY = "orquester:window-in-use";
const ME = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;

const read = (): string | null => {
  try {
    return window.localStorage.getItem(KEY);
  } catch {
    // No storage, no other window to agree with.
    return null;
  }
};

const claim = () => {
  try {
    window.localStorage.setItem(KEY, ME);
  } catch {
    /* see `read` */
  }
};

/** A window that closes leaves the question to the next one asked. */
const release = () => {
  try {
    if (window.localStorage.getItem(KEY) === ME) window.localStorage.removeItem(KEY);
  } catch {
    /* see `read` */
  }
};

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  window.addEventListener("focus", claim);
  window.addEventListener("pagehide", release);
  if (typeof document.hasFocus === "function" && document.hasFocus()) claim();
}

export function answersForTerminals(): boolean {
  if (document.hasFocus()) return true;
  if (document.visibilityState !== "visible") return false;
  const last = read();
  if (last === null) claim();
  return last === null || last === ME;
}
