//! The permessage-deflate extension.
use crate::headers::{Offer, Param};
use bytes::Bytes;
use indexmap::IndexMap;
use rt::promise::after_microtasks;
use rt::zlib::constants::{Z_DEFAULT_WINDOWBITS, Z_SYNC_FLUSH};
use rt::zlib::{Zlib, ZlibOptions, create_deflate_raw, create_inflate_raw};
use rt::{Error, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub(crate) const NAME: &str = "permessage-deflate";
const TRAILER: [u8; 4] = [0, 0, 0xff, 0xff];
/// What is worth a thread.
const INLINE: usize = 4096;

/// The `perMessageDeflate` option.
#[derive(Clone, Default)]
pub enum PerMessageDeflate {
    /// Not given: offered by a client, declined by a server.
    #[default]
    Default,
    /// `false`.
    Off,
    /// `true`, or an object.
    On(Box<DeflateOptions>),
}
impl From<DeflateOptions> for PerMessageDeflate {
    fn from(o: DeflateOptions) -> Self {
        Self::On(Box::new(o))
    }
}
impl From<bool> for PerMessageDeflate {
    fn from(on: bool) -> Self {
        if on { DeflateOptions::default().into() } else { Self::Off }
    }
}
/// A `…MaxWindowBits` option.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WindowBits {
    /// `false`: refuse the parameter.
    Off,
    Bits(u8),
}
/// The options of `perMessageDeflate`.
#[derive(Clone, Default)]
pub struct DeflateOptions {
    /// `false` refuses the parameter, `true` asks for it.
    pub server_no_context_takeover: Option<bool>,
    pub client_no_context_takeover: Option<bool>,
    pub server_max_window_bits: Option<WindowBits>,
    pub client_max_window_bits: Option<WindowBits>,
    /// Bytes from which a message is compressed when contexts are not kept; 1024 by default.
    pub threshold: Option<usize>,
    pub zlib_deflate_options: ZlibOptions,
    pub zlib_inflate_options: ZlibOptions,
}

/// An error that closes the connection with this code (`err[kStatusCode]`).
pub(crate) struct Failure(pub Error, pub u16);

pub(crate) type Params = IndexMap<String, Param>;
type Done = Box<dyn FnOnce(Result<Bytes>)>;

/// `PerMessageDeflate`: the extension of one connection.
pub(crate) struct Extension {
    options: DeflateOptions,
    is_server: bool,
    max_payload: i32,
    pub params: RefCell<Params>,
    deflate: RefCell<Option<Zlib>>,
    inflate: RefCell<Option<Zlib>>,
    /// The callback of the compression that is running.
    compressing: RefCell<Option<Done>>,
    closed: Cell<bool>,
}

fn invalid(key: &str, value: &Param) -> Error {
    let value = match value {
        Param::True => "true",
        Param::Text(t) => t,
        Param::Bits(_) => "",
    };
    Error::type_error(format!("Invalid value for parameter \"{key}\": {value}"))
}
fn window_bits(key: &str, value: &Param) -> Result<Param> {
    // `+true` is 1, which is out of range.
    let number = if let Param::Text(t) = value { rt::num::number(t) } else { 1.0 };
    if rt::num::is_integer(number) && (8.0..=15.0).contains(&number) { Ok(Param::Bits(number as u8)) } else { Err(invalid(key, value)) }
}

