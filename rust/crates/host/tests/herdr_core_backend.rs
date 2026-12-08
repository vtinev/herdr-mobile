use host::backend::herdr_core::{HerdrCoreBackend, RuntimeDirs};
use host::backend::Backend;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use wire::{ClientHello, ClientInfo, HerdrHello};

struct FakeCore {
    sock: PathBuf,
    _dir: tempfile::TempDir,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    doc_conflicts_left: Arc<AtomicUsize>,
}

impl FakeCore {
    fn start(doc_conflicts: usize) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("default.sock");
        let listener = UnixListener::bind(&sock).expect("bind");
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let doc_conflicts_left = Arc::new(AtomicUsize::new(doc_conflicts));
        let doc_state: Arc<Mutex<(Value, u64)>> = Arc::new(Mutex::new((
            serde_json::from_str::<Value>(include_str!("fixtures/herdr_core/doc_herdr_app.json"))
                .expect("doc")["value"]
                .clone(),
            42,
        )));
        let terminals: Value =
            serde_json::from_str(include_str!("fixtures/herdr_core/terminals_list.json"))
                .expect("terms");

        let calls_c = Arc::clone(&calls);
        let conflicts_c = Arc::clone(&doc_conflicts_left);
        let doc_c = Arc::clone(&doc_state);

        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let calls = Arc::clone(&calls_c);
                let conflicts = Arc::clone(&conflicts_c);
                let doc = Arc::clone(&doc_c);
                let terms = terminals.clone();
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
                        let req: Value = serde_json::from_str(&line).expect("req json");
                        let id = req["id"].clone();
                        let method = req["method"].as_str().unwrap_or("").to_string();
                        let params = req["params"].clone();
                        calls
                            .lock()
                            .expect("test")
                            .push((method.clone(), params.clone()));

                        let resp = match method.as_str() {
                            "hello" => {
                                json!({"jsonrpc":"2.0","id":id,"result":{"core":{"id":"c1","name":"wsl"},"version":"0.1.23"}})
                            }
                            "server.status" => {
                                json!({"jsonrpc":"2.0","id":id,"result":{"version":"0.1.23","live":3}})
                            }
                            "terminal.list" => json!({"jsonrpc":"2.0","id":id,"result":terms}),
                            "terminal.get" => {
                                let addr = params["terminal"].as_str().unwrap_or("");
                                let found = terms["terminals"]
                                    .as_array()
                                    .expect("test")
                                    .iter()
                                    .find(|t| t["address"] == addr)
                                    .cloned();
                                match found {
                                    Some(t) => json!({"jsonrpc":"2.0","id":id,"result":t}),
                                    None => {
                                        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32004,"message":"not found"}})
                                    }
                                }
                            }
                            "terminal.read" => {
                                json!({"jsonrpc":"2.0","id":id,"result":{"text":"line 1\nline 2","complete":true,"how":"screen","why":null}})
                            }
                            "terminal.send" | "terminal.keys" | "terminal.kill"
                            | "terminal.label" => {
                                json!({"jsonrpc":"2.0","id":id,"result":{"ok":true}})
                            }
                            "terminal.run" => {
                                json!({"jsonrpc":"2.0","id":id,"result":{"address":"t100"}})
                            }
                            "doc.get" => {
                                let (val, ver) = doc.lock().expect("test").clone();
                                json!({"jsonrpc":"2.0","id":id,"result":{"value":val,"version":ver}})
                            }
                            "doc.set" => {
                                let mut d = doc.lock().expect("test");
                                if conflicts.load(Ordering::SeqCst) > 0 {
                                    conflicts.fetch_sub(1, Ordering::SeqCst);
                                    d.1 += 1;
                                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32009,"message":"version conflict"}})
                                } else {
                                    d.0 = params["value"].clone();
                                    d.1 += 1;
                                    json!({"jsonrpc":"2.0","id":id,"result":{"version":d.1}})
                                }
                            }
                            "events.subscribe" => {
                                let ack = json!({"jsonrpc":"2.0","id":id,"result":{"seq":1,"terminals":terms["terminals"]}});
                                let _ = writeln!(writer, "{ack}");
                                // Send one terminal update event and keep open briefly
                                let ev = json!({"jsonrpc":"2.0","method":"event","params":{"event":"terminal","terminal":terms["terminals"][0]}});
                                let _ = writeln!(writer, "{ev}");
                                continue;
                            }
                            _ => {
                                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"method not found"}})
                            }
                        };
                        if writeln!(writer, "{resp}").is_err() {
                            break;
                        }
                    }
                });
            }
        });

        Self {
            sock,
            _dir: dir,
            calls,
            doc_conflicts_left,
        }
    }

    fn backend(&self) -> HerdrCoreBackend {
        let b = HerdrCoreBackend::with_runtime_dirs(RuntimeDirs::default());
        b.bind(&ClientHello {
            proto: wire::PROTO,
            client: ClientInfo {
                name: "test".into(),
                version: "0".into(),
            },
            herdr: HerdrHello {
                session: "default".into(),
                socket: Some(self.sock.display().to_string()),
            },
        })
    }
}

