/** A fresh unique id. `crypto.randomUUID` is missing on plain-http origins, where a prefixed random one stands in. */
export function randomId(prefix = "id"): string {
  const cryptoRef = (globalThis as { crypto?: { randomUUID?: () => string } }).crypto;
  if (cryptoRef?.randomUUID) return cryptoRef.randomUUID();
  return `${prefix}-${Math.random().toString(36).slice(2)}-${Date.now().toString(36)}`;
}