impl Extension {
    pub fn new(options: DeflateOptions, is_server: bool, max_payload: i32) -> Self {
        Self {
            options,
            is_server,
            max_payload,
            params: RefCell::default(),
            deflate: RefCell::default(),
            inflate: RefCell::default(),
            compressing: RefCell::default(),
            closed: Cell::new(false),
        }
    }
    /// `offer()`.
    pub fn offer(&self) -> Params {
        let o = &self.options;
        let mut params = Params::new();
        if o.server_no_context_takeover == Some(true) {
            params.insert("server_no_context_takeover".into(), Param::True);
        }
        if o.client_no_context_takeover == Some(true) {
            params.insert("client_no_context_takeover".into(), Param::True);
        }
        if let Some(WindowBits::Bits(n)) = o.server_max_window_bits {
            params.insert("server_max_window_bits".into(), Param::Bits(n));
        }
        match o.client_max_window_bits {
            Some(WindowBits::Bits(n)) => _ = params.insert("client_max_window_bits".into(), Param::Bits(n)),
            None => _ = params.insert("client_max_window_bits".into(), Param::True),
            Some(WindowBits::Off) => {}
        }
        params
    }
    /// `accept(configurations)`.
    pub fn accept(&self, offers: Vec<Offer>) -> Result<()> {
        let offers = offers.into_iter().map(|o| self.normalize(o)).collect::<Result<Vec<_>>>()?;
        let params = if self.is_server { self.accept_as_server(offers)? } else { self.accept_as_client(offers)? };
        *self.params.borrow_mut() = params;
        Ok(())
    }
    fn normalize(&self, offer: Offer) -> Result<Params> {
        let one = |(key, values): (String, Vec<Param>)| {
            let [value] = values.as_slice() else {
                return Err(Error::new(format!("Parameter \"{key}\" must have only a single value")));
            };
            let value = match key.as_str() {
                "client_max_window_bits" if *value == Param::True && self.is_server => Param::True,
                "client_max_window_bits" | "server_max_window_bits" => window_bits(&key, value)?,
                "client_no_context_takeover" | "server_no_context_takeover" if *value == Param::True => Param::True,
                "client_no_context_takeover" | "server_no_context_takeover" => return Err(invalid(&key, value)),
                _ => return Err(Error::new(format!("Unknown parameter \"{key}\""))),
            };
            Ok((key, value))
        };
        offer.into_iter().map(one).collect()
    }
    fn accept_as_server(&self, offers: Vec<Params>) -> Result<Params> {
        let o = &self.options;
        let fits = |params: &Params| {
            let server_bits = params.get("server_max_window_bits").and_then(Param::bits);
            !(o.server_no_context_takeover == Some(false) && params.contains_key("server_no_context_takeover")
                || server_bits.is_some_and(|asked| match o.server_max_window_bits {
                    Some(WindowBits::Off) => true,
                    Some(WindowBits::Bits(n)) => n > asked,
                    None => false,
                })
                || matches!(o.client_max_window_bits, Some(WindowBits::Bits(_))) && !params.contains_key("client_max_window_bits"))
        };
        let Some(mut accepted) = offers.into_iter().find(fits) else {
            return Err(Error::new("None of the extension offers can be accepted"));
        };
        if o.server_no_context_takeover == Some(true) {
            accepted.insert("server_no_context_takeover".into(), Param::True);
        }
        if o.client_no_context_takeover == Some(true) {
            accepted.insert("client_no_context_takeover".into(), Param::True);
        }
        if let Some(WindowBits::Bits(n)) = o.server_max_window_bits {
            accepted.insert("server_max_window_bits".into(), Param::Bits(n));
        }
        if let Some(WindowBits::Bits(n)) = o.client_max_window_bits {
            accepted.insert("client_max_window_bits".into(), Param::Bits(n));
        } else if o.client_max_window_bits == Some(WindowBits::Off) || accepted.get("client_max_window_bits") == Some(&Param::True) {
            accepted.shift_remove("client_max_window_bits");
        }
        Ok(accepted)
    }
    fn accept_as_client(&self, response: Vec<Params>) -> Result<Params> {
        let o = &self.options;
        let mut params = response.into_iter().next().unwrap_or_default();
        if o.client_no_context_takeover == Some(false) && params.contains_key("client_no_context_takeover") {
            return Err(Error::new("Unexpected parameter \"client_no_context_takeover\""));
        }
        match (params.get("client_max_window_bits").and_then(Param::bits), o.client_max_window_bits) {
            (None, Some(WindowBits::Bits(n))) => _ = params.insert("client_max_window_bits".into(), Param::Bits(n)),
            (Some(_), Some(WindowBits::Off)) => return Err(Error::new("Unexpected or invalid parameter \"client_max_window_bits\"")),
            (Some(got), Some(WindowBits::Bits(n))) if got > n => {
                return Err(Error::new("Unexpected or invalid parameter \"client_max_window_bits\""));
            }
            _ => {}
        }
        Ok(params)
    }

    /// Whether a message this long is compressed: without a kept context a short one is not worth it.
    pub fn worth(&self, length: usize) -> bool {
        let key = if self.is_server { "server_no_context_takeover" } else { "client_no_context_takeover" };
        !self.params.borrow().contains_key(key) || length >= self.options.threshold.unwrap_or(1024)
    }
    /// The window and whether to forget the context, for what `endpoint` compressed.
    fn endpoint(&self, endpoint: &str) -> (i32, bool) {
        let params = self.params.borrow();
        let bits = params.get(&format!("{endpoint}_max_window_bits")).and_then(Param::bits);
        (bits.map_or(Z_DEFAULT_WINDOWBITS, i32::from), params.contains_key(&format!("{endpoint}_no_context_takeover")))
    }
    /// `cleanup()`.
    pub fn cleanup(&self) {
        self.closed.set(true);
        self.inflate.take();
        self.deflate.take();
        if let Some(done) = self.compressing.take() {
            done(Err(Error::new("The deflate stream was closed while data was being processed")));
        }
    }

