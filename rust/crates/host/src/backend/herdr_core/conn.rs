//! Plain newline-delimited JSON-RPC 2.0 client for `herdr-core`'s Unix socket.

use crate::backend::BackendError;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_LINE: u64 = 64 << 20;

/// Why a JSON-RPC call to `herdr-core` failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RpcError {
    Api {
        code: i64,
        message: String,
        data: Option<Value>,
    },
    Backend(BackendError),
}

impl From<RpcError> for BackendError {
    fn from(e: RpcError) -> Self {
        match e {
            RpcError::Backend(b) => b,
            RpcError::Api { message, .. } => BackendError::Failed(message),
        }
    }
}

fn io_failed(e: std::io::Error) -> BackendError {
    match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
            BackendError::Failed("herdr-core did not answer in time".to_string())
        }
        _ => BackendError::Failed(e.to_string()),
    }
}

fn read_line<R: BufRead>(reader: &mut R) -> Result<Option<Vec<u8>>, BackendError> {
    let mut line = Vec::new();
    let n = reader
        .by_ref()
        .take(MAX_LINE)
        .read_until(b'\n', &mut line)
        .map_err(io_failed)?;
    if n == 0 {
        return Ok(None);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Ok(Some(line))
}

fn parse_rpc_result(resp: Value) -> Result<Value, RpcError> {
    if let Some(err) = resp.get("error").filter(|v| !v.is_null()) {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("herdr-core error")
            .to_string();
        let data = err.get("data").cloned();
        return Err(RpcError::Api {
            code,
            message,
            data,
        });
    }
    Ok(resp.get("result").cloned().unwrap_or(Value::Null))
}

/// Request/response JSON-RPC 2.0 client over `herdr-core`'s Unix socket.
pub struct RpcClient {
    io: Mutex<BufReader<UnixStream>>,
    next_id: AtomicU64,
}

impl std::fmt::Debug for RpcClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RpcClient").finish_non_exhaustive()
    }
}

impl RpcClient {
    /// Connects to `herdr-core` at `path` and verifies it via `hello`.
    ///
    /// # Errors
    /// Returns [`BackendError`] if the socket cannot be reached or `hello` fails.
    pub fn connect(path: &Path) -> Result<Self, BackendError> {
        let stream = UnixStream::connect(path).map_err(|e| {
            BackendError::Unavailable(format!(
                "cannot reach herdr-core at {}: {e}",
                path.display()
            ))
        })?;
        stream
            .set_read_timeout(Some(ANSWER_TIMEOUT))
            .and_then(|()| stream.set_write_timeout(Some(ANSWER_TIMEOUT)))
            .map_err(io_failed)?;
        let client = Self {
            io: Mutex::new(BufReader::new(stream)),
            next_id: AtomicU64::new(1),
        };
        client
            .call("hello", json!({}))
            .map_err(BackendError::from)?;
        Ok(client)
    }

    /// Sends one JSON-RPC 2.0 request and returns its `result`.
    ///
    /// # Errors
    /// Returns [`RpcError`] on JSON-RPC error or transport failure.
    pub fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_vec(&req)
            .map_err(|e| RpcError::Backend(BackendError::Failed(e.to_string())))?;
        line.push(b'\n');

        let mut reader = self.io.lock().unwrap_or_else(PoisonError::into_inner);
        reader
            .get_ref()
            .write_all(&line)
            .map_err(|e| RpcError::Backend(io_failed(e)))?;

