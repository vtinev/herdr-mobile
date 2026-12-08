//! End-to-end test through the real `herdr-host serve` binary for the
//! `herdr-core` mux service and `herdrctl` (`backend: "herdr-core"`).

mod common;

use common::{client_hello, golden, Client};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

struct Serve {
    child: Child,
    client: Client<ChildStdin>,
}

fn serve(socket: &std::path::Path) -> Serve {
    let mut child = Command::new(env!("CARGO_BIN_EXE_herdr-host"))
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn herdr-host serve");
    let stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let client = Client::connect(stdout, stdin, &client_hello(Some(socket)));
    Serve { child, client }
}

impl Serve {
    fn finish(self) -> Option<i32> {
        let Self { mut child, client } = self;
        drop(client);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.try_wait().expect("wait") {
                return status.code();
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn start_fake_core() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join("default.sock");
    let listener = UnixListener::bind(&sock).expect("bind");
    let terms: Value =
        serde_json::from_str(include_str!("fixtures/herdr_core/terminals_list.json"))
            .expect("terms");
    let doc: Value =
        serde_json::from_str(include_str!("fixtures/herdr_core/doc_herdr_app.json")).expect("doc");

    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let terms = terms.clone();
            let doc = doc.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut writer = stream;
                let mut line = String::new();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    if line.trim().is_empty() {
                        continue;
                    }
                    let req: Value = serde_json::from_str(&line).expect("req");
                    let id = req["id"].clone();
                    let resp = match req["method"].as_str().unwrap_or("") {
                        "hello" => {
                            json!({"jsonrpc":"2.0","id":id,"result":{"core":{"id":"c1"},"version":"0.1.23"}})
                        }
                        "server.status" => {
                            json!({"jsonrpc":"2.0","id":id,"result":{"version":"0.1.23","live":3}})
                        }
                        "terminal.list" => json!({"jsonrpc":"2.0","id":id,"result":terms}),
                        "doc.get" => json!({"jsonrpc":"2.0","id":id,"result":doc}),
                        "events.subscribe" => {
                            let ack = json!({"jsonrpc":"2.0","id":id,"result":{"seq":1,"terminals":terms["terminals"]}});
                            let _ = writeln!(writer, "{ack}");
                            continue;
                        }
                        _ => {
                            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"not found"}})
                        }
                    };
                    if writeln!(writer, "{resp}").is_err() {
                        break;
                    }
                }
            });
        }
    });
    (dir, sock)
}

#[test]
fn herdr_core_mux_and_herdrctl_work_through_the_real_binary() {
    let (_dir, sock) = start_fake_core();
    let mut s = serve(&sock);
    let status = s
        .client
        .hello
        .services
        .get("herdr-core")
        .expect("herdr-core service in HELLO");
    assert!(status.available, "{status:?}");

    let golden = golden();
    let c = &mut s.client;
    let mux = c.open(
        "herdr-core",
        "mux",
        &json!({"projections": golden["args"]["projections"], "delta": golden["args"]["delta"]}),
        false,
    );
    assert_eq!(c.msg(mux), json!({"ready": true}));
    c.send_msg(
        mux,
        &json!({"id": "m1", "method": "session.snapshot", "params": {}}),
    );
    let answer = c.msg(mux);
    assert_eq!(answer["id"], "m1");
    let rows = answer["result"]["snapshot"]["rows"]
        .as_array()
        .expect("rows");
    assert!(
        rows.iter()
            .filter_map(Value::as_str)
            .any(|r| r.contains("wsl-cleanup")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .filter_map(Value::as_str)
            .any(|r| r.contains("Run git push?")),
        "{rows:?}"
    );

    // herdrctl status reports running=true for the herdr-core socket.
    let ctl = c.open(
        "herdrctl",
        "status",
        &json!({"backend": "herdr-core"}),
        false,
    );
    let ctl_ans = c.msg(ctl);
    assert_eq!(ctl_ans["running"], true);
    assert_eq!(ctl_ans["socket"], sock.display().to_string());

    assert_eq!(s.finish(), Some(0));
}
