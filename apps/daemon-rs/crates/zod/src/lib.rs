//! zod 3.25 (the v3 API) at run time, over `serde_json::Value`, and `zod-to-json-schema`.
//!
//! ```
//! use zod::z;
//! zod::schema! {
//!     /// `const taskSchema = z.object({ … }).strict()`
//!     pub static TASK_SCHEMA = z::object([
//!         ("title", z::string().trim().min(1).message("a title is needed").max(200)),
//!         ("retries", z::number().int().min(0).default(3)),
//!         ("kind", z::enum_(["once", "daily"]).optional()),
//!         ("tag", z::string().refine(|v| !v.str().contains(' '), "no spaces").nullable()),
//!     ])
//!     .strict();
//! }
//! let task = TASK_SCHEMA.parse(&serde_json::json!({ "title": " x ", "tag": null })).unwrap();
//! assert_eq!(task, serde_json::json!({ "title": "x", "retries": 3, "tag": null }));
//! let error = TASK_SCHEMA.safe_parse(&serde_json::json!({ "title": "", "tag": null })).unwrap_err();
//! assert_eq!(error.issues[0].path_join("."), "title");
//! assert_eq!(error.issues[0].message, "a title is needed");
//! ```
//!
//! How TypeScript maps:
//! - Methods keep their names in snake case; `z.enum` is `z::enum_`. A message argument of a check is `.message("…")` right
//!   after it; `.refine` takes its message as in zod. A constructor's params object is `.params(ZodParams { … })`.
//! - `z.record(key, value)` is `z::record`, `z.record(value)` is `z::record_of`.
//! - A TS `const` schema is a static of `schema!`: one schema object per thread, dereferenced and cloned like a `Schema`.
//!   Its identity shows in JSON Schema (`$ref`), so do not turn it into a function.
//! - `undefined` is `None`: a missing object key, `Option<&Value>` as input, `Val(None)` in closures. An object field that
//!   comes out `undefined` is absent from the parsed object, and an array item `null`: what `JSON.stringify` writes. So
//!   `z.intersection` takes such a field for a missing one, where zod refuses a key that is `undefined` on one side only.
//! - `safe_parse` returns `Result<Value, ZodError>`; `parse` throws the `ZodError` as an `rt::Error` (`downcast_ref`).
//!   Where TS awaits `safeParseAsync`, use `safe_parse_async`: its issues come in another order.
//! - `NaN` and infinities do not exist in a `Value`: a coerced number that is infinite, and that no check refuses, is `null`.
mod error;
mod formats;
mod json_schema;
pub mod mcp;
mod parse;
mod parse_async;
mod schema;
mod val;
pub mod z;

pub use error::{ErrorMap, ErrorMapCtx, FlattenedError, IssueData, PathSegment, ZodError, ZodIssue, ZodIssueCode, default_error_map, path_join, set_error_map};
pub use json_schema::{JsonSchemaOptions, PipeStrategy, RefStrategy, zod_to_json_schema};
pub use schema::{CatchCtx, DatetimeOptions, IpVersion, ParseParams, RefineMessage, RefinementCtx, Schema, UnknownKeys, ZodParams, ZodRawShape, ZodTypeAny};
pub use val::{Input, NEVER, Never, Num, UNDEFINED, Val};

/// Declares module-level schemas (`const fooSchema = …`): `schema! { pub static FOO_SCHEMA = z::string(); }`. Built at
/// the first use, once per thread; `FOO_SCHEMA.parse(…)`, `FOO_SCHEMA.optional()`, `FOO_SCHEMA.clone()` work directly.
#[macro_export]
macro_rules! schema {
    ($($(#[$meta:meta])* $vis:vis static $name:ident = $schema:expr;)*) => {$(
        $(#[$meta])*
        $vis static $name: $crate::StaticSchema = {
            ::std::thread_local! { static SCHEMA: &'static $crate::Schema = ::std::boxed::Box::leak(::std::boxed::Box::new($schema)); }
            $crate::StaticSchema::new(&SCHEMA)
        };
    )*};
}
/// A schema declared by `schema!`; derefs to the `Schema`.
pub struct StaticSchema(&'static std::thread::LocalKey<&'static Schema>);
impl StaticSchema {
    #[doc(hidden)]
    pub const fn new(key: &'static std::thread::LocalKey<&'static Schema>) -> Self {
        Self(key)
    }
}
impl std::ops::Deref for StaticSchema {
    type Target = Schema;
    fn deref(&self) -> &Schema {
        self.0.with(|schema| *schema)
    }
}
