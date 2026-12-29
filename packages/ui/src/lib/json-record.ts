import { isRecord } from "@orquester/config/json";

export { isRecord };

export const asRecord = (value: unknown): Record<string, unknown> | null => (isRecord(value) ? value : null);
