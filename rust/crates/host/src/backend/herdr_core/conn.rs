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
    #[must_use]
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
}
