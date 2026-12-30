import {
  buildQueryString,
  type BinaryBody,
  type SessionChannel,
  type StreamHandle,
  type StreamHandlers,
  type Transporter,
  type TransportRequest,
  type TransportResponse
} from "../transporter";
import { FetchHttpClient, type HttpClient } from "../http-client";
import { getSessionChannel } from "./ws-session-channel";
import { getBrowserChannel, type WsBrowserChannel } from "./ws-browser-channel";
import { getStreamChannel } from "./ws-stream-channel";
import { isStreamSocketPath } from "@orquester/api";
import { UnexpectedResponseError } from "../connection/failure";

/** A response header, whatever case the client reported its name in. */
function headerValue(headers: Record<string, string> | undefined, name: string): string | null {
  for (const [key, value] of Object.entries(headers ?? {})) {
    if (key.toLowerCase() === name) return value;
  }
  return null;
}

/** Before each repeat of a read whose connection broke. */
const READ_RETRY_DELAYS_MS = [0, 750];

export interface HttpTransporterOptions {
  baseUrl: string;
  /** Bearer sent as `Authorization: Bearer <credential>` when present: a
   *  session or API token from the daemon's login (`authRoutes`). */
  credential?: string;
  /** Defaults to a {@link FetchHttpClient}. */
  httpClient?: HttpClient;
}

/**
 * Transporter that speaks plain HTTP to a remote daemon. The actual byte
 * transport is delegated to an {@link HttpClient}, so the web app uses
 * `fetch` while the desktop app can inject a custom Node-side client.
 */
export class HttpTransporter implements Transporter {
  readonly kind = "http";

  private readonly baseUrl: string;
  private readonly credential?: string;
  private readonly client: HttpClient;

  constructor(options: HttpTransporterOptions) {
    this.baseUrl = options.baseUrl.replace(/\/$/, "");
    this.credential = options.credential;
    this.client = options.httpClient ?? new FetchHttpClient();
  }

  /** `Authorization: Bearer <credential>` when there is one; `{}` otherwise. */
  authHeaders(): Record<string, string> {
    return this.credential ? { Authorization: `Bearer ${this.credential}` } : {};
  }

  async request<T = unknown>(req: TransportRequest): Promise<TransportResponse<T>> {
    const url = `${this.baseUrl}${req.path}${buildQueryString(req.query)}`;
    const headers: Record<string, string> = { ...req.headers, ...this.authHeaders() };

    let body: string | BinaryBody | undefined;
    if (req.binaryBody !== undefined) {
      // Uploads: the bytes go as-is (fetch streams a Blob from disk); the daemon
      // reads the metadata from the query string.
      headers["Content-Type"] = "application/octet-stream";
      body = req.binaryBody;
    } else if (req.body !== undefined) {
      headers["Content-Type"] = "application/json";
      body = JSON.stringify(req.body);
    }

    const send = async () => {
      const response = await this.client.send({
        url,
        method: req.method,
        headers,
        body,
        onUploadProgress: req.onUploadProgress,
        signal: req.signal
      });
      return { response, raw: await response.text() };
    };
    // A network change ends every request in flight, though the server is a new connection away.
    // Only a read is repeated: a write may have been carried out.
    const retries = req.method === "GET" && !req.probe ? READ_RETRY_DELAYS_MS : [];
    let sending = send();
    for (const delayMs of retries) {
      sending = sending.catch(async (error: unknown) => {
        if (delayMs > 0) await new Promise((resolve) => setTimeout(resolve, delayMs));
        if (req.signal?.aborted) throw error;
        return send();
      });
    }
    const { response, raw } = await sending;
    let data: T;
    try {
      data = raw ? (JSON.parse(raw) as T) : (undefined as T);
    } catch {
      // Not the daemon's API answering (an HTML error page, a captive portal,
      // another web server): say so with the status, for the connection diagnosis.
      throw new UnexpectedResponseError(response.status, headerValue(response.headers, "content-type"));
    }

    return {
      status: response.status,
      ok: response.ok,
      data,
      headers: response.headers
    };
  }

