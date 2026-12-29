import type {
  HttpClient,
  HttpClientBytesResponse,
  HttpClientRequest,
  HttpClientResponse,
  HttpClientStreamHandle,
  HttpClientStreamHandlers
} from "@orquester/ui";
import { withRequestAbort } from "./request-abort";
import { openBridgeStream } from "./stream-status";
import { binaryBodyToArrayBuffer, type DesktopBridge } from "./unix-socket-transporter";

/**
 * HttpClient for the desktop runtime's remote (HTTP) transporter. The renderer
 * is loaded from `file://` (or the dev-server origin), so a browser `fetch` to a
 * remote daemon (`https://…`) is cross-origin and the daemon serves no CORS
 * headers (it is same-origin only for the web SPA behind Caddy). Running the
 * request/stream in the Electron main process (Node) over this IPC bridge has no
 * CORS gate, so the desktop's remote REST calls and NDJSON event stream work.
 * The bearer token still authenticates each call (sent as Authorization).
 */
export class NodeHttpClient implements HttpClient {
  constructor(private readonly bridge: DesktopBridge) {}

  send(req: HttpClientRequest): Promise<HttpClientResponse> {
    return withRequestAbort(req.signal, this.bridge.httpRequestAbort, async (requestId) => {
      // An upload's Blob can't cross IPC — hand main one ArrayBuffer instead.
      const body = req.body === undefined || typeof req.body === "string" ? req.body : await binaryBodyToArrayBuffer(req.body);
      const response = await this.bridge.httpRequest({
        url: req.url,
        method: req.method,
        headers: req.headers,
        body,
        requestId
      });

      return {
        status: response.status,
        ok: response.ok,
        headers: response.headers,
        text: () => Promise.resolve(response.body)
      };
    });
  }

  sendBytes(req: HttpClientRequest): Promise<HttpClientBytesResponse> {
    return withRequestAbort(req.signal, this.bridge.httpRequestAbort, async (requestId) => {
      const response = await this.bridge.httpRequestBytes({
        url: req.url,
        method: req.method,
        headers: req.headers,
        requestId
      });
      return {
        status: response.status,
        ok: response.ok,
        headers: response.headers,
        bytes: () => Promise.resolve(response.body)
      };
    });
  }

  stream(req: HttpClientRequest, handlers: HttpClientStreamHandlers): HttpClientStreamHandle {
    // A refusal (a 401 for a revoked token, say) is no stream: it is reported as an error so the
    // caller can stop retrying rather than reconnect forever.
    return openBridgeStream(
      {
        onData: this.bridge.onHttpStreamData,
        onEnd: this.bridge.onHttpStreamEnd,
        open: (streamId) => this.bridge.httpStreamOpen(streamId, req.url, req.headers),
        close: this.bridge.httpStreamClose
      },
      handlers
    );
  }
}
