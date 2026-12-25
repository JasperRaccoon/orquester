//! Alone in its process: the umask belongs to every thread.
use rt_core::runtime::run_test;
use rt_process::net::*;
use rt_process::process::umask;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;

#[test]
fn a_umask_around_listen_decides_the_sockets_mode() {
    run_test(false, async {
        let dir = std::env::temp_dir().join(format!("rt-umask-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("m.sock").to_string_lossy().into_owned();
        let mut got = vec![];
        for mask in [0o177, 0o022] {
            let s = create_server(ServerOptions::default(), |_| ());
            let old = umask(mask);
            let up = s.listen(&path);
            umask(old);
            up.await.unwrap();
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            let address = serde_json::to_string(&s.address()).unwrap().replace(&*dir.to_string_lossy(), "<dir>");
            s.close().await.unwrap();
            got.push(json!([mode, serde_json::from_str::<Value>(&address).unwrap(), std::path::Path::new(&path).exists()]));
        }
        std::fs::remove_dir_all(&dir).unwrap();
        let golden: Value = serde_json::from_str(include_str!("golden/net.json")).unwrap();
        assert_eq!(Value::Array(got), golden["unixServer"]);
    });
}
