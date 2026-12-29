/**
 * Fakes for the box service's tests: a provider adapter whose "cloud" is a map, a hub whose boxes
 * connect on demand (a `localBoxConnection` each), and a service factory wiring them with fake
 * accounts. Nothing here touches the network or a real provider.
 */

import { EventEmitter } from "node:events";
import { join } from "node:path";

import type { BoxAgentConfig, BoxKind, BoxProviderCredentialField, BoxProviderId, BoxSizeOffer } from "@orquester/api";

import type {
  BoxConnection,
  BoxForwardOutcome,
  BoxHub,
  BoxProviderAdapter,
  BuildBootstrap,
  ProviderCallOptions,
  ProviderCreateRequest,
  ProviderCreateResult,
  ProviderCredentials,
  ProviderInstanceRef,
  ProviderInstanceState,
  ProviderInstanceStatus,
  ProviderManagedInstance,
  ProviderOffers
} from "../contracts.ts";
import { localBoxConnection, type LocalBoxConnection } from "../testing.ts";
import { createBoxService, type BoxService, type BoxServiceDeps } from "./index.ts";
import type { BoxClock } from "./lifecycle.ts";
import type { BoxHostingAccounts } from "./settings.ts";

export interface FakeInstance {
  ref: { id: string };
  name: string;
  boxId: string | null;
  state: ProviderInstanceState;
  createdAt: string;
}

export interface FakeAdapterOptions {
  id?: BoxProviderId;
  maxLifetimeMinutes?: number | null;
}

/** A provider whose instances live in `instances`. Toggle the `fail*` fields to make calls throw. */
export class FakeAdapter implements BoxProviderAdapter {
  readonly id: BoxProviderId;
  readonly label = "Fake Cloud";
  readonly kinds: readonly BoxKind[] = ["linux"];
  readonly website = "https://example.test";
  readonly credentialsUrl = "https://example.test/keys";
  readonly credentialFields: readonly BoxProviderCredentialField[] = [{ id: "apiKey", label: "API key", secret: true }];
  readonly accountNote = null;
  readonly maxLifetimeMinutes: number | null;

  readonly instances = new Map<string, FakeInstance>();
  readonly creates: ProviderCreateRequest[] = [];
  readonly destroyed: string[] = [];
  readonly validKey = "good-key-1234";
  /** Another key of the same account (sees its instances). */
  readonly rotatedKey = "good-key-5678";
  /** A valid key of another account: every instance reads as gone through it. */
  readonly otherAccountKey = "other-account-9012";
  failCreate: Error | null = null;
  /** Thrown by `create` after the instance was made (the provider accepted; the answer was lost). */
  failCreateAfterAccept: Error | null = null;
  failDestroy: Error | null = null;
  failList: Error | null = null;
  /** How many of the next `status` calls throw. */
  failStatusTimes = 0;
  /** `create` waits for this before making the instance; then it honours its signal like a real HTTP call. */
  holdCreate: Promise<void> | null = null;
  /** Called inside `create` before the instance exists (assert the record is already written). */
  onCreate: ((request: ProviderCreateRequest) => void) | null = null;
  offersCalls = 0;
  private next = 1;
  private readonly sizes: BoxSizeOffer[] = [
    { id: "big", label: "Big 8 vCPU", vcpu: 8, ramGb: 16, diskGb: 160, gpu: null, hourlyUsd: 0.2, regions: [] },
    { id: "small", label: "Small 2 vCPU", vcpu: 2, ramGb: 4, diskGb: 40, gpu: null, hourlyUsd: 0.05, regions: ["fsn1"] }
  ];

  constructor(options: FakeAdapterOptions = {}) {
    this.id = options.id ?? "hetzner";
    this.maxLifetimeMinutes = options.maxLifetimeMinutes ?? null;
  }

  async validate(credentials: ProviderCredentials) {
    return [this.validKey, this.rotatedKey, this.otherAccountKey].includes(credentials.apiKey ?? "")
      ? ({ ok: true } as const)
      : ({ ok: false, message: "invalid token" } as const);
  }

  async offers(): Promise<ProviderOffers> {
    this.offersCalls += 1;
    return {
      sizes: this.sizes,
      regions: [
        { id: "fsn1", label: "Falkenstein", country: "DE" },
        { id: "ash", label: "Ashburn", country: "US" }
      ],
      images: [],
      priceSource: "table"
    };
  }

