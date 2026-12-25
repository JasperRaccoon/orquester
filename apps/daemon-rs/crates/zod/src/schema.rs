//! `Schema`: every zod type as one cheap-to-clone value, and the methods that derive a new one from it.
use crate::error::{ErrorMap, ErrorMapCtx, IssueData, PathSegment, ZodError, ZodIssue, ZodIssueCode, make_issue};
use crate::val::{Input, Num, Val};
use crate::z;
use indexmap::IndexMap;
use rt::Regex;
use rt::json::{self, Map, Value};
use serde::de::DeserializeOwned;
use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

/// `z.ZodRawShape`: the fields of an object, in order. Built with `z::shape([("a", z::string())])`.
pub type ZodRawShape = IndexMap<String, Schema>;

/// `z.ZodType` / `z.ZodTypeAny`: any schema. Immutable; a clone is the same schema (a reference count).
///
/// A method that this kind of schema does not have in zod (`.email()` on a number) panics where it is called, when the
/// schema is built, as TS would throw a `TypeError` at module load.
#[derive(Clone)]
pub struct Schema(pub(crate) Rc<Def>);
/// `z.ZodTypeAny`.
pub type ZodTypeAny = Schema;

#[derive(Clone)]
pub(crate) struct Def {
    pub kind: Kind,
    pub description: Option<Rc<str>>,
    pub error_map: Option<ErrorMap>,
}

#[derive(Clone)]
pub(crate) enum Kind {
    String { checks: Vec<Check<StringCheck>>, coerce: bool },
    Number { checks: Vec<Check<NumberCheck>>, coerce: bool },
    Boolean { coerce: bool },
    Undefined,
    Null,
    Any,
    Unknown,
    Never,
    Void,
    Array(ArrayDef),
    Object(ObjectDef),
    Union(Rc<[Schema]>),
    DiscriminatedUnion(Rc<DiscriminatedDef>),
    Intersection(Schema, Schema),
    Tuple { items: Rc<[Schema]>, rest: Option<Schema> },
    Record { key: Schema, value: Schema },
    Lazy(Rc<dyn Fn() -> Schema>),
    Literal(Option<Value>),
    Enum(Rc<[String]>),
    NativeEnum(Rc<Map<String, Value>>),
    Effects(Schema, Effect),
    Optional(Schema),
    Nullable(Schema),
    Default(Schema, Rc<dyn Fn() -> Val>),
    Catch(Schema, Rc<dyn Fn(CatchCtx) -> Val>),
    Branded(Schema),
    Pipeline(Schema, Schema),
    Readonly(Schema),
    /// `objectFromShape({})` of the MCP SDK: a zod 4 (mini) object without fields.
    EmptyV4,
}

#[derive(Clone)]
pub(crate) struct Check<K> {
    pub kind: K,
    pub message: Option<Rc<str>>,
}
#[derive(Clone)]
pub(crate) enum StringCheck {
    Min(f64),
    Max(f64),
    Length(f64),
    Format(Format),
    Regex(Rc<Regex>),
    Includes(Rc<str>, Option<usize>),
    StartsWith(Rc<str>),
    EndsWith(Rc<str>),
    Trim,
    ToLowerCase,
    ToUpperCase,
}
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Format {
    Email,
    Url,
    Emoji,
    Uuid,
    Nanoid,
    Cuid,
    Cuid2,
    Ulid,
    Base64,
    Base64url,
    Jwt(Option<Rc<str>>),
    Ip(Option<IpVersion>),
    Cidr(Option<IpVersion>),
    Datetime { precision: Option<u32>, offset: bool, local: bool },
    Date,
    Time { precision: Option<u32> },
    Duration,
}
#[derive(Clone)]
pub(crate) enum NumberCheck {
    Int,
    Min { value: f64, inclusive: bool },
    Max { value: f64, inclusive: bool },
    MultipleOf(f64),
    Finite,
}
/// `version` of `.ip()` and `.cidr()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpVersion {
    V4,
    V6,
}
/// The options of `.datetime()`; `Default` is `.datetime()`.
#[derive(Clone, Copy, Debug, Default)]
pub struct DatetimeOptions {
    /// Digits of the fraction, exactly; `Some(0)` allows none.
    pub precision: Option<u32>,
    /// Allows `+02:00`, not only `Z`.
    pub offset: bool,
    /// Allows no zone at all.
    pub local: bool,
}

#[derive(Clone)]
pub(crate) struct ArrayDef {
    pub item: Schema,
    pub min: Option<Check<f64>>,
    pub max: Option<Check<f64>>,
    pub exact: Option<Check<f64>>,
    pub last: Limit,
}
#[derive(Clone, Copy)]
pub(crate) enum Limit {
    None,
    Min,
    Max,
    Exact,
}
#[derive(Clone)]
pub(crate) struct ObjectDef {
    pub shape: Rc<ZodRawShape>,
    pub unknown_keys: UnknownKeys,
    /// `None` is `ZodNever`.
    pub catchall: Option<Schema>,
}
/// What an object does with keys its shape does not name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnknownKeys {
    Strip,
    Strict,
    Passthrough,
}
pub(crate) struct DiscriminatedDef {
    pub discriminator: Rc<str>,
    pub options: Vec<Schema>,
    /// Discriminator value (`None`: undefined) → index into `options`.
    pub map: Vec<(Option<Value>, usize)>,
}

