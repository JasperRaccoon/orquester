//! `safeParseAsync`. Nothing here waits, but zod's promise chains decide when each refinement runs, and so the order of
//! `error.issues`. This is the async branch of zod/v3 `types.js` over a small copy of the microtask queue.
use crate::error::{PathSegment, ZodError, ZodIssue};
use crate::parse::{self, Common, Ctx, Parsed, Path};
use crate::schema::{CatchCtx, Effect, Kind, ParseParams, Schema, Status, UnknownKeys};
use crate::val::Val;
use rt::json::Value;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

type Job = Box<dyn FnOnce()>;
/// The microtask queue of one parse.
#[derive(Default)]
struct Queue {
    jobs: RefCell<VecDeque<Job>>,
    /// The async function running now.
    task: RefCell<Option<Rc<dyn Fn()>>>,
}
impl Queue {
    fn push(&self, job: impl FnOnce() + 'static) {
        self.jobs.borrow_mut().push_back(Box::new(job));
    }
    fn drain(&self) {
        loop {
            let job = self.jobs.borrow_mut().pop_front();
            match job {
                Some(job) => job(),
                None => return,
            }
        }
    }
}

enum State<T> {
    Pending(Option<Box<dyn FnOnce(T)>>),
    Done(Option<T>),
}
/// A promise with at most one reader, which is all zod needs.
struct Promise<T>(Rc<RefCell<State<T>>>, Rc<Queue>);
impl<T> Clone for Promise<T> {
    fn clone(&self) -> Self {
        Promise(self.0.clone(), self.1.clone())
    }
}
/// What a `then` callback or an async function returns.
enum Return<T> {
    Value(T),
    Promise(Promise<T>),
}
impl<T: 'static> Promise<T> {
    fn new(queue: &Rc<Queue>) -> Self {
        Promise(Rc::new(RefCell::new(State::Pending(None))), queue.clone())
    }
    fn resolved(queue: &Rc<Queue>, value: T) -> Self {
        Promise(Rc::new(RefCell::new(State::Done(Some(value)))), queue.clone())
    }
    fn fulfill(&self, value: T) {
        let reader = match &mut *self.0.borrow_mut() {
            State::Pending(reader) => reader.take(),
            State::Done(_) => return,
        };
        match reader {
            Some(reader) => self.1.push(move || reader(value)),
            None => *self.0.borrow_mut() = State::Done(Some(value)),
        }
    }
    /// The reaction runs as its own job.
    fn on_fulfilled(&self, f: impl FnOnce(T) + 'static) {
        let done = match &mut *self.0.borrow_mut() {
            State::Done(value) => value.take(),
            State::Pending(reader) => {
                *reader = Some(Box::new(f));
                return;
            }
        };
        if let Some(value) = done {
            self.1.push(move || f(value));
        }
    }
    fn settle(&self, result: Return<T>) {
        match result {
            Return::Value(value) => self.fulfill(value),
            // Resolving with a promise takes a job to subscribe, and another to pass the value on.
            Return::Promise(inner) => {
                let outer = self.clone();
                self.1.push(move || inner.on_fulfilled(move |value| outer.fulfill(value)));
            }
        }
    }
    fn then<U: 'static>(&self, f: impl FnOnce(T) -> Return<U> + 'static) -> Promise<U> {
        let next = Promise::new(&self.1);
        let out = next.clone();
        self.on_fulfilled(move |value| out.settle(f(value)));
        next
    }
    /// `await promise`, inside `spawn`.
    async fn wait(self) -> T {
        let slot = Rc::new(RefCell::new(None));
        let mut asked = false;
        std::future::poll_fn(move |_| {
            if !asked {
                asked = true;
                let resume = self.1.task.borrow().clone();
                let slot = slot.clone();
                self.on_fulfilled(move |value| {
                    *slot.borrow_mut() = Some(value);
                    if let Some(resume) = resume {
                        resume();
                    }
                });
            }
            slot.borrow_mut().take().map_or(Poll::Pending, Poll::Ready)
        })
        .await
    }
}
/// Calls an async function: it runs up to its first `await` now.
fn spawn<T: 'static>(queue: &Rc<Queue>, body: impl Future<Output = Return<T>> + 'static) -> Promise<T> {
    let promise = Promise::new(queue);
    let (out, q) = (promise.clone(), queue.clone());
    let body: RefCell<Pin<Box<dyn Future<Output = Return<T>>>>> = RefCell::new(Box::pin(body));
    let resume = Rc::new_cyclic(|me: &std::rc::Weak<Task<T>>| Task { body, out, queue: q, me: me.clone() });
    resume.run();
    promise
}
struct Task<T> {
    body: RefCell<Pin<Box<dyn Future<Output = Return<T>>>>>,
    out: Promise<T>,
    queue: Rc<Queue>,
    me: std::rc::Weak<Task<T>>,
}
impl<T: 'static> Task<T> {
    fn run(&self) {
        let resume = self.me.upgrade().map(|me| Rc::new(move || me.run()) as Rc<dyn Fn()>);
        let before = self.queue.task.replace(resume);
        let polled = self.body.borrow_mut().as_mut().poll(&mut Context::from_waker(Waker::noop()));
        *self.queue.task.borrow_mut() = before;
        if let Poll::Ready(result) = polled {
            self.out.settle(result);
        }
    }
}
/// `Promise.all`.
fn all<T: 'static>(queue: &Rc<Queue>, promises: Vec<Promise<T>>) -> Promise<Vec<T>> {
    if promises.is_empty() {
        return Promise::resolved(queue, vec![]);
    }
    let out = Promise::new(queue);
    let left = Rc::new(Cell::new(promises.len()));
    let values = Rc::new(RefCell::new(promises.iter().map(|_| None).collect::<Vec<Option<T>>>()));
    for (i, promise) in promises.into_iter().enumerate() {
        let (out, left, values) = (out.clone(), left.clone(), values.clone());
        promise.on_fulfilled(move |value| {
            values.borrow_mut()[i] = Some(value);
            left.set(left.get() - 1);
            if left.get() == 0 {
                out.fulfill(values.take().into_iter().flatten().collect());
            }
        });
    }
    out
}