  async create(_credentials: ProviderCredentials, request: ProviderCreateRequest, options?: ProviderCallOptions): Promise<ProviderCreateResult> {
    this.onCreate?.(request);
    this.creates.push(request);
    if (this.failCreate) throw this.failCreate;
    if (this.holdCreate) await this.holdCreate;
    const id = `i-${this.next++}`;
    this.instances.set(id, { ref: { id }, name: request.name, boxId: request.boxId, state: "running", createdAt: new Date().toISOString() });
    if (this.failCreateAfterAccept) throw this.failCreateAfterAccept;
    // An aborted request loses the answer, not the instance the provider already made.
    options?.signal.throwIfAborted();
    return { ref: { id }, hourlyUsd: null };
  }

  async status(credentials: ProviderCredentials, ref: ProviderInstanceRef): Promise<ProviderInstanceStatus> {
    if (this.failStatusTimes > 0) {
      this.failStatusTimes -= 1;
      throw new Error("status: 502 Bad Gateway");
    }
    const instance = credentials.apiKey === this.otherAccountKey ? undefined : this.instances.get(String(ref.id));
    return { state: instance?.state ?? "gone", detail: instance ? null : "Not found", publicIp: null, hourlyUsd: null };
  }

  async destroy(_credentials: ProviderCredentials, ref: ProviderInstanceRef): Promise<void> {
    if (this.failDestroy) throw this.failDestroy;
    this.destroyed.push(String(ref.id));
    this.instances.delete(String(ref.id));
  }

  async listManaged(credentials: ProviderCredentials): Promise<ProviderManagedInstance[]> {
    if (this.failList) throw this.failList;
    if (credentials.apiKey === this.otherAccountKey) return [];
    return [...this.instances.values()].map((instance) => ({ ...instance }));
  }
}

/**
 * A hub whose boxes connect when `connect(boxId)` is called — or at once in `waitConnected` when
 * `autoConnect` builds a connection for them. `waitConnected` otherwise waits for that call (or
 * the signal), never on a timer; `refuseConnect` makes it reject at once (a connect timeout).
 */
export class FakeHub implements BoxHub {
  readonly connections = new Map<string, BoxConnection>();
  readonly tokens = new Map<string, string>();
  readonly revoked: string[] = [];
  autoConnect: ((boxId: string) => BoxConnection) | null = null;
  refuseConnect: Error | null = null;
  private readonly events = new EventEmitter();

  get(boxId: string): BoxConnection | undefined {
    return this.connections.get(boxId);
  }

  async waitConnected(boxId: string, options?: { signal?: AbortSignal }): Promise<BoxConnection> {
    const existing = this.connections.get(boxId);
    if (existing?.connected) return existing;
    if (this.refuseConnect) throw this.refuseConnect;
    if (this.autoConnect) return this.connect(boxId, this.autoConnect(boxId));
    return await new Promise<BoxConnection>((resolve, reject) => {
      const onConnected = (id: string, connected: boolean) => {
        if (id !== boxId || !connected) return;
        cleanup();
        resolve(this.connections.get(boxId)!);
      };
      const onAbort = () => {
        cleanup();
        reject(options?.signal?.reason ?? new Error("aborted"));
      };
      const cleanup = () => {
        this.events.off("change", onConnected);
        options?.signal?.removeEventListener("abort", onAbort);
      };
      this.events.on("change", onConnected);
      options?.signal?.addEventListener("abort", onAbort, { once: true });
    });
  }

  connect(boxId: string, connection: BoxConnection): BoxConnection {
    this.connections.set(boxId, connection);
    this.events.emit("change", boxId, true);
    return connection;
  }

  disconnect(boxId: string): void {
    (this.connections.get(boxId) as LocalBoxConnection | undefined)?.setConnected(false);
    this.events.emit("change", boxId, false);
  }

  async issueBootstrapToken(boxId: string): Promise<string> {
    const token = `boot-${boxId}`;
    this.tokens.set(boxId, token);
    return token;
  }

  async revoke(boxId: string): Promise<void> {
    this.revoked.push(boxId);
  }

  async setForwards(_boxId: string, _forwards: BoxAgentConfig["forwards"]): Promise<BoxForwardOutcome[]> {
    return [];
  }
  handle(): void {}
  handleRaw(): void {}
  handleChannel(): void {}

  onConnectionChange(listener: (boxId: string, connected: boolean) => void): () => void {
    this.events.on("change", listener);
    return () => void this.events.off("change", listener);
  }
}