#[derive(Clone)]
pub(crate) enum Effect {
    Refinement(Rc<dyn Fn(&Val, &RefinementCtx)>),
    Transform(Rc<dyn Fn(Val, &RefinementCtx) -> Val>),
    Preprocess(Rc<dyn Fn(Val, &RefinementCtx) -> Val>),
}

/// What `.catch_fn` gets: the error swallowed and the input that caused it.
pub struct CatchCtx {
    pub error: ZodError,
    pub input: Val,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Status {
    Valid,
    Dirty,
    Aborted,
}
/// The `ctx` of `.super_refine`, `.transform_ctx` and `preprocess_ctx`.
pub struct RefinementCtx<'a> {
    pub(crate) issues: &'a RefCell<Vec<ZodIssue>>,
    pub(crate) path: Vec<PathSegment>,
    pub(crate) data: Option<&'a Value>,
    pub(crate) error_map: Option<&'a ErrorMap>,
    pub(crate) contextual: Option<&'a ErrorMap>,
    pub(crate) status: Cell<Status>,
}
impl RefinementCtx<'_> {
    /// `ctx.addIssue({...})`: the parse fails; with `fatal` the refinements after this one do not run.
    pub fn add_issue(&self, issue: IssueData) {
        let fatal = issue.raw.get("fatal").is_some_and(json::truthy);
        let issue = make_issue(issue, self.path.clone(), self.data, self.error_map, self.contextual);
        self.issues.borrow_mut().push(issue);
        self.status.set(if fatal || self.status.get() == Status::Aborted { Status::Aborted } else { Status::Dirty });
    }
    /// `ctx.path`: where the value being refined sits in the input.
    pub fn path(&self) -> &[PathSegment] {
        &self.path
    }
}

/// The message argument of `.refine(check, message)`: a string, `()` for none, or an `IssueData` for `{ message, path, params }`.
pub struct RefineMessage(IssueData);
impl From<&str> for RefineMessage {
    fn from(message: &str) -> Self {
        Self(IssueData::custom(message))
    }
}
impl From<String> for RefineMessage {
    fn from(message: String) -> Self {
        Self(IssueData::custom(message))
    }
}
impl From<()> for RefineMessage {
    fn from(_: ()) -> Self {
        Self(IssueData::new(ZodIssueCode::Custom).opt_message(None))
    }
}
impl From<IssueData> for RefineMessage {
    fn from(issue: IssueData) -> Self {
        Self(issue)
    }
}

/// The params object of a constructor: `z.string({ required_error, … })` is `z::string().params(ZodParams { … })`.
#[derive(Clone, Default)]
pub struct ZodParams {
    /// Excludes the two `*_error` texts.
    pub error_map: Option<ErrorMap>,
    /// For a value of another type.
    pub invalid_type_error: Option<String>,
    /// For a missing value.
    pub required_error: Option<String>,
    /// For both, and for a value outside an enum.
    pub message: Option<String>,
    pub description: Option<String>,
}

/// The options of `parse_with` and `safe_parse_with`.
#[derive(Clone, Default)]
pub struct ParseParams {
    /// Prefix of every issue's path.
    pub path: Vec<PathSegment>,
    /// `errorMap`: has the last word on every message.
    pub error_map: Option<ErrorMap>,
}

impl From<Kind> for Schema {
    fn from(kind: Kind) -> Self {
        Schema(Rc::new(Def { kind, description: None, error_map: None }))
    }
}

/// Construction.
impl Schema {
    /// `{ ...this._def, …kind }`: keeps the description and the error map.
    fn derive(&self, kind: Kind) -> Schema {
        Schema(Rc::new(Def { kind, description: self.0.description.clone(), error_map: self.0.error_map.clone() }))
    }
    #[track_caller]
    fn wrong(&self, method: &str) -> ! {
        panic!("TypeError: schema.{method} is not a function ({})", self.type_name())
    }
    #[track_caller]
    fn string_check(&self, method: &str, check: StringCheck) -> Schema {
        let Kind::String { checks, coerce } = &self.0.kind else { self.wrong(method) };
        let mut checks = checks.clone();
        checks.push(Check { kind: check, message: None });
        self.derive(Kind::String { checks, coerce: *coerce })
    }
    #[track_caller]
    fn number_check(&self, method: &str, check: NumberCheck) -> Schema {
        let Kind::Number { checks, coerce } = &self.0.kind else { self.wrong(method) };
        let mut checks = checks.clone();
        checks.push(Check { kind: check, message: None });
        self.derive(Kind::Number { checks, coerce: *coerce })
    }
    #[track_caller]
    fn object_def(&self, method: &str) -> &ObjectDef {
        match &self.0.kind {
            Kind::Object(def) => def,
            _ => self.wrong(method),
        }
    }
    fn with_shape(&self, def: &ObjectDef, shape: ZodRawShape) -> Schema {
        self.derive(Kind::Object(ObjectDef { shape: Rc::new(ordered(shape)), ..def.clone() }))
    }