  async requestBytes(req: TransportRequest): Promise<TransportResponse<ArrayBuffer>> {
    if (!this.client.sendBytes) {
      throw new Error("This transport cannot fetch binary content.");
    }
    const url = `${this.baseUrl}${req.path}${buildQueryString(req.query)}`;
    const headers: Record<string, string> = { ...req.headers, ...this.authHeaders() };
    const response = await this.client.sendBytes({
      url,
      method: req.method,
      headers,
      signal: req.signal,
      ...(req.onDownloadProgress ? { onDownloadProgress: req.onDownloadProgress } : {})
    });
    // A refusal's body is read too: it is the daemon's `{ code, message }`, which the caller shows.
    const data = await response.bytes().catch(() => new ArrayBuffer(0));
    return { status: response.status, ok: response.ok, data, headers: response.headers };
  }

  openStream(path: string, handlers: StreamHandlers): StreamHandle {
    if (this.streamsOverSocket() && isStreamSocketPath(path)) {
      return getStreamChannel(this.baseUrl, this.credential).open(path, handlers, () => this.openHttpStream(path, handlers));
    }
    return this.openHttpStream(path, handlers);
  }

  warmStreams(): void {
    if (this.streamsOverSocket()) getStreamChannel(this.baseUrl, this.credential).warm();
  }

  /** The desktop's Node client streams on its own connections; a page has the socket. */
  private streamsOverSocket(): boolean {
    return !this.client.stream && typeof WebSocket !== "undefined";
  }

  private openHttpStream(path: string, handlers: StreamHandlers): StreamHandle {
    const url = `${this.baseUrl}${path}`;
    const headers = this.authHeaders();

    // Desktop injects a Node client that streams over IPC; using it here keeps
    // the remote event bus / output stream off the browser `fetch` so it isn't
    // gated by CORS (the daemon is cross-origin for the desktop renderer).
    if (this.client.stream) {
      return this.client.stream(
        { url, method: "GET", headers },
        { onData: handlers.onData, onEnd: handlers.onEnd, onError: handlers.onError }
      );
    }

    const controller = new AbortController();
    // Exactly one of onError/onEnd-after-error, and one onEnd, per stream.
    let ended = false;
    const end = (): void => {
      if (ended) return;
      ended = true;
      handlers.onEnd();
    };
    fetch(url, { headers, signal: controller.signal })
      .then((response) => {
        if (!response.ok) {
          // An error answer is not stream content: never hand its JSON body to onData.
          void response.body?.cancel().catch(() => undefined);
          if (!controller.signal.aborted) {
            handlers.onError?.(Object.assign(new Error(`The stream failed with status ${response.status}.`), { status: response.status }));
          }
          end();
          return;
        }
        if (!response.body) {
          end();
          return;
        }
        const reader = response.body.getReader();
        const decoder = new TextDecoder();
        const pump = (): Promise<void> =>
          reader.read().then(({ done, value }) => {
            if (done) {
              end();
              return;
            }
            handlers.onData(decoder.decode(value, { stream: true }));
            return pump();
          });
        return pump();
      })
      .catch((error: unknown) => {
        if (!controller.signal.aborted && !ended) {
          handlers.onError?.(error);
        }
        end();
      });

    return { close: () => controller.abort() };
  }

  /**
   * Session output/input/resize are multiplexed over a single WebSocket (shared
   * per origin) so many terminals don't each hold a streaming HTTP connection.
   */
  sessionChannel(): SessionChannel {
    return getSessionChannel(this.baseUrl, this.credential);
  }

  /**
   * Browser-tab screencast + control multiplexed over a single WebSocket
   * (shared per origin), a sibling of {@link sessionChannel} kept separate so
   * the terminals' text-only path is untouched.
   */
  browserChannel(): WsBrowserChannel {
    return getBrowserChannel(this.baseUrl, this.credential);
  }
}