        loop {
            let raw = read_line(&mut *reader)
                .map_err(RpcError::Backend)?
                .ok_or_else(|| {
                    RpcError::Backend(BackendError::Failed(
                        "herdr-core closed the connection without answering".to_string(),
                    ))
                })?;
            if raw.is_empty() {
                continue;
            }
            let resp: Value = serde_json::from_slice(&raw).map_err(|e| {
                RpcError::Backend(BackendError::Failed(format!(
                    "herdr-core sent non-JSON response: {e}"
                )))
            })?;
            // Skip stray notifications if any appear on the connection.
            if resp.get("id").is_none() {
                continue;
            }
            return parse_rpc_result(resp);
        }
    }
    /// Writes raw bytes to a live terminal using a short-lived framed
    /// `terminal.attach` channel (`DATA` then `CLOSE`).
    ///
    /// # Errors
    /// Returns [`BackendError`] if framed handshake, attach, or write fails.
    pub fn write_terminal_bytes(
        path: &Path,
        terminal: &str,
        bytes: &[u8],
    ) -> Result<(), BackendError> {
        let mut stream = UnixStream::connect(path).map_err(|e| {
            BackendError::Unavailable(format!(
                "cannot reach herdr-core at {}: {e}",
                path.display()
            ))
        })?;
        stream
            .set_read_timeout(Some(ANSWER_TIMEOUT))
            .and_then(|()| stream.set_write_timeout(Some(ANSWER_TIMEOUT)))
            .map_err(io_failed)?;

        // 1. Switch connection into framed mode via plain JSON-RPC hello.
        let hello =
            json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": {"framed": true}});
        let mut line =
            serde_json::to_vec(&hello).map_err(|e| BackendError::Failed(e.to_string()))?;
        line.push(b'\n');
        stream.write_all(&line).map_err(io_failed)?;

        let mut reader = BufReader::new(stream.try_clone().map_err(io_failed)?);
        let raw = read_line(&mut reader)?.ok_or_else(|| {
            BackendError::Failed("herdr-core closed before framed hello reply".to_string())
        })?;
        let resp: Value = serde_json::from_slice(&raw).map_err(|e| {
            BackendError::Failed(format!("herdr-core sent non-JSON framed hello: {e}"))
        })?;
        let hello_res = parse_rpc_result(resp).map_err(BackendError::from)?;
        if hello_res.get("framed").and_then(Value::as_bool) != Some(true) {
            return Err(BackendError::Failed(
                "herdr-core did not enable framed mode".to_string(),
            ));
        }

        // 2. Send terminal.attach on channel 0 (DATA = kind 0).
        let attach = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "terminal.attach",
            "params": {
                "terminal": terminal,
                "cols": 80,
                "rows": 24,
                "observe": false,
                "resumed": true,
                "history": 0,
            },
        });
        let attach_bytes =
            serde_json::to_vec(&attach).map_err(|e| BackendError::Failed(e.to_string()))?;
        write_frame(&mut stream, 0, 0, &attach_bytes)?;

        // 3. Read frames until channel-0 DATA response for id 2 arrives.
        let ch = loop {
            let (frame_ch, kind, payload) = read_frame(&mut reader)?;
            if frame_ch == 0 && kind == 0 {
                let v: Value = serde_json::from_slice(&payload).map_err(|e| {
                    BackendError::Failed(format!("herdr-core sent non-JSON attach reply: {e}"))
                })?;
                if v.get("id").and_then(Value::as_u64) == Some(2) {
                    let res = parse_rpc_result(v).map_err(BackendError::from)?;
                    let ch = res
                        .get("channel")
                        .and_then(Value::as_u64)
                        .and_then(|c| u32::try_from(c).ok())
                        .ok_or_else(|| {
                            BackendError::Failed("terminal.attach returned no channel".to_string())
                        })?;
                    break ch;
                }
            }
        };

        // 4. Send raw bytes as DATA (kind 0) on channel `ch`, then CLOSE (kind 2).
        if !bytes.is_empty() {
            write_frame(&mut stream, ch, 0, bytes)?;
        }
        write_frame(&mut stream, ch, 2, &[])?;
        stream.flush().map_err(io_failed)?;
        Ok(())
    }
}

fn write_frame<W: Write>(
    w: &mut W,
    channel: u32,
    kind: u8,
    payload: &[u8],
) -> Result<(), BackendError> {
    let len = u32::try_from(payload.len())
        .map_err(|_| BackendError::Failed("framed payload exceeds u32".to_string()))?;
    let mut hdr = [0u8; 9];
    hdr[0..4].copy_from_slice(&channel.to_le_bytes());
    hdr[4] = kind;
    hdr[5..9].copy_from_slice(&len.to_le_bytes());
    w.write_all(&hdr).map_err(io_failed)?;
    if !payload.is_empty() {
        w.write_all(payload).map_err(io_failed)?;
    }
    Ok(())
}

