//! `http.Agent` and `https.Agent` (`_http_agent.js`): which connection a request goes on.
use crate::client::ClientRequest;
use crate::socket::Socket;
use crate::tls::{self, TlsOptions};
use indexmap::IndexMap;
use rt_core::Error;
use rt_core::events::Subscription;
use rt_process::dns::LookupFunction;
use rt_process::net::{self, ConnectOptions};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// `new http.Agent(options)`. Milliseconds.
#[derive(Clone, Default)]
pub struct AgentOptions {
    /// `keepAlive`: keep connections open for the next request.
    pub keep_alive: bool,
    /// `keepAliveMsecs`: 1000 by default.
    pub keep_alive_msecs: Option<i64>,
    /// `maxSockets` per host; no limit by default.
    pub max_sockets: Option<usize>,
    /// `maxTotalSockets`; no limit by default.
    pub max_total_sockets: Option<usize>,
    /// `maxFreeSockets` per host: 256 by default.
    pub max_free_sockets: Option<usize>,
    /// `timeout` of its sockets.
    pub timeout: Option<i64>,
    /// `scheduling: "fifo"`.
    pub fifo: bool,
    /// `noDelay: false`.
    pub no_no_delay: bool,
    /// `lookup`: how hosts are resolved.
    pub lookup: Option<LookupFunction>,
    pub family: u8,
    pub local_address: Option<String>,
    /// What `https` adds.
    pub tls: Option<TlsOptions>,
}

/// Where a request connects to.
#[derive(Clone, Default)]
pub(crate) struct Target {
    pub net: ConnectOptions,
    pub tls: Option<TlsOptions>,
    pub name: String,
}
type Sockets = RefCell<IndexMap<String, Vec<Socket>>>;
struct Inner {
    options: AgentOptions,
    https: bool,
    sockets: Sockets,
    free: Sockets,
    requests: RefCell<IndexMap<String, VecDeque<(ClientRequest, Target)>>>,
    total: Cell<usize>,
}

/// `http.Agent` / `https.Agent`.
#[derive(Clone)]
pub struct Agent(Rc<Inner>);

thread_local! {
    static HTTP: RefCell<Option<Agent>> = const { RefCell::new(None) };
    static HTTPS: RefCell<Option<Agent>> = const { RefCell::new(None) };
}
fn global(at: &RefCell<Option<Agent>>, https: bool) -> Agent {
    at.borrow_mut().get_or_insert_with(|| Agent::build(AgentOptions { keep_alive: true, timeout: Some(5000), ..Default::default() }, https)).clone()
}
/// `http.globalAgent`: keeps connections alive.
pub fn global_agent() -> Agent {
    HTTP.with(|a| global(a, false))
}
/// `https.globalAgent`.
pub fn global_https_agent() -> Agent {
    HTTPS.with(|a| global(a, true))
}

impl Agent {
    /// `new http.Agent(options)`.
    pub fn new(options: AgentOptions) -> Self {
        Self::build(options, false)
    }
    /// `new https.Agent(options)`.
    pub fn https(options: AgentOptions) -> Self {
        Self::build(options, true)
    }
    fn build(options: AgentOptions, https: bool) -> Self {
        Self(Rc::new(Inner { options, https, sockets: Sockets::default(), free: Sockets::default(), requests: RefCell::default(), total: Cell::new(0) }))
    }
    /// `agent.destroy()`: closes every connection, in use or not.
    pub fn destroy(&self) {
        for set in [&self.0.free, &self.0.sockets] {
            let all: Vec<Socket> = set.borrow().values().flatten().cloned().collect();
            all.iter().for_each(|s| s.destroy());
        }
    }
    /// How many connections are in use.
    pub fn socket_count(&self) -> usize {
        self.0.sockets.borrow().values().map(Vec::len).sum()
    }
    /// How many wait for a request.
    pub fn free_socket_count(&self) -> usize {
        self.0.free.borrow().values().map(Vec::len).sum()
    }
    /// How many requests wait for a connection.
    pub fn pending_request_count(&self) -> usize {
        self.0.requests.borrow().values().map(VecDeque::len).sum()
    }
    pub(crate) fn is_https(&self) -> bool {
        self.0.https
    }
    /// Its requests say `Connection: keep-alive`.
    pub(crate) fn keeps_alive(&self) -> bool {
        self.0.options.keep_alive || self.0.options.max_sockets.is_some()
    }
    pub(crate) fn timeout(&self) -> i64 {
        self.0.options.timeout.unwrap_or(0)
    }