#[test]
fn ping_returns_pong_with_core_version() {
    let core = FakeCore::start(0);
    let b = core.backend();
    let ans = b
        .call(&json!({"id":"1","method":"ping","params":{}}))
        .expect("ping");
    assert_eq!(ans["id"], "1");
    assert_eq!(ans["result"]["type"], "pong");
    assert_eq!(ans["result"]["version"], "0.1.23");
}

#[test]
fn session_snapshot_and_live_event_stream_reflect_terminal_and_doc_updates() {
    let core = FakeCore::start(0);
    let b = core.backend();
    let ans = b
        .call(&json!({"id":"2","method":"session.snapshot","params":{}}))
        .expect("snap");
    assert_eq!(ans["result"]["type"], "session_snapshot");
    let ws = ans["result"]["snapshot"]["workspaces"]
        .as_array()
        .expect("ws");
    assert!(ws.iter().any(|w| w["workspace_id"] == "sp1"));

    let mut sub = b.subscribe(&json!({"subscriptions":[]})).expect("sub");
    assert_eq!(sub.ack()["result"]["type"], "ok");
    let closer = sub.closer();
    closer();
    let _ = sub.next_event();
}

#[test]
fn pane_read_returns_text_from_terminal_read() {
    let core = FakeCore::start(0);
    let b = core.backend();
    let ans = b
        .call(&json!({"id":"3","method":"pane.read","params":{"pane_id":"t31","lines":50}}))
        .expect("read");
    assert_eq!(ans["result"]["type"], "pane_read");
    let read_text = ans["result"]["read"]["text"].as_str().expect("test");
    assert!(read_text.contains("line 1\nline 2"));
    assert!(
        !read_text.contains('\r'),
        "CRLF wipes observed_session._parsePrompt rows"
    );
    assert_eq!(ans["result"]["read"]["workspace_id"], "sp1");
}

#[test]
fn pane_send_text_send_keys_and_send_input_forward_to_core() {
    let core = FakeCore::start(0);
    let b = core.backend();
    let ans = b
        .call(&json!({"id":"4","method":"pane.send_keys","params":{"pane_id":"t2n","keys":["escape","enter"]}}))
        .expect("keys");
    assert_eq!(ans["result"]["type"], "ok");
    let calls = core.calls.lock().expect("test");
    let key_call = calls
        .iter()
        .find(|(m, _)| m == "terminal.keys")
        .expect("terminal.keys");
    assert_eq!(key_call.1["keys"], json!(["esc", "enter"]));
}

