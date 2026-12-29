# Not ported

- `html-preview/browser.test.ts`, "runs taskkill /T /F on the pid, bounded by a timeout, and says whether it worked", and the
  `killWindowsTree` and `TASKKILL_TIMEOUT_MS` it tests: this daemon does not build for Windows, so its Chromium is always killed as a
  process group.
