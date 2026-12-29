use super::*;
use rt::dgram::{SocketType, create_socket};
use rt::promise::tick;

// isLocalAddress

/// blocks this machine, private and link-local ranges, metadata and translator-embedded local addresses
#[rt::test]
async fn blocks_this_machine_private_ranges_metadata_and_translator_embedded_local_addresses() {
    for (address, family) in [
        ("127.0.0.1", 4),
        ("127.8.9.10", 4),
        ("0.0.0.0", 4),
        ("10.1.2.3", 4),
        ("172.16.0.1", 4),
        ("172.31.255.255", 4),
        ("192.168.1.1", 4),
        ("100.64.0.1", 4),
        ("169.254.169.254", 4), // cloud metadata
        ("192.0.0.192", 4),     // Oracle metadata
        ("224.0.0.1", 4),
        ("255.255.255.255", 4),
        ("::1", 6),
        ("::", 6),
        ("fe80::1", 6),
        ("fc00::1", 6),
        ("fd00:ec2::254", 6), // AWS IPv6 metadata
        ("ff02::1", 6),
        ("::ffff:127.0.0.1", 6), // IPv4-mapped loopback
        ("::ffff:10.0.0.1", 6),
        ("64:ff9b::7f00:1", 6),   // NAT64 of 127.0.0.1
        ("64:ff9b::a00:1", 6),    // NAT64 of 10.0.0.1
        ("2002:7f00:1::1", 6),    // 6to4 of 127.0.0.1
        ("2002:c0a8:101::1", 6),  // 6to4 of 192.168.1.1
    ] {
        assert!(is_local_address(address, family), "{address}");
    }
}

/// lets public addresses through, NAT64 of a public one included
#[rt::test]
async fn lets_public_addresses_through_nat64_of_a_public_one_included() {
    for (address, family) in [
        ("93.184.216.34", 4),
        ("1.1.1.1", 4),
        ("172.32.0.1", 4), // just past 172.16/12
        ("2606:4700:4700::1111", 6),
        ("64:ff9b::5db8:d822", 6), // NAT64 of 93.184.216.34
    ] {
        assert!(!is_local_address(address, family), "{address}");
    }
}

// publicAddresses: resolve first, then check every address

fn at(address: &str, family: i64) -> ResolvedAddress {
    ResolvedAddress { address: address.into(), family }
}
fn resolver(f: impl Fn(&str) -> Result<Vec<ResolvedAddress>> + 'static) -> PublicProxyOptions {
    let resolve: ResolveHost = Rc::new(move |host| {
        let found = f(&host);
        Box::pin(async move { found })
    });
    PublicProxyOptions { resolve: Some(resolve), ..Default::default() }
}

/// answers a name's addresses only when every one of them is public
#[rt::test]
async fn answers_a_names_addresses_only_when_every_one_of_them_is_public() {
    let options = resolver(|host| {
        Ok(match host {
            "public.example" => vec![at("93.184.216.34", 4)],
            // DNS rebinding: one public answer, one local: refused whole.
            "rebind.example" => vec![at("93.184.216.34", 4), at("127.0.0.1", 4)],
            "metadata.example" => vec![at("169.254.169.254", 4)],
            "v6local.example" => vec![at("fd00::5", 6)],
            _ => vec![],
        })
    });
    assert_eq!(public_addresses("public.example", &options).await, Some(vec![at("93.184.216.34", 4)]));
    for host in ["rebind.example", "metadata.example", "v6local.example", "nxdomain.example"] {
        assert_eq!(public_addresses(host, &options).await, None, "{host}");
    }
}

/// checks an address literal as itself, never resolving it
#[rt::test]
async fn checks_an_address_literal_as_itself_never_resolving_it() {
    let options = resolver(|_| panic!("a literal is never resolved"));
    assert_eq!(public_addresses("127.0.0.1", &options).await, None);
    assert_eq!(public_addresses("::1", &options).await, None);
    assert_eq!(public_addresses("1.1.1.1", &options).await, Some(vec![at("1.1.1.1", 4)]));
}

