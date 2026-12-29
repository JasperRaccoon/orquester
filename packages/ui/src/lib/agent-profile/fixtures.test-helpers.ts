import type { ProfileItem } from "@orquester/api";

/** An enabled user item, an MCP server unless `overrides` says otherwise. */
export function profileItem(overrides: Partial<ProfileItem> & { id: string }): ProfileItem {
  return {
    kind: "mcp",
    name: overrides.id.replace(/^\w+:/, ""),
    enabled: true,
    toggleable: true,
    editable: true,
    deletable: true,
    locked: false,
    source: { type: "user", label: "User" },
    revision: `rev-${overrides.id}`,
    warnings: [],
    ...overrides
  };
}