/// What `_parse` returns in async mode.
enum Outcome {
    Now(Parsed),
    Later(Promise<Parsed>),
}
/// The context of one `_parse` call, owned: its jobs outlive the call.
#[derive(Clone)]
struct Cx {
    schema: Schema,
    data: Option<Rc<Value>>,
    path: Rc<Vec<PathSegment>>,
    common: Rc<Common>,
    queue: Rc<Queue>,
}
impl Cx {
    fn borrowed(&self) -> Ctx<'_> {
        Ctx { schema: &self.schema, data: self.data.as_deref(), path: Path::Root(&self.path), common: &self.common }
    }
    fn inner(&self, schema: &Schema) -> Cx {
        Cx { schema: schema.clone(), ..self.clone() }
    }
    fn child(&self, schema: &Schema, data: Option<&Value>, step: PathSegment) -> Cx {
        let mut path = (*self.path).clone();
        path.push(step);
        Cx { schema: schema.clone(), data: data.map(|v| Rc::new(v.clone())), path: Rc::new(path), ..self.clone() }
    }
    fn with_data(&self, schema: &Schema, data: Option<Value>) -> Cx {
        Cx { schema: schema.clone(), data: data.map(Rc::new), ..self.clone() }
    }
    fn promise(&self, outcome: Outcome) -> Promise<Parsed> {
        match outcome {
            Outcome::Now(result) => Promise::resolved(&self.queue, result),
            Outcome::Later(promise) => promise,
        }
    }
    /// `_parseAsync`.
    fn parse_async(&self) -> Promise<Parsed> {
        self.promise(self.parse())
    }

    /// `_parse`.
    fn parse(&self) -> Outcome {
        parse::deep(|| self.parse_here())
    }
    fn parse_here(&self) -> Outcome {
        let queue = &self.queue;
        match &self.schema.0.kind {
            Kind::Array(def) => {
                let Some((items, status)) = parse::array_size(self.borrowed(), def) else { return Outcome::Now(Parsed::Aborted) };
                let items = items.iter().enumerate().map(|(i, item)| self.child(&def.item, Some(item), i.into()).parse_async());
                self.merge_items(status, items.collect())
            }
            Kind::Tuple { items: schemas, rest } => {
                let Some((items, status)) = parse::tuple_size(self.borrowed(), schemas.len(), rest.is_some()) else {
                    return Outcome::Now(Parsed::Aborted);
                };
                let items = items.iter().enumerate().filter_map(|(i, item)| {
                    let schema = schemas.get(i).or(rest.as_ref())?;
                    Some(self.child(schema, Some(item), i.into()).parse_async())
                });
                self.merge_items(status, items.collect())
            }
            Kind::Object(def) => {
                let Some(Value::Object(data)) = self.data.as_deref() else { return Outcome::Now(self.borrowed().expected("object")) };
                let extra = parse::extra_keys(def, data);
                let mut pairs = vec![];
                let mut add = |key: &str, value: Outcome| {
                    pairs.push((Promise::resolved(queue, parse::known(key)), self.promise(value)));
                };
                for (key, schema) in def.shape.iter() {
                    add(key, self.child(schema, data.get(key), key.into()).parse());
                }
                let mut status = Status::Valid;
                match (&def.catchall, def.unknown_keys) {
                    (Some(schema), _) => extra.iter().for_each(|(k, v)| add(k, self.child(schema, Some(v), (*k).into()).parse())),
                    (None, UnknownKeys::Passthrough) => {
                        extra.iter().for_each(|(k, v)| add(k, Outcome::Now(Parsed::Valid(Some((*v).clone())))));
                    }
                    (None, UnknownKeys::Strict) => status = parse::unrecognized(self.borrowed(), &extra),
                    (None, UnknownKeys::Strip) => {}
                }
                let q = queue.clone();
                let pairs = Promise::resolved(queue, ()).then(move |()| Return::Promise(spawn(&q, async { Return::Value(wait_pairs(pairs).await) })));
                Outcome::Later(pairs.then(move |pairs| Return::Value(parse::merge_object(status, pairs))))
            }
            Kind::Record { key, value } => {
                let Some(Value::Object(data)) = self.data.as_deref() else { return Outcome::Now(self.borrowed().expected("object")) };
                let pairs = data.iter().map(|(k, v)| {
                    let name = Value::from(k.as_str());
                    (self.child(key, Some(&name), k.into()).parse_async(), self.child(value, Some(v), k.into()).parse_async())
                });
                let pairs = pairs.collect();
                Outcome::Later(spawn(queue, async { Return::Value(parse::merge_object(Status::Valid, wait_pairs(pairs).await)) }))
            }
            Kind::Union(options) => {
                let options = options.iter().map(|option| {
                    let common = Rc::new(self.common.child());
                    let cx = Cx { schema: option.clone(), common: common.clone(), ..self.clone() };
                    spawn(queue, async move { Return::Value((cx.parse_async().wait().await, common)) })
                });
                let options = options.collect();
                let cx = self.clone();
                Outcome::Later(all(queue, options).then(move |results| Return::Value(cx.pick_option(results))))
            }
            Kind::DiscriminatedUnion(def) => match parse::discriminate(self.borrowed(), def) {
                Some(option) => Outcome::Later(self.inner(option).parse_async()),
                None => Outcome::Now(Parsed::Aborted),
            },
            Kind::Intersection(left, right) => {
                let sides = vec![self.inner(left).parse_async(), self.inner(right).parse_async()];
                let cx = self.clone();
                Outcome::Later(all(queue, sides).then(move |sides| {
                    let mut sides = sides.into_iter();
                    let (Some(left), Some(right)) = (sides.next(), sides.next()) else { return Return::Value(Parsed::Aborted) };
                    Return::Value(parse::intersect(cx.borrowed(), left, right))
                }))
            }
            Kind::Lazy(getter) => self.inner(&getter()).parse(),
            Kind::Optional(_) if self.data.is_none() => Outcome::Now(Parsed::Valid(None)),
            Kind::Nullable(_) if self.data.as_deref() == Some(&Value::Null) => Outcome::Now(Parsed::Valid(Some(Value::Null))),
            Kind::Optional(s) | Kind::Nullable(s) | Kind::Branded(s) => self.inner(s).parse(),
            Kind::Readonly(s) => match self.inner(s).parse() {
                Outcome::Later(result) => Outcome::Later(result.then(Return::Value)),
                now => now,
            },
            Kind::Default(s, value) => match self.data {
                Some(_) => self.inner(s).parse(),
                None => self.with_data(s, value().0).parse(),
            },
            Kind::Catch(s, value) => {
                let common = Rc::new(self.common.child());
                let (value, input, issues) = (value.clone(), self.data.clone(), common.clone());
                let settle = move |result| match result {
                    Parsed::Valid(v) => Parsed::Valid(v),
                    _ => {
                        let error = ZodError::new(issues.take());
                        Parsed::Valid(value(CatchCtx { error, input: Val(input.map(|v| (*v).clone())) }).0)
                    }
                };
                match (Cx { schema: s.clone(), common, ..self.clone() }).parse() {
                    Outcome::Now(result) => Outcome::Now(settle(result)),
                    Outcome::Later(result) => Outcome::Later(result.then(move |r| Return::Value(settle(r)))),
                }
            }
            Kind::Pipeline(from, to) => {
                let (cx, from, to) = (self.clone(), self.inner(from), to.clone());
                Outcome::Later(spawn(queue, async move {
                    match from.parse_async().wait().await {
                        Parsed::Valid(v) => Return::Promise(cx.with_data(&to, v).parse_async()),
                        other => Return::Value(other),
                    }
                }))
            }
            Kind::Effects(schema, effect) => self.effects(schema, effect),
            _ => Outcome::Now(parse::leaf(self.borrowed())),
        }
    }

    fn merge_items(&self, status: Status, items: Vec<Promise<Parsed>>) -> Outcome {
        Outcome::Later(all(&self.queue, items).then(move |items| Return::Value(parse::merge_array(status, items))))
    }

    fn pick_option(&self, results: Vec<(Parsed, Rc<Common>)>) -> Parsed {
        if let Some((result, _)) = results.iter().find(|(r, _)| matches!(r, Parsed::Valid(_))) {
            return result.clone();
        }
        if let Some((result, common)) = results.iter().find(|(r, _)| matches!(r, Parsed::Dirty(_))) {
            self.common.issues.borrow_mut().extend(common.take());
            return result.clone();
        }
        let failed: Vec<Vec<ZodIssue>> = results.iter().map(|(_, common)| common.take()).collect();
        parse::no_option(self.borrowed(), failed)
    }

    fn effects(&self, schema: &Schema, effect: &Effect) -> Outcome {
        let cx = self.clone();
        match effect {
            Effect::Preprocess(f) => {
                let (data, status) = self.run_effect(Val(self.data.as_deref().cloned()), &**f);
                let (schema, queue) = (schema.clone(), self.queue.clone());
                Outcome::Later(Promise::resolved(&self.queue, data).then(move |data| {
                    Return::Promise(spawn(&queue, async move {
                        if status == Status::Aborted {
                            return Return::Value(Parsed::Aborted);
                        }
                        let result = cx.with_data(&schema, data.0).parse_async().wait().await;
                        Return::Value(parse::after_preprocess(status, result))
                    }))
                }))
            }
            Effect::Refinement(f) => {
                let f = f.clone();
                Outcome::Later(self.inner(schema).parse_async().then(move |inner| {
                    let (status, value) = match inner {
                        Parsed::Aborted => return Return::Value(Parsed::Aborted),
                        Parsed::Dirty(v) => (Status::Dirty, Val(v)),
                        Parsed::Valid(v) => (Status::Valid, Val(v)),
                    };
                    let status = {
                        let borrowed = cx.borrowed();
                        let ctx = parse::refinement_ctx(&borrowed, status);
                        f(&value, &ctx);
                        ctx.status.get()
                    };
                    Return::Promise(Promise::resolved(&cx.queue, ()).then(move |()| Return::Value(Parsed::of(status, value.0))))
                }))
            }
            Effect::Transform(f) => {
                let f = f.clone();
                Outcome::Later(self.inner(schema).parse_async().then(move |base| {
                    let Parsed::Valid(value) = base else { return Return::Value(Parsed::Aborted) };
                    let (value, status) = cx.run_effect(Val(value), &*f);
                    Return::Promise(Promise::resolved(&cx.queue, value).then(move |value| Return::Value(Parsed::of(status, value.0))))
                }))
            }
        }
    }
    fn run_effect(&self, value: Val, f: &dyn Fn(Val, &crate::schema::RefinementCtx) -> Val) -> (Val, Status) {
        let cx = self.borrowed();
        let ctx = parse::refinement_ctx(&cx, Status::Valid);
        let value = f(value, &ctx);
        (value, ctx.status.get())
    }
}
/// `for (const pair of pairs) { await pair.key; await pair.value; }`.
async fn wait_pairs(pairs: Vec<(Promise<Parsed>, Promise<Parsed>)>) -> Vec<(Parsed, Parsed)> {
    let mut out = Vec::with_capacity(pairs.len());
    for (key, value) in pairs {
        out.push((key.wait().await, value.wait().await));
    }
    out
}

pub(crate) fn run(schema: &Schema, data: Option<Value>, params: &ParseParams) -> Result<Option<Value>, ZodError> {
    let queue = Rc::new(Queue::default());
    let common = Rc::new(Common::new(params.error_map.clone()));
    let cx = Cx { schema: schema.clone(), data: data.map(Rc::new), path: Rc::new(params.path.clone()), common: common.clone(), queue: queue.clone() };
    let result = cx.parse_async();
    queue.drain();
    let result = match &mut *result.0.borrow_mut() {
        State::Done(value) => value.take(),
        State::Pending(_) => None,
    };
    parse::finish(result.unwrap_or(Parsed::Aborted), &common)
}