/// refuses localhost names without resolving them, and takes bracketed IPv6 literals as literals
#[rt::test]
async fn refuses_localhost_names_and_takes_bracketed_ipv6_literals_as_literals() {
    let options = resolver(|_| Ok(vec![at("93.184.216.34", 4)]));
    for host in ["localhost", "LOCALHOST.", "app.localhost", "[::1]", "[::ffff:127.0.0.1]"] {
        assert_eq!(public_addresses(host, &options).await, None, "{host}");
    }
    assert_eq!(public_addresses("[2606:4700:4700::1111]", &options).await, Some(vec![at("2606:4700:4700::1111", 6)]));
}

/// treats a failing resolver as nothing to connect to
#[rt::test]
async fn treats_a_failing_resolver_as_nothing_to_connect_to() {
    let options = resolver(|_| Err(rt::Error::new("SERVFAIL")));
    assert_eq!(public_addresses("broken.example", &options).await, None);
}

// The SOCKS5 proxy

/// The next `count` bytes; what comes after them stays in the socket.
async fn read(socket: &Socket, count: usize) -> Vec<u8> {
    let done = Deferred::new();
    let buffer = Rc::new(RefCell::new(Vec::new()));
    let data = {
        let (done, buffer) = (done.clone(), buffer.clone());
        socket.on_data(move |chunk| {
            buffer.borrow_mut().extend_from_slice(chunk);
            if buffer.borrow().len() >= count {
                done.resolve(true);
            }
        })
    };
    let closing = done.clone();
    let closed = socket.once_close(move || _ = closing.resolve(false));
    assert!(done.promise().await, "closed early");
    data.off();
    closed.off();
    let mut buffer = buffer.take();
    let rest = buffer.split_off(count);
    if !rest.is_empty() {
        socket.unshift(rest);
    }
    buffer
}

/// A SOCKS5 CONNECT through the proxy: the reply code, and the socket when it opened.
async fn socks_connect(proxy_port: u16, host: &str, port: u16) -> (u8, Socket) {
    let socket = net::connected((proxy_port, "127.0.0.1")).await.unwrap();
    socket.write(&[5u8, 1, 0][..]);
    assert_eq!(read(&socket, 2).await, [5, 0]);
    let request = [&[5, 1, 0, 3, host.len() as u8], host.as_bytes(), &port.to_be_bytes()].concat();
    socket.write(request);
    (read(&socket, 10).await[1], socket)
}

/// An echo server, and how many connected to it.
async fn echo_server() -> (Server, Rc<Cell<usize>>) {
    let count = Rc::new(Cell::new(0));
    let connections = count.clone();
    let server = net::create_server(ServerOptions::default(), move |socket| {
        connections.set(connections.get() + 1);
        let echo = socket.clone();
        socket.on_data(move |chunk| _ = echo.write([b"echo:", &chunk[..]].concat()));
        let failed = socket.clone();
        socket.on_error(move |_| failed.destroy());
    });
    server.listen((0, "127.0.0.1")).await.unwrap();
    (server, count)
}

/// refuses loopback and any name that resolves to a local address, without ever connecting
#[rt::test]
async fn refuses_loopback_and_any_name_that_resolves_to_a_local_address() {
    let (server, connections) = echo_server().await;
    let proxy = start_public_proxy(resolver(|host| Ok(vec![at(if host == "sneaky.example" { "127.0.0.1" } else { "10.0.0.1" }, 4)]))).await.unwrap();
    for host in ["127.0.0.1", "localhost", "sneaky.example", "::1"] {
        let (code, socket) = socks_connect(proxy.port(), host, server.port()).await;
        assert_eq!(code, SOCKS_REFUSED_BY_RULE, "{host}");
        socket.destroy();
    }
    assert_eq!(connections.get(), 0);
    proxy.close().await;
    server.close().await.unwrap();
}

/// tunnels bytes both ways to an allowed address, connecting only to the address it checked
#[rt::test]
async fn tunnels_bytes_both_ways_to_an_allowed_address() {
    let (server, connections) = echo_server().await;
    let resolved = Rc::<RefCell<Vec<String>>>::default();
    let names = resolved.clone();
    // A name that resolves to the test server; the rule allows exactly it.
    let options = resolver(move |host| {
        names.borrow_mut().push(host.to_owned());
        Ok(vec![at("127.0.0.1", 4)])
    });
    let proxy = start_public_proxy(PublicProxyOptions { blocked: Some(Rc::new(|address, _| address != "127.0.0.1")), ..options }).await.unwrap();
    let (code, socket) = socks_connect(proxy.port(), "allowed.example", server.port()).await;
    assert_eq!(code, 0);
    let answer = socket.once_data();
    socket.write("ping");
    assert_eq!(answer.await.unwrap(), "echo:ping");
    assert_eq!(connections.get(), 1);
    assert_eq!(*resolved.borrow(), ["allowed.example"]);
    socket.destroy();
    proxy.close().await;
    server.close().await.unwrap();
}

