// What no scenario hits, or never with a success, each with the reason. coverage.mjs fails when
// something is missing from both. The patterns are matched against the names it prints: `GET /api/x`
// for a route, `success GET /api/x` for one that only ever refused, and the kind before the name for
// the rest (`WebSocket messages ws /ws > sub`, `bus events event x`, `MCP tools answering tool x ok`,
// `workflow blocks note`).
const DEVICE = "needs a running device hub: an Android emulator (SDK of some GB, KVM) or a Mac with Xcode";
const PROVIDER = "needs the account of a real cloud provider";
const LINKING = "needs the linking component (a Python environment of hundreds of MB) and a model";
const SIGN_IN = "signs in at the provider itself";
const MODEL = "needs the speech model (hundreds of MB from the network)";

export const UNTESTED = [
  [/^[A-Z]+ \/api\/devices\/hosts\/:hostId\/hub\/\*$/, "one handler for every HTTP method, hit with GET, POST, PUT, PATCH, DELETE and PROPFIND; needs a running device hub to answer more"],
  [/^success \w+ \/api\/devices\//, DEVICE],
  [/^(bus events event devices\.|MCP tools answering tool (open_device|close_device|device_\w+) )/, DEVICE],

  [/^success POST \/api\/agent-accounts\/(claude\/link\/code|(codex|grok)\/link)$/, SIGN_IN],
  [/^bus events event (codex|grok)-link\.changed$/, SIGN_IN],
  [/^success POST \/api\/agent-host\/boxes\/sync$|^success POST \/api\/boxes\/internal\/token$/, "asked by the agent host of a chat inside a rented box"],
  [/^success (PUT \/api\/boxes\/providers\/:id|POST \/api\/boxes\/(blacksmith\/test|providers\/:id\/windows-image))$/, PROVIDER],
  [/^(success (GET|POST) \/api\/boxes\/config-changes\/:id|bus events event boxes\.configChanges)$/, "changes an agent makes to its own setup inside a rented box"],
  [/^success POST \/api\/boxes\/(temporary|:id\/account-lends)$/, "only a chat's agent may; done with its tools create_box and box_lend_accounts in machine-lent"],
  [/^success GET \/api\/boxes\/connect$/, "answers only as a WebSocket, which machine-owner and machine-lent open"],
  [/^success POST \/api\/machines\/:id\/pair-ssh$/, "logs in to another machine over SSH"],
  [/^success POST \/api\/desktops\/host\/install$/, "installs packages as root"],
  [/^success GET \/api\/github\/link-preview$/, "asks api.github.com"],
  [/^success POST \/api\/repo-identities\/favicon$/, "fetches a site's icon from the network"],
  [/^success (DELETE \/api\/knowledge\/concepts\/merges\/:id|POST \/api\/knowledge\/(rebuild|worker\/(next|submit)))$/, LINKING],
  [/^MCP tools answering tool knowledge_worker_\w+ ok$/, LINKING],
  [/^success POST \/api\/self-update$/, "would replace the installed daemon; the refusal is compared"],
  [/^success POST \/api\/workflow-step-report$/, "called inside the daemon by the tool report_step_result, which tools-workflows uses"],
  [/^success (GET|DELETE) \/mcp$/, "always refused: the endpoint is stateless"],
  [/^WebSocket messages ws \/ws-speech < (ack|prepared|progress|ready|result)$/, MODEL],
  [/^MCP tools answering tool generate_image ok$/, "asks the image service of a ChatGPT account"],
  [/^workflow blocks note$/, "a remark on the canvas: it is drawn, never run"]
];
