//! Port of the npm package `yaml` 2.9.1 (ISC): [`parse`], [`stringify`], [`parse_document`].
//!
//! ```
//! use yaml_js::{Options, parse, stringify};
//! let v = parse("name: x\non: [a, 1]", &Options::default()).unwrap();
//! assert_eq!(v["name"], "x");
//! assert_eq!(v.to_json(), serde_json::json!({"name": "x", "on": ["a", 1]}));
//! let text = stringify(&v, &Options { line_width: 0, ..Options::default() }).unwrap();
//! assert_eq!(text, "name: x\non:\n  - a\n  - 1\n");
//! ```
//!
//! What a caller must know:
//! - The JS values are [`Value`]. It converts from `serde_json::Value` (`stringify(&json, …)` works) and to it with
//!   [`Value::to_json`]. Keep it as `Value` when the TypeScript writes back what it parsed: dates (`version: "1.1"`),
//!   `NaN`, `-0` and shared references (`&a1`/`*a1` in the output) only survive that way.
//! - Containers are `Arc`s, and a clone is the same JS object. `stringify` writes the second occurrence of the same
//!   `Arc` as an alias, as the original does for the same object; use [`Value::make_mut_object`] for `{ ...obj }`.
//! - All the option objects of the package are the one struct [`Options`], whose `Default` holds the package's defaults.
//! - A parse failure is a `rt_core::Error` with the package's text; `e.downcast_ref::<YAMLError>()` has `code`, `pos`, `line_pos`.
//! - Editing: [`Document`] has `set_in`, `add_in`, `delete_in`; comments, styles and anchors are fields reached through
//!   [`Document::get_in_mut`]. Nodes are owned, so an alias is made from a path, not from a node.
//! - A document that contains itself (`&a [*a]`) parses, but `to_js` fails as `JSON.stringify` does on the original's result.
//! - The value of a `!!merge` scalar is the string `<<`, a `Symbol` in the original.
//! - Not here, since nothing in the daemon uses it: `reviver`/`replacer` functions, `intAsBigInt`, `keepSourceTokens`,
//!   `version: null`, a function for `uniqueKeys`, `visitAsync`, and the CST and `Lexer`/`Parser` classes.
//! - Strings are UTF-8: a lone surrogate (`"\ud800"`) becomes U+FFFD. Offsets, columns and widths are UTF-16 units.

mod compose;
mod create_node;
mod date;
pub mod directives;
pub mod document;
pub mod errors;
mod fold;
mod js;
mod lexer;
pub mod node;
pub mod options;
mod parser;
mod public_api;
mod stringify;
pub mod tags;
mod to_js;
pub mod value;

pub use directives::Directives;
pub use document::Document;
pub use errors::{LinePos, YAMLError, YAMLParseError, YAMLWarning, set_warning_handler};
pub use node::{Alias, Collection, CollectionKind, Node, NodeBase, Pair, Scalar, ScalarType, Visit};
pub use options::{BlockQuote, Compat, CollectionStyle, CustomTags, LogLevel, Options, SortMapEntries, Version};
pub use public_api::{parse, parse_all_documents, parse_document, parse_json, stringify};
pub use tags::{Schema, Tag, TagDefault, TagSpec};
pub use value::{Object, Value};