/// refuses a non-CONNECT command
#[rt::test]
async fn refuses_a_non_connect_command() {
    let (server, connections) = echo_server().await;
    let options = PublicProxyOptions { blocked: Some(Rc::new(|address, _| address != "127.0.0.1")), ..Default::default() };
    let proxy = start_public_proxy(options).await.unwrap();
    let socket = net::connected((proxy.port(), "127.0.0.1")).await.unwrap();
    let closed = Deferred::new();
    let gone = closed.clone();
    socket.once_close(move || _ = gone.resolve(()));
    // Greeting and BIND share the stream as before; an allowed local target makes a missing command guard produce a reply instead of a network wait.
    let [high, low] = server.port().to_be_bytes();
    socket.write(&[5u8, 1, 0][..]);
    socket.write(&[5, 2, 0, 1, 127, 0, 0, 1, high, low][..]);
    let all = read(&socket, 12).await;
    assert_eq!(all[..2], [5, 0]);
    assert_eq!(all[3], 7);
    assert_eq!(connections.get(), 0, "an unsupported command never reaches its target");
    socket.resume();
    closed.promise().await;
    proxy.close().await;
    server.close().await.unwrap();
}

// Name resolution (c-ares, bounded)

/// A tiny DNS server on loopback.
struct DnsServer {
    socket: rt::dgram::Socket,
    server: String,
    queries: Rc<Cell<usize>>,
    /// Its first query came.
    queried: Promise<()>,
}
/// Answers A queries from `answers`, AAAA with nothing; `None` answers nothing at all.
async fn dns_server(answers: Option<&'static [(&'static str, [u8; 4])]>) -> DnsServer {
    let socket = create_socket(SocketType::Udp4);
    let queries = Rc::new(Cell::new(0));
    let received = Deferred::new();
    let queried = received.promise();
    let (count, answering) = (queries.clone(), socket.clone());
    socket.on_message(move |message| {
        count.set(count.get() + 1);
        received.resolve(());
        let Some(answers) = answers else { return };
        let data = &message.data;
        // Question: after the 12-byte header, labels until a 0 byte, then type and class.
        let mut at = 12;
        let mut labels = Vec::new();
        while data[at] != 0 {
            let end = at + 1 + usize::from(data[at]);
            labels.push(std::str::from_utf8(&data[at + 1..end]).unwrap());
            at = end;
        }
        let name = labels.join(".");
        let address = answers.iter().find(|(known, _)| data[at + 1..at + 3] == [0, 1] && *known == name).map(|(_, address)| address);
        // NOERROR or NXDOMAIN
        let (flags, count) = if address.is_some() { ([0x81, 0x80], 1) } else { ([0x81, 0x83], 0) };
        let mut reply = [&data[..2], &flags, &[0, 1, 0, count, 0, 0, 0, 0], &data[12..at + 5]].concat();
        if let Some(address) = address {
            reply.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
            reply.extend_from_slice(address);
        }
        answering.send(reply, message.rinfo.port, Some(&message.rinfo.address)).detach();
    });
    socket.bind(0, Some("127.0.0.1")).await.unwrap();
    let server = format!("127.0.0.1:{}", socket.address().unwrap().port);
    DnsServer { socket, server, queries, queried }
}
impl DnsServer {
    fn resolver(&self, timeout_ms: i64) -> Rc<dyn DnsResolver> {
        create_dns_resolver(DnsResolverOptions { servers: Some(vec![self.server.clone()]), timeout_ms: Some(timeout_ms) }).unwrap()
    }
}

