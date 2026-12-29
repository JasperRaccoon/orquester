/**
 * Whether a host a client dials is on the tailnet: a `*.ts.net` MagicDNS name or an address in
 * `fd7a:115c:a1e0::/48`. `100.64.0.0/10` alone is NOT enough: other VPNs (Cloudflare WARP) and
 * carrier NAT share it.
 */

/** Tailscale's IPv6 ULA prefix (`fd7a:115c:a1e0::/48`), as its first three 16-bit groups. */
const TAILSCALE_IPV6_GROUPS = [0xfd7a, 0x115c, 0xa1e0] as const;

/** The 8 groups of an IPv6 address (brackets and a `%zone` allowed), or null when it is not one. */
function ipv6Groups(text: string): number[] | null {
  let value = text.trim();
  if (value.startsWith("[") && value.endsWith("]")) value = value.slice(1, -1);
  const zone = value.indexOf("%");
  if (zone >= 0) value = value.slice(0, zone);
  if (!value.includes(":")) return null;
  // An embedded IPv4 tail (`::ffff:1.2.3.4`) counts as two groups.
  const v4 = /(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(value);
  if (v4) {
    const bytes = v4.slice(1).map(Number);
    if (bytes.some((byte) => byte > 255)) return null;
    value = `${value.slice(0, v4.index)}${((bytes[0]! << 8) | bytes[1]!).toString(16)}:${((bytes[2]! << 8) | bytes[3]!).toString(16)}`;
  }
  const halves = value.split("::");
  if (halves.length > 2) return null;
  const parse = (part: string): number[] | null => {
    if (part === "") return [];
    const groups = part.split(":");
    if (groups.some((group) => !/^[0-9a-f]{1,4}$/i.test(group))) return null;
    return groups.map((group) => parseInt(group, 16));
  };
  const head = parse(halves[0]!);
  const tail = halves.length === 2 ? parse(halves[1]!) : [];
  if (!head || !tail) return null;
  if (halves.length === 1) return head.length === 8 ? head : null;
  const missing = 8 - head.length - tail.length;
  if (missing < 1) return null;
  return [...head, ...new Array<number>(missing).fill(0), ...tail];
}

/** Whether `address` is in Tailscale's IPv6 range `fd7a:115c:a1e0::/48`. */
export function isTailscaleIpv6(address: string): boolean {
  const groups = ipv6Groups(address);
  return groups !== null && TAILSCALE_IPV6_GROUPS.every((group, index) => groups[index] === group);
}

/**
 * Whether a host a client dials (a URL's hostname, bracketed IPv6 allowed) is on the tailnet: a
 * MagicDNS name (`*.ts.net`) or a Tailscale IPv6 address. A bare `100.x.y.z` is not enough (see the
 * module note).
 */
export function isTailnetHost(host: string): boolean {
  const name = host.trim().toLowerCase().replace(/\.$/, "");
  if (name.endsWith(".ts.net")) return true;
  return isTailscaleIpv6(name);
}