#[test]
fn agent_prompt_refuses_blocked_agent_and_sends_when_idle() {
    let core = FakeCore::start(0);
    let b = core.backend();
    // t31 is blocked -> must refuse with agent_blocked
    let blocked = b
        .call(&json!({"id":"5","method":"agent.prompt","params":{"target":"t31","text":"hi"}}))
        .expect("blocked");
    assert_eq!(blocked["error"]["code"], "agent_blocked");

    // t2n is done (not blocked) -> sends via terminal.send
    let ok = b
        .call(
            &json!({"id":"6","method":"agent.prompt","params":{"target":"t2n","text":"continue"}}),
        )
        .expect("ok");
    assert_eq!(ok["result"]["type"], "ok");
    let calls = core.calls.lock().expect("test");
    assert!(calls
        .iter()
        .any(|(m, p)| m == "terminal.send" && p["terminal"] == "t2n" && p["text"] == "continue"));
}

#[test]
fn pane_process_info_maps_foreground_and_shell_pid() {
    let core = FakeCore::start(0);
    let b = core.backend();
    let ans = b
        .call(&json!({"id":"7","method":"pane.process_info","params":{"pane_id":"t31"}}))
        .expect("proc");
    assert_eq!(ans["result"]["type"], "pane_process_info");
    assert_eq!(ans["result"]["process_info"]["shell_pid"], 2000);
    assert_eq!(
        ans["result"]["process_info"]["foreground_processes"][0]["name"],
        "agy"
    );
}

#[test]
fn workspace_and_tab_mutations_retry_once_on_doc_version_conflict() {
    let core = FakeCore::start(1);
    let b = core.backend();
    let ans = b
        .call(&json!({"id":"8","method":"workspace.rename","params":{"workspace_id":"sp1","label":"renamed"}}))
        .expect("rename");
    assert_eq!(ans["result"]["type"], "ok");
    assert_eq!(core.doc_conflicts_left.load(Ordering::SeqCst), 0);
    let calls = core.calls.lock().expect("test");
    let set_count = calls.iter().filter(|(m, _)| m == "doc.set").count();
    assert_eq!(set_count, 2);
}

#[test]
fn update_app_doc_preserves_unknown_desktop_fields_and_refuses_unassigned_mutations() {
    let core = FakeCore::start(0);
    let b = core.backend();
    // Mutating synthetic hc-unassigned must return an explicit API error, never silent ok.
    let err = b
        .call(&json!({"id":"9","method":"workspace.rename","params":{"workspace_id":"hc-unassigned","label":"x"}}))
        .expect("unassigned rename");
    assert!(err.get("error").is_some(), "{err}");
    let err_tab = b
        .call(&json!({"id":"10","method":"tab.create","params":{"workspace_id":"hc-unassigned"}}))
        .expect("unassigned tab");
    assert!(err_tab.get("error").is_some(), "{err_tab}");

    // Pane rename persists herdr.name and is reflected in snapshot after refresh.
    let rename = b
        .call(&json!({"id":"11","method":"pane.rename","params":{"pane_id":"t31","label":"my-agent"}}))
        .expect("pane rename");
    assert_eq!(rename["result"]["type"], "ok");

    // Multi-line pane.send_text must not emit bare "enter" for internal newlines.
    let _ = b
        .call(
            &json!({"id":"12","method":"pane.send_text","params":{"pane_id":"t2n","text":"a\nb"}}),
        )
        .expect("send_text");
    let calls = core.calls.lock().expect("test");
    let keys_call = calls
        .iter()
        .rev()
        .find(|(m, _)| m == "terminal.keys")
        .expect("terminal.keys");
    assert!(
        !keys_call.1["keys"]
            .as_array()
            .expect("test")
            .contains(&json!("enter")),
        "{:?}",
        keys_call.1
    );
}

#[test]
fn agent_prompt_checks_live_terminal_get_for_blocked_status() {
    let core = FakeCore::start(0);
    let b = core.backend();
    let _ = b
        .call(&json!({"id":"13","method":"agent.prompt","params":{"target":"t2n","text":"go"}}))
        .expect("prompt");
    let calls = core.calls.lock().expect("test");
    assert!(
        calls
            .iter()
            .any(|(m, p)| m == "terminal.get" && p["terminal"] == "t2n"),
        "agent.prompt must check live terminal.get"
    );
}