fn read_frame<R: Read>(r: &mut R) -> Result<(u32, u8, Vec<u8>), BackendError> {
    let mut hdr = [0u8; 9];
    r.read_exact(&mut hdr).map_err(io_failed)?;
    let channel = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let kind = hdr[4];
    let len = u32::from_le_bytes([hdr[5], hdr[6], hdr[7], hdr[8]]) as usize;
    if len as u64 > MAX_LINE {
        return Err(BackendError::Failed("framed payload too large".to_string()));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        r.read_exact(&mut payload).map_err(io_failed)?;
    }
    Ok((channel, kind, payload))
}

/// Live `events.subscribe` notification stream on a dedicated Unix socket.
pub struct EventStream {
    reader: BufReader<UnixStream>,
    ack: Value,
}

impl EventStream {
    /// Opens a dedicated connection and calls `events.subscribe`.
    ///
    /// # Errors
    /// Returns [`BackendError`] if subscribing fails.
    pub fn subscribe(path: &Path, docs: &[&str]) -> Result<Self, BackendError> {
        let stream = UnixStream::connect(path).map_err(|e| {
            BackendError::Unavailable(format!(
                "cannot reach herdr-core at {}: {e}",
                path.display()
            ))
        })?;
        stream
            .set_read_timeout(Some(ANSWER_TIMEOUT))
            .and_then(|()| stream.set_write_timeout(Some(ANSWER_TIMEOUT)))
            .map_err(io_failed)?;
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "events.subscribe",
            "params": {"docs": docs},
        });
        let mut line = serde_json::to_vec(&req).map_err(|e| BackendError::Failed(e.to_string()))?;
        line.push(b'\n');
        (&stream).write_all(&line).map_err(io_failed)?;
        let mut reader = BufReader::new(stream);
        let raw = read_line(&mut reader)?.ok_or_else(|| {
            BackendError::Failed("herdr-core closed before acknowledging subscribe".to_string())
        })?;
        let resp: Value = serde_json::from_slice(&raw).map_err(|e| {
            BackendError::Failed(format!("herdr-core sent non-JSON subscribe ack: {e}"))
        })?;
        let ack = parse_rpc_result(resp).map_err(BackendError::from)?;
        reader.get_ref().set_read_timeout(None).map_err(io_failed)?;
        Ok(Self { reader, ack })
    }

    /// The initial `SubscribeResult` returned by `events.subscribe`.
    #[must_use]
    pub fn ack(&self) -> Value {
        self.ack.clone()
    }

    /// Reads the next event notification payload; `None` on clean EOF/close.
    pub fn next_event(&mut self) -> Option<Result<Value, BackendError>> {
        loop {
            let line = match read_line(&mut self.reader) {
                Ok(Some(line)) => line,
                Ok(None) => return None,
                Err(e) => return Some(Err(e)),
            };
            if line.is_empty() {
                continue;
            }
            return match serde_json::from_slice::<Value>(&line) {
                Ok(v) => Some(Ok(v)),
                Err(e) => Some(Err(BackendError::Failed(format!(
                    "herdr-core sent non-JSON event: {e}"
                )))),
            };
        }
    }

    /// Thread-safe handle that shuts down the underlying socket to unblock reads.
    pub fn closer(&self) -> Box<dyn Fn() + Send + Sync> {
        match self.reader.get_ref().try_clone() {
            Ok(stream) => Box::new(move || {
                let _ = stream.shutdown(Shutdown::Both);
            }),
            Err(_) => Box::new(|| {}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    #[test]
    fn rpc_client_roundtrips_hello_and_maps_jsonrpc_errors() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("default.sock");
        let listener = UnixListener::bind(&sock).expect("bind");

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            // 1. hello
            reader.read_line(&mut line).expect("read hello");
            let req: Value = serde_json::from_str(&line).expect("json");
            assert_eq!(req["method"], "hello");
            let resp = json!({"jsonrpc": "2.0", "id": req["id"], "result": {"core": {"id": "c1"}}});
            writeln!(stream, "{resp}").expect("write hello");
            // 2. server.status
            line.clear();
            reader.read_line(&mut line).expect("read status");
            let req: Value = serde_json::from_str(&line).expect("json");
            assert_eq!(req["method"], "server.status");
            let resp = json!({"jsonrpc": "2.0", "id": req["id"], "result": {"version": "0.1.23"}});
            writeln!(stream, "{resp}").expect("write status");
            // 3. error response
            line.clear();
            reader.read_line(&mut line).expect("read bad");
            let req: Value = serde_json::from_str(&line).expect("json");
            let resp = json!({"jsonrpc": "2.0", "id": req["id"], "error": {"code": -32001, "message": "conflict"}});
            writeln!(stream, "{resp}").expect("write err");
        });

        let client = RpcClient::connect(&sock).expect("connect");
        let status = client.call("server.status", json!({})).expect("status");
        assert_eq!(status["version"], "0.1.23");
        let err = client.call("doc.set", json!({})).expect_err("conflict");
        assert!(
            matches!(err, RpcError::Api { code: -32001, ref message, .. } if message == "conflict")
        );
        server.join().expect("server");
    }

    #[test]
    fn write_terminal_bytes_sends_framed_attach_data_and_close() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("default.sock");
        let listener = UnixListener::bind(&sock).expect("bind");
        let want_path = "/home/kali_linux/.herdr-mobile/inbox/12aaf/Screenshot_1.jpg";

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            // 1. Plain hello with framed: true
            let mut line = String::new();
            reader.read_line(&mut line).expect("hello");
            let req: Value = serde_json::from_str(&line).expect("json");
            assert_eq!(req["method"], "hello");
            assert_eq!(req["params"]["framed"], true);
            let resp = json!({"jsonrpc":"2.0","id":req["id"],"result":{"framed":true}});
            writeln!(stream, "{resp}").expect("write hello");

            // 2. Framed channel-0 DATA: terminal.attach
            let mut hdr = [0u8; 9];
            reader.read_exact(&mut hdr).expect("attach hdr");
            let ch = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
            let kind = hdr[4];
            let len = u32::from_le_bytes([hdr[5], hdr[6], hdr[7], hdr[8]]) as usize;
            assert_eq!((ch, kind), (0, 0));
            let mut payload = vec![0u8; len];
            reader.read_exact(&mut payload).expect("attach payload");
            let attach_req: Value = serde_json::from_slice(&payload).expect("attach json");
            assert_eq!(attach_req["method"], "terminal.attach");
            assert_eq!(attach_req["params"]["terminal"], "t31");
            assert_eq!(attach_req["params"]["history"], 0);
            assert_eq!(attach_req["params"]["resumed"], true);
            assert!(attach_req["params"]["cols"].as_u64().is_some());
            assert!(attach_req["params"]["rows"].as_u64().is_some());

            // Reply with channel 7 on channel-0 DATA
            let reply = serde_json::to_vec(
                &json!({"jsonrpc":"2.0","id":attach_req["id"],"result":{"channel":7}}),
            )
            .expect("ser");
            let mut out = Vec::with_capacity(9 + reply.len());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.push(0u8);
            out.extend_from_slice(&(reply.len() as u32).to_le_bytes());
            out.extend_from_slice(&reply);
            stream.write_all(&out).expect("write attach reply");

            // 3. Framed channel-7 DATA with exact path bytes
            reader.read_exact(&mut hdr).expect("data hdr");
            let ch = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
            let kind = hdr[4];
            let len = u32::from_le_bytes([hdr[5], hdr[6], hdr[7], hdr[8]]) as usize;
            assert_eq!((ch, kind), (7, 0));
            let mut data = vec![0u8; len];
            reader.read_exact(&mut data).expect("data payload");
            assert_eq!(String::from_utf8(data).expect("utf8"), want_path);

            // 4. Framed channel-7 CLOSE
            reader.read_exact(&mut hdr).expect("close hdr");
            let ch = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
            let kind = hdr[4];
            assert_eq!((ch, kind), (7, 2));
        });

        RpcClient::write_terminal_bytes(&sock, "t31", want_path.as_bytes()).expect("write");
        server.join().expect("server");
    }
}
