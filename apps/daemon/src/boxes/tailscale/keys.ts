/**
 * Tailscale for boxes, over the Tailscale API v2 with either an API
 * access token (`tskey-api-…`, used as a bearer) or an OAuth client (client
 * credentials → access token, cached until shortly before it expires).
 *
 * - {@link TailscaleKeys.mintAuthKey}: a single-use, pre-authorized, ephemeral auth
 *   key tagged `tag:orq-box`; the box joins with `--hostname orq-<boxId>`.
 * - {@link TailscaleKeys.removeNode}: deletes the box's node(s) by that hostname
 *   (only nodes carrying `tag:orq-box`).
 *
 * Credentials and minted keys never appear in errors or logs.
 */

import type { TailscaleKeys } from "../contracts.ts";
import { providerRequest } from "../providers/http.ts";

export const TAILSCALE_BOX_TAG = "tag:orq-box";
const PROVIDER = "Tailscale";
const API_URL = "https://api.tailscale.com";
/** `-` is the credentials' own tailnet. */
const TAILNET_PATH = "/api/v2/tailnet/-";
/** Refresh an OAuth access token this long before it expires. */
const OAUTH_EXPIRY_MARGIN_MS = 60_000;
/** Tailscale caps key descriptions at 50 characters. */
const DESCRIPTION_MAX = 50;

export type TailscaleCredentials = { apiToken: string } | { oauthClientId: string; oauthClientSecret: string };

export interface TailscaleKeysDeps {
  /** Read on every call, so credential changes in the settings take effect at once. */
  credentials: () => TailscaleCredentials | null;
}

function toStringList(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : [];
}

export function createTailscaleKeys(deps: TailscaleKeysDeps): TailscaleKeys {
  let oauthCache: { clientId: string; token: string; expiresAt: number } | null = null;

  const credentials = (): TailscaleCredentials => {
    const value = deps.credentials();
    if (value === null) throw new Error("Tailscale is not configured");
    return value;
  };

  const accessToken = async (signal: AbortSignal): Promise<string> => {
    const creds = credentials();
    if ("apiToken" in creds) return creds.apiToken;
    if (oauthCache !== null && oauthCache.clientId === creds.oauthClientId && oauthCache.expiresAt - OAUTH_EXPIRY_MARGIN_MS > Date.now()) {
      return oauthCache.token;
    }
    const body = new URLSearchParams({
      client_id: creds.oauthClientId,
      client_secret: creds.oauthClientSecret,
      grant_type: "client_credentials"
    }).toString();
    const response = await providerRequest<{ access_token?: string; expires_in?: number }>(
      PROVIDER,
      {
        method: "POST",
        url: `${API_URL}/api/v2/oauth/token`,
        headers: { "Content-Type": "application/x-www-form-urlencoded" },
        body
      },
      { signal }
    );
    const token = response.data?.access_token;
    if (typeof token !== "string" || token.length === 0) throw new Error("Tailscale: the OAuth token response had no access token");
    const expiresIn = typeof response.data.expires_in === "number" ? response.data.expires_in : 3600;
    oauthCache = { clientId: creds.oauthClientId, token, expiresAt: Date.now() + expiresIn * 1000 };
    return token;
  };

  const api = async <T>(
    signal: AbortSignal,
    request: { method?: "GET" | "POST" | "DELETE"; path: string; body?: unknown; okStatuses?: readonly number[]; attempts?: number }
  ): Promise<{ status: number; data: T }> => {
    const token = await accessToken(signal);
    const call = async (): Promise<{ status: number; data: T }> =>
      providerRequest<T>(
        PROVIDER,
        {
          method: request.method ?? "GET",
          url: `${API_URL}${request.path}`,
          headers: { Authorization: `Bearer ${token}` },
          body: request.body,
          okStatuses: request.okStatuses,
          attempts: request.attempts
        },
        { signal }
      );
    try {
      return await call();
    } catch (error) {
      // A revoked or expired cached OAuth token: forget it so the next call mints a new one.
      if ((error as { status?: number }).status === 401) oauthCache = null;
      throw error;
    }
  };

  return {
    async mintAuthKey({ boxId, ttlSeconds, signal }) {
      const response = await api<{ key?: string }>(signal, {
        method: "POST",
        path: `${TAILNET_PATH}/keys`,
        body: {
          capabilities: {
            devices: { create: { reusable: false, ephemeral: true, preauthorized: true, tags: [TAILSCALE_BOX_TAG] } }
          },
          expirySeconds: Math.max(60, Math.floor(ttlSeconds)),
          description: `orq box ${boxId}`.slice(0, DESCRIPTION_MAX)
        },
        // Not idempotent: a retried create could leave a second live key.
        attempts: 1
      });
      const key = response.data?.key;
      if (typeof key !== "string") throw new Error("Tailscale: the key response had no key");
      return key;
    },

    async removeNode({ boxId, signal }) {
      const hostname = `orq-${boxId}`;
      const response = await api<{ devices?: Array<Record<string, unknown>> }>(signal, { path: `${TAILNET_PATH}/devices` });
      const matches = (response.data?.devices ?? []).filter((device) => {
        const name = typeof device.name === "string" ? device.name : "";
        const named = device.hostname === hostname || name === hostname || name.startsWith(`${hostname}.`);
        // Only ever delete box nodes: a device without the tag is someone's machine.
        return named && toStringList(device.tags).includes(TAILSCALE_BOX_TAG);
      });
      for (const device of matches) {
        const id = typeof device.nodeId === "string" ? device.nodeId : typeof device.id === "string" ? device.id : null;
        if (id === null) continue;
        await api(signal, { method: "DELETE", path: `/api/v2/device/${encodeURIComponent(id)}`, okStatuses: [404] });
      }
    }
  };
}
