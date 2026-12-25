use rt_core::promise::Deferred;
use rt_core::runtime::run_test;
use rt_process::dgram::*;
use std::cell::RefCell;
use std::rc::Rc;

#[test]
fn messages_go_both_ways() {
    run_test(false, async {
        let server = create_socket(SocketType::Udp4);
        server.bind(0, Some("127.0.0.1")).await.unwrap();
        let at = server.address().unwrap();
        assert_eq!((at.address.as_str(), at.family.as_str()), ("127.0.0.1", "IPv4"));
        let s = server.clone();
        server.on_message(move |m| {
            assert_eq!((m.rinfo.size, m.rinfo.family), (m.data.len(), "IPv4"));
            s.send([b"re:", &m.data[..]].concat(), m.rinfo.port, Some(&m.rinfo.address)).detach();
        });
        let client = create_socket(SocketType::Udp4);
        let (got, both) = (Rc::new(RefCell::new(vec![])), Deferred::new());
        let done = both.promise();
        let g = got.clone();
        client.on_message(move |m| {
            g.borrow_mut().push(String::from_utf8(m.data.clone()).unwrap());
            if g.borrow().len() == 2 {
                both.resolve(());
            }
        });
        assert_eq!(client.send("one", at.port, None).await.unwrap(), 3);
        assert_eq!(client.send("", at.port, Some("localhost")).await.unwrap(), 0);
        done.await;
        got.borrow_mut().sort();
        assert_eq!(*got.borrow(), ["re:", "re:one"]);
        client.set_broadcast(true).unwrap();
        client.set_ttl(3).unwrap();
        let closed = Deferred::new();
        let end = closed.promise();
        client.on_close(move || {
            closed.resolve(());
        });
        client.close();
        end.await;
        server.close();
    });
}

/// Texts taken from Node 24.
#[test]
fn errors_read_as_nodes() {
    run_test(false, async {
        let a = create_socket(SocketType::Udp4);
        a.bind(0, Some("127.0.0.1")).await.unwrap();
        let port = a.address().unwrap().port;
        let e = create_socket(SocketType::Udp4).bind(port, Some("127.0.0.1")).await.unwrap_err();
        assert_eq!((e.message(), e.code()), (format!("bind EADDRINUSE 127.0.0.1:{port}").as_str(), Some("EADDRINUSE")));
        assert_eq!(e.prop("syscall").and_then(|v| v.as_str()), Some("bind"));
        let e = create_socket(SocketType::Udp4).bind(0, Some("8.8.8.8")).await.unwrap_err();
        assert_eq!(e.message(), "bind EADDRNOTAVAIL 8.8.8.8");
        let e = a.send(vec![0; 70000], port, Some("127.0.0.1")).await.unwrap_err();
        assert_eq!((e.message(), e.code()), (format!("send EMSGSIZE 127.0.0.1:{port}").as_str(), Some("EMSGSIZE")));
        // Broadcasting has to be allowed first.
        let b = create_socket(SocketType::Udp4);
        b.bind(0, None).await.unwrap();
        assert_eq!(b.send("x", 9, Some("255.255.255.255")).await.unwrap_err().message(), "send EACCES 255.255.255.255:9");
        a.close();
        b.close();
        assert_eq!(a.send("x", port, None).await.unwrap_err().message(), "Not running");
    });
}