    /// The message of the check before it: `z.string().min(1, "x")` is `z::string().min(1).message("x")`. Also after an
    /// array's `.min/.max/.length/.nonempty`, and after `.strict()` for `.strict("x")`.
    #[track_caller]
    pub fn message(&self, message: impl Into<String>) -> Schema {
        let message: Rc<str> = message.into().into();
        let mut kind = self.0.kind.clone();
        match &mut kind {
            Kind::String { checks, .. } if !checks.is_empty() => {
                if let Some(check) = checks.last_mut() {
                    check.message = Some(message);
                }
            }
            Kind::Number { checks, .. } if !checks.is_empty() => {
                let n = checks.len();
                // `.safe("x")` is two checks with one message.
                let safe = n > 1
                    && matches!(checks[n - 1].kind, NumberCheck::Max { value, .. } if value == MAX_SAFE)
                    && matches!(checks[n - 2].kind, NumberCheck::Min { value, .. } if value == -MAX_SAFE);
                checks[n - if safe { 2 } else { 1 }..].iter_mut().for_each(|c| c.message = Some(message.clone()));
            }
            Kind::Array(ArrayDef { min: Some(c), last: Limit::Min, .. })
            | Kind::Array(ArrayDef { max: Some(c), last: Limit::Max, .. })
            | Kind::Array(ArrayDef { exact: Some(c), last: Limit::Exact, .. }) => c.message = Some(message),
            Kind::Object(ObjectDef { unknown_keys: UnknownKeys::Strict, .. }) => {
                let inner = self.0.error_map.clone();
                let map: ErrorMap = Rc::new(move |issue, ctx| match issue.code {
                    ZodIssueCode::UnrecognizedKeys => message.to_string(),
                    _ => inner.as_ref().map_or_else(|| ctx.default_error.to_string(), |m| m(issue, ctx)),
                });
                return Schema(Rc::new(Def { kind, description: self.0.description.clone(), error_map: Some(map) }));
            }
            _ => panic!("schema.message(): no check before it ({})", self.type_name()),
        }
        self.derive(kind)
    }
    /// The params object of the constructor: call it right after the constructor.
    pub fn params(&self, params: ZodParams) -> Schema {
        let ZodParams { error_map, invalid_type_error, required_error, message, description } = params;
        if error_map.is_some() && (invalid_type_error.is_some() || required_error.is_some()) {
            panic!("Can't use \"invalid_type_error\" or \"required_error\" in conjunction with custom error map.");
        }
        let map = error_map.unwrap_or_else(|| {
            Rc::new(move |issue: &ZodIssue, ctx: &ErrorMapCtx| {
                let own = match issue.code {
                    ZodIssueCode::InvalidEnumValue => message.as_ref(),
                    _ if ctx.data.is_none() => message.as_ref().or(required_error.as_ref()),
                    ZodIssueCode::InvalidType => message.as_ref().or(invalid_type_error.as_ref()),
                    _ => None,
                };
                own.map_or(ctx.default_error, |m| m).to_string()
            })
        });
        Schema(Rc::new(Def { kind: self.0.kind.clone(), description: description.map(Into::into), error_map: Some(map) }))
    }
    /// `.describe(text)`.
    pub fn describe(&self, description: impl Into<String>) -> Schema {
        let description = Some(description.into().into());
        Schema(Rc::new(Def { kind: self.0.kind.clone(), description, error_map: self.0.error_map.clone() }))
    }

    /// `.optional()`: accepts a missing value.
    pub fn optional(&self) -> Schema {
        self.derive(Kind::Optional(self.clone()))
    }
    /// `.nullable()`: accepts `null`.
    pub fn nullable(&self) -> Schema {
        self.derive(Kind::Nullable(self.clone()))
    }
    /// `.nullish()`: accepts `null` and a missing value.
    pub fn nullish(&self) -> Schema {
        self.nullable().optional()
    }
    /// `.default(value)`: a missing value becomes `value`, which is then parsed.
    pub fn default(&self, value: impl Into<Val>) -> Schema {
        let value = value.into();
        self.default_fn(move || value.clone())
    }
    /// `.default(() => value)`.
    pub fn default_fn<R: Into<Val>>(&self, value: impl Fn() -> R + 'static) -> Schema {
        self.derive(Kind::Default(self.clone(), Rc::new(move || value().into())))
    }
    /// `.catch(value)`: anything invalid becomes `value`, unparsed. `.catch(undefined)` is `.catch(UNDEFINED)`.
    pub fn catch(&self, value: impl Into<Val>) -> Schema {
        let value = value.into();
        self.catch_fn(move |_| value.clone())
    }
    /// `.catch(({ error, input }) => value)`.
    pub fn catch_fn<R: Into<Val>>(&self, value: impl Fn(CatchCtx) -> R + 'static) -> Schema {
        self.derive(Kind::Catch(self.clone(), Rc::new(move |ctx| value(ctx).into())))
    }
    /// `.array()`: `z.array(this)`.
    pub fn array(&self) -> Schema {
        z::array(self.clone())
    }
    /// `.or(other)`.
    pub fn or(&self, other: Schema) -> Schema {
        self.derive(Kind::Union([self.clone(), other].into()))
    }
    /// `.and(other)`.
    pub fn and(&self, other: Schema) -> Schema {
        self.derive(Kind::Intersection(self.clone(), other))
    }
    /// `.pipe(target)`: the output of this one is the input of `target`.
    pub fn pipe(&self, target: Schema) -> Schema {
        Kind::Pipeline(self.clone(), target).into()
    }
    /// `.brand()`.
    pub fn brand(&self) -> Schema {
        self.derive(Kind::Branded(self.clone()))
    }
    /// `.readonly()`.
    pub fn readonly(&self) -> Schema {
        Kind::Readonly(self.clone()).into()
    }

