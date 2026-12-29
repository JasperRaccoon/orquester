// Automated workflows — keeping secret values out of the agent block's
// persisted state.
//
// An agent block's prompt may carry `{{ secrets.X }}`, and the block persists what it is about to
// send (its template, its prompt, the pending input, the command body) in its `WaitingOn` BEFORE the
// POST, so a restart re-sends the same text — and `WaitingOn` lands in `run.json` unredacted. So the
// block never keeps a secret's value in that state: every occurrence of a secret value, or of a text
// the workflow's own filters make of one (the engine redactor's own matching — ≥ 4 characters, longest
// value first, one pass), is replaced by a marker naming the secret (or, for a filtered one, the
// expression: `secrets.X | json`), `<NAME>` (Unicode private-use code points, which no prompt, git
// status or `{variable}` produces), and the value is put back only in the body actually POSTed.
// A resumed `creating` / `sending` therefore re-sends the real values, read from the run's secrets
// at that moment. A marker naming a secret that no longer exists is sent as nothing.
//
// Unlike `«secret:NAME»`, the marker is reversible without ambiguity: a prompt can quote the
// redactor's placeholder text, but not a private-use pair.

import { evaluateExpression, expressionValueToText, singleExpression, type TemplateExpression, type Workflow } from "@orquester/api";

import { ownRedactSecrets } from "../run-context.ts";
import { createRedactor } from "../sandbox/redact.ts";

const OPEN = "";
const CLOSE = "";
const MARKER = /([^]+)/g;

function secretMarker(name: string): string {
  return `${OPEN}${name}${CLOSE}`;
}

/** What a rendered template keeps in place of a `{{ secrets.X … }}`: its marker, evaluated by {@link revealSecrets}. */
export function secretExpressionMarker(expr: TemplateExpression): string {
  return secretMarker(expr.filters.length === 0 ? String(expr.path[0]) : expr.source);
}

/** Every secret value, and every text `workflow`'s filters make of one, replaced by its marker; already-protected state stays protected. */
export function protectSecrets(text: string, secrets: Readonly<Record<string, string>>, workflow: Pick<Workflow, "nodes">): string {
  if (!text) return text;
  const redactor = createRedactor(ownRedactSecrets(workflow, secrets));
  // The executor protects each persisted stage. A marker's name may itself be another secret's
  // value: preserve existing markers rather than nesting a new marker inside one.
  return text.split(MARKER).map((part, index) => {
    if (index % 2 === 1) return secretMarker(part);
    const matches = redactor.matches(part);
    let out = "";
    let at = 0;
    for (const match of matches) {
      out += part.slice(at, match.start) + secretMarker(Object.hasOwn(secrets, match.name) ? match.name : `secrets.${match.name}`);
      at = match.end;
    }
    return out + part.slice(at);
  }).join("");
}

function markedValue(marked: string, secrets: Readonly<Record<string, string>>): string {
  if (Object.prototype.hasOwnProperty.call(secrets, marked)) return secrets[marked]!;
  const expr = singleExpression(`{{ ${marked} }}`);
  if (expr?.root !== "secrets") return "";
  return expressionValueToText(evaluateExpression(expr, { nodes: {}, input: undefined, trigger: undefined, run: undefined, project: undefined, secrets }).value);
}

/** Every marker replaced by its secret's value (only for what is sent, never for what is kept). */
export function revealSecrets(text: string, secrets: Readonly<Record<string, string>>): string {
  if (!text || !text.includes(OPEN)) return text;
  return text.replace(MARKER, (_whole, marked: string) => markedValue(marked, secrets));
}
