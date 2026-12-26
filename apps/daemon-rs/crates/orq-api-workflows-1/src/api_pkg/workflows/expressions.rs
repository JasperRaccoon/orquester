//! Port of packages/api/src/workflows/expressions.ts
//!
//! Automated workflows: the `{{ … }}` expression language (spec §3.3), a hand-written parser and evaluator. The grammar:
//!
//! ```text
//! template   := ( text | "\{{" | "{{" expression "}}" )*
//! expression := path ( "|" filter )*
//! path       := root ( "." ident | "[" index "]" | "[" string "]" )*
//! filter     := ident ( "(" literal ( "," literal )* ")" )?
//! literal    := string | number | true | false | null
//! ```
//!
//! Rules that keep hostile input harmless: a template longer than `MAX_TEMPLATE_LENGTH` is not parsed; a path is at most
//! 32 segments; `__proto__`, `constructor` and `prototype` are refused as keys; `secrets` must name exactly one secret
//! (never the whole store).
//!
//! In this port `unknown` is `serde_json::Value` and `undefined` is `None` (`Some(Value::Null)` is JS `null`). Every
//! offset and length is in UTF-16 units, as in TS.
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;

// --- Types ---

rt::string_enum! {
    /// What an expression may start with.
    pub enum ExpressionRoot {
        Nodes = "nodes",
        Input = "input",
        Trigger = "trigger",
        Run = "run",
        Project = "project",
        Secrets = "secrets",
        Workflow = "workflow",
        Loop = "loop",
    }
}
pub const EXPRESSION_ROOTS: &[ExpressionRoot] = ExpressionRoot::ALL;

rt::string_enum! {
    /// A filter's name.
    pub enum ExpressionFilterName {
        Json = "json",
        Compact = "compact",
        Default = "default",
        Trim = "trim",
        Lines = "lines",
        First = "first",
        Last = "last",
        Length = "length",
        Upper = "upper",
        Lower = "lower",
    }
}
pub const EXPRESSION_FILTERS: &[ExpressionFilterName] = ExpressionFilterName::ALL;

/// A template longer than this (UTF-16 units) is not parsed: it renders as written, with an error.
pub const MAX_TEMPLATE_LENGTH: usize = 1024 * 1024;

/// A filter argument: `string | number | boolean | null`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ExpressionLiteral {
    String(String),
    Number(f64),
    Boolean(bool),
    Null,
}

impl From<&ExpressionLiteral> for Value {
    fn from(literal: &ExpressionLiteral) -> Value {
        match literal {
            ExpressionLiteral::String(text) => Value::String(text.clone()),
            ExpressionLiteral::Number(n) => rt::json::number(*n),
            ExpressionLiteral::Boolean(flag) => Value::Bool(*flag),
            ExpressionLiteral::Null => Value::Null,
        }
    }
}

/// One path segment, `string | number`: a key, or a list index (a safe integer, 0 or more).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(untagged)]
pub enum ExpressionPathKey {
    Key(String),
    Index(u64),
}

impl ExpressionPathKey {
    /// The key when the segment is a string, else `None`.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            ExpressionPathKey::Key(key) => Some(key),
            ExpressionPathKey::Index(_) => None,
        }
    }

    /// The index when the segment is a number, else `None`.
    pub fn as_index(&self) -> Option<u64> {
        match self {
            ExpressionPathKey::Key(_) => None,
            ExpressionPathKey::Index(index) => Some(*index),
        }
    }
}

/// `String(key)`.
impl std::fmt::Display for ExpressionPathKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExpressionPathKey::Key(key) => f.write_str(key),
            ExpressionPathKey::Index(index) => write!(f, "{index}"),
        }
    }
}

impl From<&str> for ExpressionPathKey {
    fn from(key: &str) -> Self {
        ExpressionPathKey::Key(key.to_owned())
    }
}

impl From<u64> for ExpressionPathKey {
    fn from(index: u64) -> Self {
        ExpressionPathKey::Index(index)
    }
}

/// One `| name(args)` of an expression.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ExpressionFilter {
    pub name: ExpressionFilterName,
    pub args: Vec<ExpressionLiteral>,
}