    /// `.refine(check, message)`: `message` is a string, `()` for zod's "Invalid input", or an `IssueData`.
    ///
    /// `check` may see `undefined` (after `.optional()`) and runs even when an earlier check of the value failed.
    pub fn refine(&self, check: impl Fn(&Val) -> bool + 'static, message: impl Into<RefineMessage>) -> Schema {
        let RefineMessage(issue) = message.into();
        self.refine_with(check, move |_| RefineMessage(issue.clone()))
    }
    /// `.refine(check, (value) => message)`.
    pub fn refine_with<M: Into<RefineMessage>>(&self, check: impl Fn(&Val) -> bool + 'static, message: impl Fn(&Val) -> M + 'static) -> Schema {
        self.super_refine(move |v, ctx| {
            if !check(v) {
                ctx.add_issue(message(v).into().0);
            }
        })
    }
    /// `.superRefine((value, ctx) => { ctx.addIssue(…) })`.
    pub fn super_refine(&self, refinement: impl Fn(&Val, &RefinementCtx) + 'static) -> Schema {
        Kind::Effects(self.clone(), Effect::Refinement(Rc::new(refinement))).into()
    }
    /// `.transform((value) => …)`: runs only on a value without issues. Return `UNDEFINED`, or `None`, for `undefined`.
    pub fn transform<R: Into<Val>>(&self, transform: impl Fn(Val) -> R + 'static) -> Schema {
        self.transform_ctx(move |v, _| transform(v))
    }
    /// `.transform((value, ctx) => …)`: `ctx.add_issue(…)`, then `return NEVER.into()`.
    pub fn transform_ctx<R: Into<Val>>(&self, transform: impl Fn(Val, &RefinementCtx) -> R + 'static) -> Schema {
        self.derive(Kind::Effects(self.clone(), Effect::Transform(Rc::new(move |v, ctx| transform(v, ctx).into()))))
    }
}
const MAX_SAFE: f64 = 9007199254740991.0;

/// Limits shared by strings, numbers and arrays.
impl Schema {
    #[track_caller]
    fn limit(&self, method: &str, value: f64) -> Schema {
        let at = || Some(Check { kind: value, message: None });
        match (&self.0.kind, method) {
            (Kind::String { .. }, "min") => self.string_check(method, StringCheck::Min(value)),
            (Kind::String { .. }, "max") => self.string_check(method, StringCheck::Max(value)),
            (Kind::String { .. }, _) => self.string_check(method, StringCheck::Length(value)),
            (Kind::Number { .. }, "min") => self.gte(value),
            (Kind::Number { .. }, "max") => self.lte(value),
            (Kind::Array(def), "min") => self.derive(Kind::Array(ArrayDef { min: at(), last: Limit::Min, ..def.clone() })),
            (Kind::Array(def), "max") => self.derive(Kind::Array(ArrayDef { max: at(), last: Limit::Max, ..def.clone() })),
            (Kind::Array(def), "length") => self.derive(Kind::Array(ArrayDef { exact: at(), last: Limit::Exact, ..def.clone() })),
            _ => self.wrong(method),
        }
    }
    /// `.min(n)`: UTF-16 units of a string, the value of a number, items of an array.
    #[track_caller]
    pub fn min(&self, n: impl Num) -> Schema {
        self.limit("min", n.f64())
    }
    /// `.max(n)`: UTF-16 units of a string, the value of a number, items of an array.
    #[track_caller]
    pub fn max(&self, n: impl Num) -> Schema {
        self.limit("max", n.f64())
    }
    /// `.length(n)`: exactly `n` UTF-16 units or items.
    #[track_caller]
    pub fn length(&self, n: impl Num) -> Schema {
        self.limit("length", n.f64())
    }
    /// `.nonempty()`: `.min(1)`.
    #[track_caller]
    pub fn nonempty(&self) -> Schema {
        self.limit("min", 1.0)
    }
}

