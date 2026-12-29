/** localStorage, or null where reading the global itself throws (storage disabled, sandboxed frame). */
export function browserStorage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}