    /// `decompress(data, fin, callback)`.
    pub fn decompress(self: &Rc<Self>, data: Bytes, fin: bool, done: impl FnOnce(std::result::Result<Bytes, Failure>) + 'static) {
        let (bits, forget) = self.endpoint(if self.is_server { "client" } else { "server" });
        let this = self.clone();
        let limit = usize::try_from(self.max_payload).ok().filter(|n| *n > 0).unwrap_or(usize::MAX);
        tokio::task::spawn_local(async move {
            let zlib = match this.inflate.take() {
                Some(z) => Ok(z),
                None => create_inflate_raw(ZlibOptions { window_bits: Some(bits), ..this.options.zlib_inflate_options.clone() }),
            };
            let made = match zlib {
                Ok(z) => work(z, data.len(), move |zlib| inflate(zlib, &data, fin, limit)).await,
                Err(e) => Err(e),
            };
            let result = match made {
                Err(e) | Ok((_, Err(e))) => Err(Failure(e, 1007)),
                Ok((_, Ok(None))) => {
                    Err(Failure(Error::range_error("Max payload size exceeded").with_code("WS_ERR_UNSUPPORTED_MESSAGE_LENGTH"), 1009))
                }
                Ok((mut zlib, Ok(Some(out)))) => {
                    // A final block ended the stream: the next message starts another.
                    let over = zlib.ended() || this.closed.get();
                    if !over && (!fin || !forget || zlib.reset().is_ok()) {
                        *this.inflate.borrow_mut() = Some(zlib);
                    }
                    Ok(out)
                }
            };
            done(result);
        });
    }
    /// `compress(data, fin, callback)`.
    pub fn compress(self: &Rc<Self>, data: Bytes, fin: bool, done: impl FnOnce(Result<Bytes>) + 'static) {
        let (bits, forget) = self.endpoint(if self.is_server { "server" } else { "client" });
        let this = self.clone();
        *self.compressing.borrow_mut() = Some(Box::new(done));
        tokio::task::spawn_local(async move {
            let zlib = match this.deflate.take() {
                Some(z) => Ok(z),
                None => create_deflate_raw(ZlibOptions { window_bits: Some(bits), ..this.options.zlib_deflate_options.clone() }),
            };
            let made = match zlib {
                Ok(z) => work(z, data.len(), move |zlib| deflate(zlib, &data)).await,
                Err(e) => Err(e),
            };
            let Some(done) = this.compressing.take() else { return };
            done(made.and_then(|(mut zlib, out)| {
                let mut out = out?;
                if fin {
                    // The empty block of the flush, which the receiver puts back.
                    out.truncate(out.len().saturating_sub(4));
                    if forget {
                        zlib.reset()?;
                    }
                }
                *this.deflate.borrow_mut() = Some(zlib);
                Ok(out.into())
            }));
        });
    }
}

/// Runs `f` as the thread pool of Node would: later, and off this thread when it is long.
async fn work<T: Send + 'static>(mut zlib: Zlib, length: usize, f: impl FnOnce(&mut Zlib) -> T + Send + 'static) -> Result<(Zlib, T)> {
    if length > INLINE {
        return rt::blocking(move || {
            let out = f(&mut zlib);
            Ok((zlib, out))
        })
        .await;
    }
    after_microtasks(12).await;
    let out = f(&mut zlib);
    Ok((zlib, out))
}
/// The message, or `None` when it is longer than `limit`.
fn inflate(zlib: &mut Zlib, data: &[u8], fin: bool, limit: usize) -> Result<Option<Bytes>> {
    let mut out: Vec<u8> = Vec::new();
    let mut take = |chunk: Bytes| {
        let fits = out.len() + chunk.len() <= limit;
        if fits {
            out.extend_from_slice(&chunk);
        }
        fits
    };
    let fits = zlib.write_each(data, &mut take)? && (!fin || zlib.write_each(TRAILER, &mut take)?);
    Ok(fits.then(|| out.into()))
}
fn deflate(zlib: &mut Zlib, data: &[u8]) -> Result<Vec<u8>> {
    let mut out = zlib.write(data)?;
    out.extend(zlib.flush(Some(Z_SYNC_FLUSH))?);
    Ok(out.concat())
}