/// Strings. Checks run in the order written, `trim` and the case changes among them.
impl Schema {
    /// `.regex(re)`: `rt::re!(r"^a")` or a `&Regex`.
    #[track_caller]
    pub fn regex(&self, regex: &Regex) -> Schema {
        self.string_check("regex", StringCheck::Regex(Rc::new(regex.clone())))
    }
    /// `.trim()`: changes the value; the checks after it see the trimmed text.
    #[track_caller]
    pub fn trim(&self) -> Schema {
        self.string_check("trim", StringCheck::Trim)
    }
    /// `.toLowerCase()`.
    #[track_caller]
    pub fn to_lower_case(&self) -> Schema {
        self.string_check("toLowerCase", StringCheck::ToLowerCase)
    }
    /// `.toUpperCase()`.
    #[track_caller]
    pub fn to_upper_case(&self) -> Schema {
        self.string_check("toUpperCase", StringCheck::ToUpperCase)
    }
    /// `.includes(part)`.
    #[track_caller]
    pub fn includes(&self, part: &str) -> Schema {
        self.string_check("includes", StringCheck::Includes(part.into(), None))
    }
    /// `.includes(part, { position })`.
    #[track_caller]
    pub fn includes_from(&self, part: &str, position: usize) -> Schema {
        self.string_check("includes", StringCheck::Includes(part.into(), Some(position)))
    }
    /// `.startsWith(part)`.
    #[track_caller]
    pub fn starts_with(&self, part: &str) -> Schema {
        self.string_check("startsWith", StringCheck::StartsWith(part.into()))
    }
    /// `.endsWith(part)`.
    #[track_caller]
    pub fn ends_with(&self, part: &str) -> Schema {
        self.string_check("endsWith", StringCheck::EndsWith(part.into()))
    }
    #[track_caller]
    fn format(&self, method: &str, format: Format) -> Schema {
        self.string_check(method, StringCheck::Format(format))
    }
    /// `.email()`.
    #[track_caller]
    pub fn email(&self) -> Schema {
        self.format("email", Format::Email)
    }
    /// `.url()`: whatever `new URL(text)` accepts.
    #[track_caller]
    pub fn url(&self) -> Schema {
        self.format("url", Format::Url)
    }
    /// `.emoji()`.
    #[track_caller]
    pub fn emoji(&self) -> Schema {
        self.format("emoji", Format::Emoji)
    }
    /// `.uuid()`: any version.
    #[track_caller]
    pub fn uuid(&self) -> Schema {
        self.format("uuid", Format::Uuid)
    }
    /// `.nanoid()`.
    #[track_caller]
    pub fn nanoid(&self) -> Schema {
        self.format("nanoid", Format::Nanoid)
    }
    /// `.cuid()`.
    #[track_caller]
    pub fn cuid(&self) -> Schema {
        self.format("cuid", Format::Cuid)
    }
    /// `.cuid2()`.
    #[track_caller]
    pub fn cuid2(&self) -> Schema {
        self.format("cuid2", Format::Cuid2)
    }
    /// `.ulid()`.
    #[track_caller]
    pub fn ulid(&self) -> Schema {
        self.format("ulid", Format::Ulid)
    }
    /// `.base64()`.
    #[track_caller]
    pub fn base64(&self) -> Schema {
        self.format("base64", Format::Base64)
    }
    /// `.base64url()`.
    #[track_caller]
    pub fn base64url(&self) -> Schema {
        self.format("base64url", Format::Base64url)
    }
    /// `.jwt()`, or `.jwt({ alg })`.
    #[track_caller]
    pub fn jwt(&self, alg: Option<&str>) -> Schema {
        self.format("jwt", Format::Jwt(alg.map(Into::into)))
    }
    /// `.ip()`, or `.ip({ version })`.
    #[track_caller]
    pub fn ip(&self, version: Option<IpVersion>) -> Schema {
        self.format("ip", Format::Ip(version))
    }
    /// `.cidr()`, or `.cidr({ version })`.
    #[track_caller]
    pub fn cidr(&self, version: Option<IpVersion>) -> Schema {
        self.format("cidr", Format::Cidr(version))
    }
    /// `.datetime()`: ISO, any fraction, `Z` only.
    #[track_caller]
    pub fn datetime(&self) -> Schema {
        self.datetime_with(DatetimeOptions::default())
    }
    /// `.datetime({ precision, offset, local })`.
    #[track_caller]
    pub fn datetime_with(&self, options: DatetimeOptions) -> Schema {
        let DatetimeOptions { precision, offset, local } = options;
        self.format("datetime", Format::Datetime { precision, offset, local })
    }
    /// `.date()`: `YYYY-MM-DD`, a day that exists.
    #[track_caller]
    pub fn date(&self) -> Schema {
        self.format("date", Format::Date)
    }
    /// `.time()`, or `.time({ precision })`.
    #[track_caller]
    pub fn time(&self, precision: Option<u32>) -> Schema {
        self.format("time", Format::Time { precision })
    }
    /// `.duration()`: ISO 8601.
    #[track_caller]
    pub fn duration(&self) -> Schema {
        self.format("duration", Format::Duration)
    }
}

/// Numbers.
impl Schema {
    /// `.int()`.
    #[track_caller]
    pub fn int(&self) -> Schema {
        self.number_check("int", NumberCheck::Int)
    }
    /// `.gte(n)`, the same as `.min(n)`.
    #[track_caller]
    pub fn gte(&self, n: impl Num) -> Schema {
        self.number_check("gte", NumberCheck::Min { value: n.f64(), inclusive: true })
    }
    /// `.gt(n)`.
    #[track_caller]
    pub fn gt(&self, n: impl Num) -> Schema {
        self.number_check("gt", NumberCheck::Min { value: n.f64(), inclusive: false })
    }
    /// `.lte(n)`, the same as `.max(n)`.
    #[track_caller]
    pub fn lte(&self, n: impl Num) -> Schema {
        self.number_check("lte", NumberCheck::Max { value: n.f64(), inclusive: true })
    }
    /// `.lt(n)`.
    #[track_caller]
    pub fn lt(&self, n: impl Num) -> Schema {
        self.number_check("lt", NumberCheck::Max { value: n.f64(), inclusive: false })
    }
    /// `.positive()`: above 0.
    #[track_caller]
    pub fn positive(&self) -> Schema {
        self.gt(0)
    }
    /// `.negative()`: below 0.
    #[track_caller]
    pub fn negative(&self) -> Schema {
        self.lt(0)
    }
    /// `.nonnegative()`: 0 or more.
    #[track_caller]
    pub fn nonnegative(&self) -> Schema {
        self.gte(0)
    }
    /// `.nonpositive()`: 0 or less.
    #[track_caller]
    pub fn nonpositive(&self) -> Schema {
        self.lte(0)
    }
    /// `.multipleOf(n)`, `.step(n)`.
    #[track_caller]
    pub fn multiple_of(&self, n: impl Num) -> Schema {
        self.number_check("multipleOf", NumberCheck::MultipleOf(n.f64()))
    }
    /// `.finite()`.
    #[track_caller]
    pub fn finite(&self) -> Schema {
        self.number_check("finite", NumberCheck::Finite)
    }
    /// `.safe()`: between `MIN_SAFE_INTEGER` and `MAX_SAFE_INTEGER`.
    #[track_caller]
    pub fn safe(&self) -> Schema {
        self.gte(-MAX_SAFE).lte(MAX_SAFE)
    }
}