rt::string_enum! {
    /// `.key` spans the identifier; `["key"]` spans the string literal, quotes included.
    pub enum ExpressionKeyStyle {
        Dot = "dot",
        BracketString = "bracket-string",
        BracketIndex = "bracket-index",
    }
}

/// Where one path segment sits in the template source (renames rewrite `nodes.<Name>` in place).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExpressionKeySpan {
    pub start: usize,
    pub end: usize,
    pub style: ExpressionKeyStyle,
}

/// A well-formed `{{ … }}`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateExpression {
    pub root: ExpressionRoot,
    pub path: Vec<ExpressionPathKey>,
    pub filters: Vec<ExpressionFilter>,
    /// The whole `{{ … }}` as written.
    pub raw: String,
    /// The expression between the braces, trimmed: how warnings name it.
    pub source: String,
    /// Offset of `{{` in the template.
    pub start: usize,
    /// Offset just past `}}`.
    pub end: usize,
    /// One span per `path` entry.
    pub key_spans: Vec<ExpressionKeySpan>,
}

/// A run of literal text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TemplateText {
    /// The text with `\{{` escapes resolved.
    pub text: String,
    pub start: usize,
    pub end: usize,
}

/// One piece of a parsed template.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind")]
pub enum TemplateSegment {
    #[serde(rename = "text")]
    Text(TemplateText),
    #[serde(rename = "expr")]
    Expr(TemplateExpression),
}

impl TemplateSegment {
    /// The expression of an `expr` segment, else `None`.
    pub fn as_expr(&self) -> Option<&TemplateExpression> {
        match self {
            TemplateSegment::Expr(expr) => Some(expr),
            TemplateSegment::Text(_) => None,
        }
    }
}

/// Why one `{{ … }}` could not be read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TemplateParseError {
    pub message: String,
    /// The offending span in the template (a broken expression renders as its literal text).
    pub start: usize,
    pub end: usize,
    /// The identifier the broken expression starts with, when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
}

/// What `parse_template` found.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ParsedTemplate {
    pub segments: Vec<TemplateSegment>,
    pub errors: Vec<TemplateParseError>,
}

/// One block's entry under `nodes`. Its key order is the engine's (`{{ nodes.X | json }}` shows it).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ExpressionNodeState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
}

/// What an expression reads (§3.2). A `None` root is JS `undefined`: it reads as missing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExpressionContext {
    /// Block name -> its state.
    pub nodes: IndexMap<String, ExpressionNodeState>,
    pub input: Option<Value>,
    pub trigger: Option<Value>,
    pub run: Option<Value>,
    pub project: Option<Value>,
    /// name -> value. Only `secrets.NAME` reads it; the store itself is never a value.
    pub secrets: IndexMap<String, String>,
    pub workflow: Option<Value>,
    /// The `loop` namespace (spec 2026-11-10 §7.2): the current block's pass and the feedback the loop
    /// edge carried into it. The engine always sets it (`{ pass: 1 }` outside loops).
    pub r#loop: Option<ExpressionLoopContext>,
}

/// `{{ loop.pass }}` (1-based pass of the current block) and `{{ loop.feedback }}` (absent on pass 1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExpressionLoopContext {
    pub pass: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feedback: Option<String>,
}

// --- Parsing ---

/// Parse a template into text and expression segments. A broken expression becomes literal text plus an error.
pub fn parse_template(src: &str) -> ParsedTemplate {
    todo!("{}", src.len())
}

// --- Evaluation ---

/// What one expression read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExpressionResult {
    /// `None` (JS `undefined`) when `missing`.
    pub value: Option<Value>,
    /// True when the path read nothing (and no `default` filled it).
    pub missing: bool,
    pub warnings: Vec<String>,
}

/// JSON text of a value (`pretty`: 2 spaces; the TS default is `true`), "" for `undefined`; `None` when it cannot be serialized.
pub fn stringify_expression_value(value: Option<&Value>, pretty: bool) -> Option<String> {
    todo!("{value:?} {pretty}")
}