    /// Lays the agent's own options over the request's, and names the pair (`getName`).
    fn complete(&self, mut target: Target, req: &ClientRequest) -> Target {
        let o = &self.0.options;
        let net = &mut target.net;
        if o.lookup.is_some() {
            net.lookup.clone_from(&o.lookup);
        }
        if o.family != 0 {
            net.family = o.family;
        }
        if o.local_address.is_some() {
            net.local_address.clone_from(&o.local_address);
        }
        net.no_delay = !o.no_no_delay;
        let host = net.host.clone().unwrap_or_else(|| "localhost".into());
        let mut name = format!("{host}:{}:{}", net.port, net.local_address.as_deref().unwrap_or_default());
        if matches!(net.family, 4 | 6) {
            name.push_str(&format!(":{}", net.family));
        }
        if let Some(p) = &net.path {
            name.push_str(&format!(":{p}"));
        }
        if self.0.https {
            let mut tls = o.tls.clone().or(target.tls).unwrap_or_default();
            // `calculateServerName`: what the Host header says, else the host; never an address.
            tls.servername.get_or_insert_with(|| {
                let header = req.get_header("host").map(|h| h.to_string()).filter(|h| !h.is_empty());
                let name = match &header {
                    Some(h) if h.starts_with('[') => h.find(']').map_or(h.clone(), |end| h[1..end].to_string()),
                    Some(h) => h.split(':').next().unwrap_or_default().to_string(),
                    None => host.clone(),
                };
                if net::is_ip(&name) != 0 { String::new() } else { name }
            });
            name.push_str(&format!(
                ":{}:{}:{}:{}:{}:{}",
                tls.ca.concat(),
                tls.cert.as_deref().unwrap_or_default(),
                tls.key.as_deref().unwrap_or_default(),
                tls.no_reject_unauthorized,
                tls.servername.as_deref().filter(|s| *s != host).unwrap_or_default(),
                tls.alpn_protocols.join(",")
            ));
            target.tls = Some(tls);
        }
        target.name = name;
        target
    }
    /// `agent.addRequest(req, options)`.
    pub(crate) fn add_request(&self, req: &ClientRequest, target: Target) {
        let i = &self.0;
        let target = self.complete(target, req);
        let name = target.name.clone();
        let take = || {
            let mut free = i.free.borrow_mut();
            let list = free.get_mut(&name)?;
            while list.first().is_some_and(|s| s.destroyed()) {
                list.remove(0);
            }
            let s = if list.is_empty() { None } else { Some(if i.options.fifo { list.remove(0) } else { list.remove(list.len() - 1) }) };
            if list.is_empty() {
                free.shift_remove(&name);
            }
            s
        };
        let mut socket = take();
        while let Some(s) = socket.as_ref().filter(|s| has_pending_read(s)) {
            s.destroy();
            socket = take();
        }
        let open = i.free.borrow().get(&name).map_or(0, Vec::len) + i.sockets.borrow().get(&name).map_or(0, Vec::len);
        if let Some(socket) = socket {
            // `reuseSocket`.
            let guards = socket.0.guards.take();
            guards.iter().for_each(Subscription::off);
            socket.reset_flowing();
            req.part().reused.set(true);
            self.assign(req, &socket);
            i.sockets.borrow_mut().entry(name).or_default().push(socket);
        } else if open < i.options.max_sockets.unwrap_or(usize::MAX) && i.total.get() < i.options.max_total_sockets.unwrap_or(usize::MAX) {
            let socket = self.create_socket(req, target);
            self.assign(req, &socket);
        } else {
            i.requests.borrow_mut().entry(name).or_default().push_back((req.clone(), target));
        }
    }
    /// `agent.createSocket(req, options)`.
    fn create_socket(&self, req: &ClientRequest, target: Target) -> Socket {
        let i = &self.0;
        let mut net = target.net;
        let timeout = req.part().timeout.get().filter(|t| *t != 0).unwrap_or(self.timeout());
        if timeout != 0 {
            net.timeout = Some(timeout);
        }
        if i.options.keep_alive {
            net.keep_alive = true;
            net.keep_alive_initial_delay = i.options.keep_alive_msecs.unwrap_or(1000);
        }
        let socket: Socket = match target.tls.filter(|_| i.https) {
            Some(options) => tls::connect(net, options).into(),
            None => net::connect(net).into(),
        };
        i.sockets.borrow_mut().entry(target.name.clone()).or_default().push(socket.clone());
        i.total.set(i.total.get() + 1);
        self.install_listeners(&socket, target.name);
        socket
    }
    /// `setRequestSocket`.
    fn assign(&self, req: &ClientRequest, socket: &Socket) {
        req.on_socket_given(Some(socket.clone()), None);
        if let Some(t) = req.part().timeout.get().filter(|t| *t != self.timeout()) {
            socket.set_timeout(t);
        }
    }
    fn install_listeners(&self, socket: &Socket, name: String) {
        let weak = socket.downgrade();
        let listeners: Rc<RefCell<Vec<Subscription>>> = Rc::default();
        let (agent, w, n) = (self.clone(), weak.clone(), name.clone());
        let free = socket.0.free.on(move |()| {
            if let Some(s) = w.upgrade() {
                agent.freed(&s, &n);
            }
        });
        let (agent, w, n) = (self.clone(), weak.clone(), name.clone());
        let close = socket.on_close(move || {
            if let Some(s) = w.upgrade() {
                agent.0.total.set(agent.0.total.get().saturating_sub(1));
                agent.remove_socket(&s, &n);
            }
        });
        let (agent, w) = (self.clone(), weak.clone());
        let timeout = socket.on_timeout(move || {
            if let Some(s) = w.upgrade()
                && agent.0.free.borrow().values().flatten().any(|f| f.is_same(&s))
            {
                s.destroy();
            }
        });
        *listeners.borrow_mut() = vec![free, close, timeout];
        let agent = self.clone();
        socket.0.agent_remove.once(move |()| {
            listeners.take().iter().for_each(Subscription::off);
            if let Some(s) = weak.upgrade() {
                agent.0.total.set(agent.0.total.get().saturating_sub(1));
                agent.remove_socket(&s, &name);
            }
        });
    }
    /// `on("free")`.
    fn freed(&self, socket: &Socket, name: &str) {
        let i = &self.0;
        if !socket.writable() {
            return socket.destroy();
        }
        if i.requests.borrow().get(name).is_some_and(|r| !r.is_empty()) {
            if has_pending_read(socket) {
                return socket.destroy();
            }
            let next = i.requests.borrow_mut().get_mut(name).and_then(VecDeque::pop_front);
            i.requests.borrow_mut().retain(|_, r| !r.is_empty());
            if let Some((req, _)) = next {
                self.assign(&req, socket);
            }
            return;
        }
        let Some(message) = socket.message().filter(|m| m.should_keep_alive() && i.options.keep_alive) else { return socket.destroy() };
        let free = i.free.borrow().get(name).map_or(0, Vec::len);
        let count = free + i.sockets.borrow().get(name).map_or(0, Vec::len);
        if i.total.get() > i.options.max_total_sockets.unwrap_or(usize::MAX)
            || count > i.options.max_sockets.unwrap_or(usize::MAX)
            || free >= i.options.max_free_sockets.unwrap_or(256)
            || !self.keep_socket_alive(socket, &ClientRequest::from_message(message))
        {
            return socket.destroy();
        }
        socket.set_message(None);
        self.remove_socket(socket, name);
        // `installFreeSocketDataGuard`: whatever arrives while nobody asked ends the connection.
        if socket.readable_length() > 0 {
            return socket.destroy();
        }
        let w = socket.downgrade();
        let guards = vec![
            socket.on_error(|_| {}),
            socket.on_data(move |_| {
                if let Some(s) = w.upgrade() {
                    s.destroy();
                }
            }),
        ];
        socket.resume();
        *socket.0.guards.borrow_mut() = guards;
        i.free.borrow_mut().entry(name.into()).or_default().push(socket.clone());
    }
    /// `agent.keepSocketAlive(socket)`: as long as the server's `Keep-Alive: timeout=` allows.
    fn keep_socket_alive(&self, socket: &Socket, req: &ClientRequest) -> bool {
        socket.set_keep_alive(true, self.0.options.keep_alive_msecs.unwrap_or(1000));
        let mut timeout = self.timeout();
        let hint = req.part().res.borrow().as_ref().and_then(|r| r.header("keep-alive"));
        let digits = hint.as_deref().and_then(|h| h.strip_prefix("timeout=")).map(|h| h.split(|c: char| !c.is_ascii_digit()).next().unwrap_or_default());
        if let Some(seconds) = digits.filter(|d| !d.is_empty()).map(|d| d.parse::<i64>().unwrap_or(i64::MAX / 1000)) {
            let hint = seconds.saturating_mul(1000) - 1000;
            if hint <= 0 {
                return false;
            }
            if hint < timeout {
                timeout = hint;
            }
        }
        socket.set_timeout(timeout);
        true
    }
    /// `agent.removeSocket(socket, options)`: a request that waited for a place gets a new connection.
    fn remove_socket(&self, socket: &Socket, name: &str) {
        let i = &self.0;
        let sets = if socket.writable() { &[&i.sockets][..] } else { &[&i.sockets, &i.free][..] };
        for set in sets {
            let mut set = set.borrow_mut();
            if let Some(list) = set.get_mut(name) {
                list.retain(|s| !s.is_same(socket));
                if list.is_empty() {
                    set.shift_remove(name);
                }
            }
        }
        let waiting = {
            let requests = i.requests.borrow();
            let first = |r: &VecDeque<(ClientRequest, Target)>| r.front().cloned();
            requests.get(name).and_then(first).or_else(|| {
                // The first host with one waiting, unless a connection of its own will come free.
                let (key, list) = requests.first()?;
                if i.sockets.borrow().get(key).is_some_and(|s| !s.is_empty()) { None } else { first(list) }
            })
        };
        if let Some((req, target)) = waiting {
            let made = self.create_socket(&req, target);
            made.0.free.emit(&());
        }
    }
}
/// `handle.hasPendingRead()`. TLS keeps its own counsel: a session ticket is no reason to close.
fn has_pending_read(socket: &Socket) -> bool {
    socket.tls().is_none() && !socket.connecting() && socket.net().is_some_and(net::Socket::has_pending_read)
}
/// `ERR_INVALID_PROTOCOL`.
pub(crate) fn invalid_protocol(got: &str, expected: &str) -> Error {
    Error::node("TypeError", "ERR_INVALID_PROTOCOL", format!("Protocol \"{got}\" not supported. Expected \"{expected}\""))
}