/// Objects, tuples and enums.
impl Schema {
    #[track_caller]
    fn unknown_keys_as(&self, method: &str, unknown_keys: UnknownKeys) -> Schema {
        self.derive(Kind::Object(ObjectDef { unknown_keys, ..self.object_def(method).clone() }))
    }
    /// `.strict()`: an unknown key is an issue.
    #[track_caller]
    pub fn strict(&self) -> Schema {
        self.unknown_keys_as("strict", UnknownKeys::Strict)
    }
    /// `.strip()`: unknown keys are dropped (the default).
    #[track_caller]
    pub fn strip(&self) -> Schema {
        self.unknown_keys_as("strip", UnknownKeys::Strip)
    }
    /// `.passthrough()`: unknown keys are kept, after the known ones.
    #[track_caller]
    pub fn passthrough(&self) -> Schema {
        self.unknown_keys_as("passthrough", UnknownKeys::Passthrough)
    }
    /// `.catchall(schema)`: unknown keys are parsed with it.
    #[track_caller]
    pub fn catchall(&self, schema: Schema) -> Schema {
        let catchall = (!matches!(schema.0.kind, Kind::Never)).then_some(schema);
        self.derive(Kind::Object(ObjectDef { catchall, ..self.object_def("catchall").clone() }))
    }
    /// `.extend({ … })`: a field already there is replaced in its place.
    #[track_caller]
    pub fn extend<K: AsRef<str>>(&self, fields: impl IntoIterator<Item = (K, Schema)>) -> Schema {
        let def = self.object_def("extend");
        let mut shape = (*def.shape).clone();
        shape.extend(fields.into_iter().map(|(k, s)| (k.as_ref().to_string(), s)));
        self.with_shape(def, shape)
    }
    /// `.merge(other)`: `other`'s fields, unknown-key policy and catchall win; the description goes.
    #[track_caller]
    pub fn merge(&self, other: &Schema) -> Schema {
        let (mine, theirs) = (self.object_def("merge"), other.object_def("merge"));
        let mut shape = (*mine.shape).clone();
        shape.extend(theirs.shape.iter().map(|(k, s)| (k.clone(), s.clone())));
        Kind::Object(ObjectDef { shape: Rc::new(ordered(shape)), ..theirs.clone() }).into()
    }
    /// `.pick({ a: true, b: true })`: the fields named, in the order named.
    #[track_caller]
    pub fn pick<K: AsRef<str>>(&self, keys: impl IntoIterator<Item = K>) -> Schema {
        let def = self.object_def("pick");
        let picked = keys.into_iter().filter_map(|k| def.shape.get_key_value(k.as_ref()));
        self.with_shape(def, picked.map(|(k, s)| (k.clone(), s.clone())).collect())
    }
    #[track_caller]
    fn map_shape<K: AsRef<str>>(&self, method: &str, keys: Option<Vec<K>>, f: impl Fn(&Schema) -> Option<Schema>) -> Schema {
        let def = self.object_def(method);
        let named = |k: &str| keys.as_ref().is_none_or(|keys| keys.iter().any(|x| x.as_ref() == k));
        let fields = def.shape.iter().filter_map(|(k, s)| Some((k.clone(), if named(k) { f(s)? } else { s.clone() })));
        self.with_shape(def, fields.collect())
    }
    /// `.omit({ a: true })`: every field but those named.
    #[track_caller]
    pub fn omit<K: AsRef<str>>(&self, keys: impl IntoIterator<Item = K>) -> Schema {
        self.map_shape("omit", Some(keys.into_iter().collect()), |_| None)
    }
    /// `.partial()`: every field optional.
    #[track_caller]
    pub fn partial(&self) -> Schema {
        self.map_shape("partial", None::<Vec<&str>>, |s| Some(s.optional()))
    }
    /// `.partial({ a: true })`: the fields named become optional.
    #[track_caller]
    pub fn partial_of<K: AsRef<str>>(&self, keys: impl IntoIterator<Item = K>) -> Schema {
        self.map_shape("partial", Some(keys.into_iter().collect()), |s| Some(s.optional()))
    }
    /// `.required()`: no field optional.
    #[track_caller]
    pub fn required(&self) -> Schema {
        self.map_shape("required", None::<Vec<&str>>, |s| Some(not_optional(s)))
    }
    /// `.required({ a: true })`: the fields named stop being optional.
    #[track_caller]
    pub fn required_of<K: AsRef<str>>(&self, keys: impl IntoIterator<Item = K>) -> Schema {
        self.map_shape("required", Some(keys.into_iter().collect()), |s| Some(not_optional(s)))
    }
    /// `.keyof()`: an enum of the field names.
    #[track_caller]
    pub fn keyof(&self) -> Schema {
        z::enum_(self.object_def("keyof").shape.keys())
    }
    /// `tuple.rest(schema)`: the items after the listed ones.
    #[track_caller]
    pub fn rest(&self, schema: Schema) -> Schema {
        let Kind::Tuple { items, .. } = &self.0.kind else { self.wrong("rest") };
        self.derive(Kind::Tuple { items: items.clone(), rest: Some(schema) })
    }
    /// `enum.extract([…])`.
    #[track_caller]
    pub fn extract<K: AsRef<str>>(&self, values: impl IntoIterator<Item = K>) -> Schema {
        let Kind::Enum(_) = &self.0.kind else { self.wrong("extract") };
        self.derive(Kind::Enum(values.into_iter().map(|v| v.as_ref().to_string()).collect()))
    }
    /// `enum.exclude([…])`.
    #[track_caller]
    pub fn exclude<K: AsRef<str>>(&self, values: impl IntoIterator<Item = K>) -> Schema {
        let Kind::Enum(all) = &self.0.kind else { self.wrong("exclude") };
        let out: Vec<K> = values.into_iter().collect();
        self.derive(Kind::Enum(all.iter().filter(|v| !out.iter().any(|o| o.as_ref() == v.as_str())).cloned().collect()))
    }
}
fn not_optional(schema: &Schema) -> Schema {
    let mut s = schema;
    while let Kind::Optional(inner) = &s.0.kind {
        s = inner;
    }
    s.clone()
}
/// Integer-like field names first, as a JS object lists them.
pub(crate) fn ordered(shape: ZodRawShape) -> ZodRawShape {
    let mut names: Map<String, Value> = shape.keys().map(|k| (k.clone(), Value::Null)).collect();
    json::order_keys(&mut names);
    if names.keys().eq(shape.keys()) {
        return shape;
    }
    names.keys().filter_map(|k| shape.get_key_value(k)).map(|(k, s)| (k.clone(), s.clone())).collect()
}

