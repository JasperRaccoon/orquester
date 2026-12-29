// Writes ./schema.ts and ./meta.ts from the generator's full output: only the declarations listed here and the types
// those need. generate.mjs of the crate orq-adapter-grok-1 then writes the same set in Rust.
// Run:  node trim.mjs <dir with the full schema.ts and meta.ts>      (see ./README.md)
import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";

const [, , FULL] = process.argv;
if (!FULL) throw new Error("usage: trim.mjs <dir with the full schema.ts and meta.ts>");
if (path.resolve(FULL) === import.meta.dirname) throw new Error("the input is the FULL generator output, not the trimmed files here");

/** What the ACP adapters of either daemon import by name. Add one here to use a new one. */
const ROOTS = {
  "schema.ts": [
    "AgentCapabilities",
    "ContentBlock",
    "InitializeResponse",
    "LoadSessionResponse",
    "McpServer",
    "NewSessionResponse",
    "PermissionOption",
    "PromptCapabilities",
    "PromptResponse",
    "RequestPermissionRequest",
    "RequestPermissionResponse",
    "SessionNotification",
    "SessionUpdate",
    "ToolCallStatus",
    "ToolCallUpdate",
  ],
  "meta.ts": ["ACP_PROTOCOL_VERSION"],
};

for (const [file, roots] of Object.entries(ROOTS)) {
  // No blank line is inside a declaration.
  const blocks = readFileSync(path.join(FULL, file), "utf8").trimEnd().split(/\n\n+|(?<=;)\n(?=export )/);
  const declarations = new Map();
  for (const block of blocks) {
    const name = /^export (?:type|const) (\w+)/m.exec(block)?.[1];
    if (name) declarations.set(name, block);
  }
  const kept = new Set();
  const keep = (name) => {
    if (kept.has(name)) return;
    if (!declarations.has(name)) throw new Error(`${file} does not declare ${name}`);
    kept.add(name);
    const code = declarations.get(name).replace(/\/\*\*[\s\S]*?\*\/|"[^"\n]*"/g, "");
    for (const [word] of code.matchAll(/\w+/g)) if (declarations.has(word)) keep(word);
  };
  roots.forEach(keep);

  const header = blocks.slice(0, blocks.indexOf(declarations.values().next().value)).join("\n\n")
    .replace(/^\/\/ \d+ type definitions(.*\n)*.*/m, `// ${kept.size} of the ${declarations.size} type definitions: the roots in ./trim.mjs and what they need, alphabetical.`);
  const body = [...declarations].filter(([name]) => kept.has(name)).map(([, block]) => block);
  writeFileSync(path.join(import.meta.dirname, file), `${[header, ...body].join("\n\n")}\n`);
  console.log(`${file}: ${kept.size} of ${declarations.size} declarations`);
}