export const fakeBootstrap: BuildBootstrap = (input) => ({
  posixScript: `#!/bin/sh\n# box ${input.boxId}\n`,
  powershellScript: "# windows",
  containerCommand: ["/bin/sh", "-c", "true"],
  env: {},
  cloudInit: "#cloud-config\n"
});

/** A clock whose `wait` resolves at once (provider polls in tests); `now` is real unless set. */
export function testClock(now?: () => number): BoxClock {
  return { now: now ?? (() => Date.now()), wait: async () => undefined };
}

/** A local "box" whose git and HOME are confined to `home` (setup writes the box user's global git config). */
export function isolatedBoxConnection(boxId: string, home: string): LocalBoxConnection {
  const connection = localBoxConnection({ boxId, sys: { home } });
  const exec = connection.exec.bind(connection);
  connection.exec = (options) =>
    exec({ ...options, env: { ...(options.env ?? {}), HOME: home, GIT_CONFIG_GLOBAL: join(home, ".gitconfig"), GIT_CONFIG_NOSYSTEM: "1" } });
  return connection;
}

export interface TestServiceOptions {
  baseDir: string;
  adapters?: BoxProviderAdapter[];
  overrides?: Partial<BoxServiceDeps>;
}

export interface TestService {
  service: BoxService;
  hub: FakeHub;
  published: { type: string; payload: unknown }[];
  setEnabled(enabled: boolean): void;
}

/** One GitHub account, `acct`. */
export const fakeAccounts: BoxHostingAccounts = {
  list: async () => [
    {
      id: "acct",
      label: "Work",
      provider: "github",
      login: "octo",
      githubLogin: "octo",
      host: "github.com",
      gitName: "Octo Cat",
      gitEmail: "octo@example.com",
      publicKey: "ssh-ed25519 AAAA",
      repoAccess: true,
      createdAt: "2026-01-01T00:00:00.000Z"
    }
  ],
  token: async () => "ghp_testtoken",
  resolveClone: async (_accountId, input) => ({ url: input, name: input.split("/").pop()!.replace(/\.git$/, "") }),
  createRepo: async (_accountId, repo) => ({ url: `git@github.com:${repo.owner}/${repo.name}.git` })
};

export function testBoxService(options: TestServiceOptions): TestService {
  const hub = new FakeHub();
  const published: { type: string; payload: unknown }[] = [];
  const listeners = new Set<(enabled: boolean) => void>();
  let enabled = true;
  const providers = new Map((options.adapters ?? []).map((adapter) => [adapter.id, adapter] as const));
  const service = createBoxService({
    baseDir: options.baseDir,
    providers,
    hub,
    buildBootstrap: fakeBootstrap,
    tailscale: () => ({ mintAuthKey: async () => "tskey-auth-test", removeNode: async () => undefined }),
    accounts: fakeAccounts,
    git: {
      identity: async (accountId) => (accountId === "acct" ? { name: "Octo Cat", email: "octo@example.com" } : null),
      endpoint: async (accountId) => (accountId === "acct" ? { provider: "github", login: "octo" } : null),
      knownHosts: async () => "github.com ssh-ed25519 AAAAtest\n"
    },
    managedAgentHomes: () => [],
    pluginEnabled: async () => enabled,
    onPluginChange: (listener) => {
      listeners.add(listener);
      return () => void listeners.delete(listener);
    },
    publish: (_channel, type, payload) => published.push({ type, payload }),
    publicOrigin: () => "https://orq.example.test",
    clock: testClock(),
    logger: { warn: () => undefined, error: () => undefined, log: () => undefined },
    ...options.overrides
  });
  return {
    service,
    hub,
    published,
    setEnabled(next) {
      enabled = next;
      for (const listener of listeners) listener(next);
    }
  };
}

/** Resolves once `done` holds, checked at the call and on every record change. */
export function until(service: BoxService, done: () => boolean): Promise<void> {
  return new Promise((resolve) => {
    if (done()) return resolve();
    const off = service.registry.onChange(() => {
      if (!done()) return;
      off();
      resolve();
    });
  });
}

/** Store a provider's credentials straight through the service (validated by the fake adapter). */
export async function connectProvider(service: BoxService, adapter: FakeAdapter): Promise<void> {
  await service.settings.setCredentials(adapter.id, { credentials: { apiKey: adapter.validKey } });
}