/// Reading a schema.
impl Schema {
    /// `schema._def.typeName`: `"ZodString"`, `"ZodObject"`, …
    pub fn type_name(&self) -> &'static str {
        match &self.0.kind {
            Kind::String { .. } => "ZodString",
            Kind::Number { .. } => "ZodNumber",
            Kind::Boolean { .. } => "ZodBoolean",
            Kind::Undefined => "ZodUndefined",
            Kind::Null => "ZodNull",
            Kind::Any => "ZodAny",
            Kind::Unknown => "ZodUnknown",
            Kind::Never => "ZodNever",
            Kind::Void => "ZodVoid",
            Kind::Array(_) => "ZodArray",
            Kind::Object(_) | Kind::EmptyV4 => "ZodObject",
            Kind::Union(_) => "ZodUnion",
            Kind::DiscriminatedUnion(_) => "ZodDiscriminatedUnion",
            Kind::Intersection(..) => "ZodIntersection",
            Kind::Tuple { .. } => "ZodTuple",
            Kind::Record { .. } => "ZodRecord",
            Kind::Lazy(_) => "ZodLazy",
            Kind::Literal(_) => "ZodLiteral",
            Kind::Enum(_) => "ZodEnum",
            Kind::NativeEnum(_) => "ZodNativeEnum",
            Kind::Effects(..) => "ZodEffects",
            Kind::Optional(_) => "ZodOptional",
            Kind::Nullable(_) => "ZodNullable",
            Kind::Default(..) => "ZodDefault",
            Kind::Catch(..) => "ZodCatch",
            Kind::Branded(_) => "ZodBranded",
            Kind::Pipeline(..) => "ZodPipeline",
            Kind::Readonly(_) => "ZodReadonly",
        }
    }
    /// `schema.description`.
    pub fn description(&self) -> Option<&str> {
        self.0.description.as_deref()
    }
    /// `a === b` for schemas: the same object, not an equal one.
    pub fn same(&self, other: &Schema) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
    /// `schema.isOptional()`: whether it accepts `undefined`.
    pub fn is_optional(&self) -> bool {
        self.safe_parse_opt(None::<&Value>).is_ok()
    }
    /// `schema.isNullable()`: whether it accepts `null`.
    pub fn is_nullable(&self) -> bool {
        self.safe_parse_opt(&Value::Null).is_ok()
    }
    /// `object.shape`.
    #[track_caller]
    pub fn shape(&self) -> &ZodRawShape {
        &self.object_def("shape").shape
    }
    /// `object.shape[name]`, `None` when there is no such field or this is no object.
    pub fn field(&self, name: &str) -> Option<&Schema> {
        match &self.0.kind {
            Kind::Object(def) => def.shape.get(name),
            _ => None,
        }
    }
    /// `object._def.unknownKeys`.
    #[track_caller]
    pub fn unknown_keys(&self) -> UnknownKeys {
        self.object_def("unknownKeys").unknown_keys
    }
    /// The schema wrapped by optional, nullable, branded or readonly (`.unwrap()`), default (`.removeDefault()`), catch
    /// (`.removeCatch()`), or a refinement, transform or preprocess (`.innerType()`).
    #[track_caller]
    pub fn unwrap(&self) -> &Schema {
        match &self.0.kind {
            Kind::Optional(s) | Kind::Nullable(s) | Kind::Branded(s) | Kind::Readonly(s) => s,
            Kind::Default(s, _) | Kind::Catch(s, _) | Kind::Effects(s, _) => s,
            _ => self.wrong("unwrap"),
        }
    }
    /// `array.element`, `record.element` (its value schema).
    #[track_caller]
    pub fn element(&self) -> &Schema {
        match &self.0.kind {
            Kind::Array(def) => &def.item,
            Kind::Record { value, .. } => value,
            _ => self.wrong("element"),
        }
    }
    /// `union.options`, `discriminatedUnion.options`.
    #[track_caller]
    pub fn options(&self) -> &[Schema] {
        match &self.0.kind {
            Kind::Union(options) => options,
            Kind::DiscriminatedUnion(def) => &def.options,
            _ => self.wrong("options"),
        }
    }
    /// `tuple.items`.
    #[track_caller]
    pub fn items(&self) -> &[Schema] {
        match &self.0.kind {
            Kind::Tuple { items, .. } => items,
            _ => self.wrong("items"),
        }
    }
    /// `enum.options` (also `Object.values(enum.enum)`).
    #[track_caller]
    pub fn values(&self) -> &[String] {
        match &self.0.kind {
            Kind::Enum(values) => values,
            _ => self.wrong("options"),
        }
    }
    /// `literal.value`; `None` for `z.literal(undefined)`.
    #[track_caller]
    pub fn value(&self) -> Option<&Value> {
        match &self.0.kind {
            Kind::Literal(value) => value.as_ref(),
            _ => self.wrong("value"),
        }
    }
    /// `string.minLength`, `number.minValue`: the tightest lower limit.
    pub fn min_value(&self) -> Option<f64> {
        self.bounds().0
    }
    /// `string.maxLength`, `number.maxValue`: the tightest upper limit.
    pub fn max_value(&self) -> Option<f64> {
        self.bounds().1
    }
    fn bounds(&self) -> (Option<f64>, Option<f64>) {
        let (mut min, mut max) = (vec![], vec![]);
        match &self.0.kind {
            Kind::String { checks, .. } => checks.iter().for_each(|c| match c.kind {
                StringCheck::Min(n) => min.push(n),
                StringCheck::Max(n) => max.push(n),
                _ => {}
            }),
            Kind::Number { checks, .. } => checks.iter().for_each(|c| match c.kind {
                NumberCheck::Min { value, .. } => min.push(value),
                NumberCheck::Max { value, .. } => max.push(value),
                _ => {}
            }),
            _ => {}
        }
        (min.into_iter().reduce(f64::max), max.into_iter().reduce(f64::min))
    }
}

