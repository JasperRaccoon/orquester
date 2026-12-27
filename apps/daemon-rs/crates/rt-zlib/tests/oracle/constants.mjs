// node tests/oracle/constants.mjs > src/constants.rs
import { constants } from "node:zlib";
let out = "//! `zlib.constants` (generated from Node 24 by `tests/oracle/constants.mjs`).\n#![allow(non_upper_case_globals)]\n";
for (const [name, value] of Object.entries(constants)) if (Number.isFinite(value)) out += `pub const ${name}: i32 = ${value};\n`;
process.stdout.write(out);