/// How a value is inserted into text: a string as is, anything else as pretty JSON, a missing value as "".
pub fn expression_value_to_text(value: Option<&Value>) -> String {
    todo!("{value:?}")
}

/// Evaluate one parsed expression against a context. Never fails.
pub fn evaluate_expression(expr: &TemplateExpression, ctx: &ExpressionContext) -> ExpressionResult {
    todo!("{expr:?} {ctx:?}")
}

/// `RenderOptions.escapeValue`.
pub type EscapeValue<'a> = Box<dyn Fn(&str) -> String + 'a>;
/// `RenderOptions.insertValue`: the evaluated value (`None` when missing) and the expression it came from.
pub type InsertValue<'a> = Box<dyn Fn(Option<&Value>, &TemplateExpression) -> String + 'a>;

/// Options of `render_template`. The hooks run synchronously, so they may borrow from the caller.
#[derive(Default)]
pub struct RenderOptions<'a> {
    /// Applied to every inserted value (e.g. `escape_prompt_variables` before the `{variables}` pass).
    pub escape_value: Option<EscapeValue<'a>>,
    /// Turns an evaluated expression's value into the text inserted, in place of the default
    /// (`expression_value_to_text`, then `escape_value`): it knows which expression the value came from,
    /// so it can treat some sources differently (an agent prompt frames untrusted data).
    pub insert_value: Option<InsertValue<'a>>,
    /// Stop once the text is this many UTF-16 units long: it is cut there, `truncated` is set, and no
    /// expression after the cut is evaluated (nor warns). Unlimited when absent.
    pub max_length: Option<usize>,
}

/// A rendered template.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RenderResult {
    pub text: String,
    pub warnings: Vec<String>,
    /// `Some(true)` when `max_length` cut the text, else absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
}

/// Render a template to text. Missing values insert "" and warn; broken expressions stay as written and warn.
pub fn render_template(src: &str, ctx: &ExpressionContext, opts: RenderOptions<'_>) -> RenderResult {
    todo!("{src} {ctx:?} {:?}", opts.max_length)
}

/// The single expression a template consists of (whitespace around it allowed), else `None`.
pub fn single_expression(src: &str) -> Option<TemplateExpression> {
    todo!("{src}")
}

/// `Pick<RenderOptions, "maxLength">`.
#[derive(Clone, Copy, Debug, Default)]
pub struct RenderValueOptions {
    /// As in `RenderOptions`; it cuts text, never a lone expression's value.
    pub max_length: Option<usize>,
}

/// What `render_template_value` answers.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct RenderValueResult {
    /// `None` is JS `undefined`: a lone expression that read nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    pub warnings: Vec<String>,
    /// `Some(true)` when `max_length` cut the text, else absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
}

/// Render a template to a VALUE: a template that is exactly one `{{ … }}` (whitespace around it
/// allowed) yields the raw value (a number stays a number, an object an object, a missing path
/// `None`); anything else renders to text.
pub fn render_template_value(src: &str, ctx: &ExpressionContext, opts: RenderValueOptions) -> RenderValueResult {
    todo!("{src} {ctx:?} {opts:?}")
}

// --- Static analysis (validation, renames) ---

/// One well-formed expression's path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TemplateReference {
    pub root: ExpressionRoot,
    pub path: Vec<ExpressionPathKey>,
    pub source: String,
    pub start: usize,
    pub end: usize,
}

/// Every well-formed expression's path, in order.
pub fn template_references(src: &str) -> Vec<TemplateReference> {
    todo!("{src}")
}

/// True when the text uses (or tries to use) a workflow expression: a well-formed `{{ … }}`, or a
/// broken one that starts with a root name. `{{.State}}`-style text (a Go template in a docker
/// command) is not a workflow expression; `\{{` is an escape.
pub fn has_template(src: &str) -> bool {
    todo!("{src}")
}

/// Rewrite every `nodes.<from_name>` (and `nodes["from_name"]`) reference to `to_name`, leaving the rest
/// of the text byte-for-byte as written. Broken expressions are not touched.
pub fn rewrite_node_references(src: &str, from_name: &str, to_name: &str) -> String {
    todo!("{src} {from_name} {to_name}")
}
