import { loadStringMap, saveStringMap } from "./stored-string-map";

/** Client-local memory of the last account chosen per agent in the new-tab
 *  launcher, so opening several tabs for the same account doesn't re-prompt. */
const STORAGE_KEY = "orquester:preferred-account-by-agent";

/** Load the persisted per-agent account map (empty/safe on any failure). */
export function loadPreferredAccounts(): Record<string, string> {
  return loadStringMap(STORAGE_KEY);
}

/** Persist the per-agent account map; a storage failure is non-fatal. */
export function savePreferredAccounts(map: Record<string, string>): void {
  saveStringMap(STORAGE_KEY, map);
}