/// resolves through c-ares: the servers it is given, never getaddrinfo
#[rt::test]
async fn resolves_through_the_servers_it_is_given() {
    let dns = dns_server(Some(&[("public.example", [93, 184, 216, 34]), ("inside.example", [10, 0, 0, 7])])).await;
    let names = dns.resolver(2000);
    assert_eq!(names.resolve("public.example").await, [at("93.184.216.34", 4)]);
    let lookups = names.clone();
    let resolve: ResolveHost = Rc::new(move |host| {
        let found = lookups.resolve(&host);
        Box::pin(async move { Ok(found.await) })
    });
    assert_eq!(public_addresses("inside.example", &PublicProxyOptions { resolve: Some(resolve), ..Default::default() }).await, None);
    assert_eq!(names.resolve("missing.example").await, []);
    assert!(dns.queries.get() >= 3);
    names.close();
    dns.socket.close();
}

/// a resolver that never answers stalls no file read, and every lookup gives up at its timeout
#[rt::test]
async fn a_resolver_that_never_answers_stalls_no_file_read_and_gives_up_at_its_timeout() {
    let dns = dns_server(None).await;
    let names = dns.resolver(1500);
    let lookups: Vec<_> = (0..8).map(|index| names.resolve(&format!("slow-{index}.example"))).collect();
    dns.queried.clone().await;
    let file = rt::testing::fixture_path("html-preview/public-proxy.test.ts");
    let reads = rt::promise::all((0..8).map(|_| {
        let file = file.clone();
        async move { rt::fs::read_file(&file).await }
    }));
    assert!(reads.await.unwrap().iter().all(|bytes| !bytes.is_empty()));
    assert!(lookups.iter().all(|lookup| !lookup.is_settled()), "the file reads finished while every lookup was still pending");
    tokio::time::pause();
    rt::time::advance(1500).await;
    assert!(lookups.iter().all(Promise::is_settled), "the fake deadline settled active and queued lookups");
    for lookup in lookups {
        assert_eq!(lookup.await, []);
    }
    assert!(dns.queries.get() > 0);
    names.close();
    dns.socket.close();
}

/// closing cancels what is still in flight, and a closed resolver answers nothing
#[rt::test]
async fn closing_cancels_what_is_still_in_flight_and_a_closed_resolver_answers_nothing() {
    let dns = dns_server(None).await;
    let names = dns.resolver(30_000);
    let pending = names.resolve("slow.example");
    names.close();
    settle().await;
    assert_eq!(pending.peek(), Some(vec![]), "close settled the lookup without firing its timeout");
    assert_eq!(names.resolve("after.example").await, []);
    dns.socket.close();
}

/// closing answers the lookups still waiting for a slot too, at once
#[rt::test]
async fn closing_answers_the_lookups_still_waiting_for_a_slot_too() {
    let dns = dns_server(None).await;
    let names = dns.resolver(60_000);
    // Four in flight, three waiting for a slot.
    let pending: Vec<_> = (0..7).map(|index| names.resolve(&format!("slow-{index}.example"))).collect();
    names.close();
    settle().await;
    assert!(pending.iter().all(|lookup| lookup.peek() == Some(vec![])), "close settled active and queued lookups without firing their timeouts");
    dns.socket.close();
}

/// the proxy refuses a name whose lookup times out
#[rt::test]
async fn the_proxy_refuses_a_name_whose_lookup_times_out() {
    let dns = dns_server(None).await;
    let options = PublicProxyOptions { dns_servers: Some(vec![dns.server.clone()]), lookup_timeout_ms: Some(500), ..Default::default() };
    let proxy = start_public_proxy(options).await.unwrap();
    let port = proxy.port();
    let connecting = rt::spawn(async move { socks_connect(port, "slow.example", 443).await });
    dns.queried.clone().await;
    tokio::time::pause();
    let paused = tokio::time::Instant::now();
    rt::time::advance(500).await;
    let (code, socket) = connecting.await;
    assert_eq!(code, SOCKS_REFUSED_BY_RULE);
    // The clock is virtual; the resolver's own two tries would run out at 750 ms.
    let waited = paused.elapsed().as_millis();
    assert!(waited < 600, "the fake deadline sent the SOCKS refusal before any DNS timeout, not after {waited} ms");
    socket.destroy();
    proxy.close().await;
    dns.socket.close();
}

/// `setImmediate`: every promise chain that can go on does.
async fn settle() {
    for _ in 0..8 {
        tick().await;
    }
}
