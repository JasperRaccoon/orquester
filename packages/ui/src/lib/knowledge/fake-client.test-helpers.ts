// An ApiClient over a transporter that records each request and gives the answer set last.

import { ApiClient } from "../api-client.ts";
import type { TransportRequest, Transporter } from "../transporter.ts";

export function fakeClient() {
  let answer: { status: number; data: unknown } = { status: 200, data: null };
  const requests: TransportRequest[] = [];
  const transporter = {
    kind: "fake",
    request: async (req: TransportRequest) => {
      requests.push(req);
      return { status: answer.status, ok: answer.status < 400, data: answer.data };
    },
    openStream: () => ({ close: () => undefined })
  } as unknown as Transporter;
  return {
    client: new ApiClient({ id: "c1" } as never, transporter),
    requests,
    answer: (data: unknown, status = 200): void => {
      answer = { status, data };
    }
  };
}