/// Parsing. The input is `&Value`, or `Option<&Value>` where `None` is `undefined`.
impl Schema {
    /// `schema.parse(data)`: the value, or throws the `ZodError`. An `undefined` result reads as `Null` (`parse_opt` tells).
    pub fn parse<'a>(&self, data: impl Into<Input<'a>>) -> rt::Result<Value> {
        Ok(self.safe_parse(data)?)
    }
    /// `schema.parse(data)`, `None` when the result is `undefined`.
    pub fn parse_opt<'a>(&self, data: impl Into<Input<'a>>) -> rt::Result<Option<Value>> {
        Ok(self.safe_parse_opt(data)?)
    }
    /// `schema.parse(data) as T`: also a `TypeError` when the parsed value does not fit `T`, which is a mistake in `T`.
    pub fn parse_as<'a, T: DeserializeOwned>(&self, data: impl Into<Input<'a>>) -> rt::Result<T> {
        json::from_value(self.parse(data)?)
    }
    /// `schema.parse(data, { path, errorMap })`.
    pub fn parse_with<'a>(&self, data: impl Into<Input<'a>>, params: &ParseParams) -> rt::Result<Value> {
        Ok(self.safe_parse_with(data, params)?.unwrap_or(Value::Null))
    }
    /// `schema.safeParse(data)`: `Ok(data)` for `{ success: true, data }`, `Err(error)` otherwise. An `undefined` result
    /// reads as `Null` (`safe_parse_opt` tells).
    pub fn safe_parse<'a>(&self, data: impl Into<Input<'a>>) -> Result<Value, ZodError> {
        Ok(self.safe_parse_opt(data)?.unwrap_or(Value::Null))
    }
    /// `schema.safeParse(data)`, `Ok(None)` when the result is `undefined`.
    pub fn safe_parse_opt<'a>(&self, data: impl Into<Input<'a>>) -> Result<Option<Value>, ZodError> {
        self.safe_parse_with(data, &ParseParams::default())
    }
    /// `schema.safeParse(data)` with the value as a `T`. A parsed value that does not fit `T` (a mistake in `T`) is
    /// reported as one `custom` issue with serde's text.
    pub fn safe_parse_as<'a, T: DeserializeOwned>(&self, data: impl Into<Input<'a>>) -> Result<T, ZodError> {
        json::from_value(self.safe_parse(data)?).map_err(|e| ZodError::of(IssueData::custom(e.message())))
    }
    /// `schema.safeParse(data, { path, errorMap })`; `Ok(None)` is `undefined`.
    pub fn safe_parse_with<'a>(&self, data: impl Into<Input<'a>>, params: &ParseParams) -> Result<Option<Value>, ZodError> {
        crate::parse::run(self, data.into().0, params)
    }
    /// `schema.parseAsync(data)`. See `safe_parse_async`.
    pub async fn parse_async<'a>(&self, data: impl Into<Input<'a>>) -> rt::Result<Value> {
        Ok(self.safe_parse_async(data).await?)
    }
    /// `schema.safeParseAsync(data)`: never waits. Differs from `safe_parse` in the order of the issues, which zod's
    /// promises decide: those of refinements come after the type errors and `unrecognized_keys`.
    pub async fn safe_parse_async<'a>(&self, data: impl Into<Input<'a>>) -> Result<Value, ZodError> {
        let result = crate::parse_async::run(self, data.into().0.cloned(), &ParseParams::default());
        Ok(result?.unwrap_or(Value::Null))
    }
}
impl fmt::Debug for Schema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.type_name())
    }
}
