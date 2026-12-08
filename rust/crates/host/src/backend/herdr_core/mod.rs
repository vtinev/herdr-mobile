//! herdr-core (`hc`) as a [`Backend`]: machines running the modern decoupled
//! `herdr-core` runtime (and `herdr-app` desktop GUI). The backend speaks
//! herdr's vocabulary to the mobile app and plain newline-delimited JSON-RPC
//! 2.0 over `herdr-core`'s local Unix socket.

pub mod conn;
pub mod keys;
pub mod live;
pub mod methods;
pub mod model;
pub mod translate;

use crate::backend::herdr::is_safe_session;
use crate::backend::{Availability, Backend, BackendError, EventSource};
use serde_json::Value;
use std::collections::HashMap;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
use wire::{ClientHello, HerdrHello};

/// The longest path a unix socket address holds (`sun_path` is 108 with its NUL).
pub const MAX_SOCKET_PATH: usize = 107;

/// Where `herdr-core`'s socket may be, read from the environment when looked for.
#[derive(Clone, Debug, Default)]
pub struct RuntimeDirs {
    /// `$HERDR_CORE_SOCKET` (explicit socket path override).
    pub herdr_core_socket: Option<PathBuf>,
    /// `$XDG_RUNTIME_DIR` (socket is `<dir>/herdr-core/<session>.sock`).
    pub xdg_runtime_dir: Option<PathBuf>,
    /// The user's uid, for `/run/user/<uid>/herdr-core/<session>.sock` on Linux.
    pub uid: Option<u32>,
}

impl RuntimeDirs {
    #[must_use]
    pub fn from_env() -> Self {
        let var = |k: &str| {
            std::env::var_os(k)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        Self {
            herdr_core_socket: var("HERDR_CORE_SOCKET"),
            xdg_runtime_dir: var("XDG_RUNTIME_DIR"),
            uid: cfg!(target_os = "linux").then(|| rustix::process::getuid().as_raw()),
        }
    }

    fn candidates(&self, session: &str) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Some(p) = &self.herdr_core_socket {
            out.push(p.clone());
        }
        let sock_name = format!("{session}.sock");
        if let Some(xdg) = &self.xdg_runtime_dir {
            out.push(xdg.join("herdr-core").join(&sock_name));
        }
        if let Some(uid) = self.uid {
            let fallback = PathBuf::from(format!("/run/user/{uid}/herdr-core/{sock_name}"));
            if !out.contains(&fallback) {
                out.push(fallback);
            }
        }
        out
    }
}

fn validate_explicit_socket(s: &str) -> Result<PathBuf, String> {
    if !s.starts_with('/') || s.contains('\0') {
        return Err("herdr-core socket path must be absolute".to_string());
    }
    if s.len() > MAX_SOCKET_PATH {
        return Err(format!(
            "herdr-core socket path is over {MAX_SOCKET_PATH} bytes"
        ));
    }
    Ok(PathBuf::from(s))
}

/// Resolves `herdr-core`'s Unix socket for `session`, preferring an explicit
/// `socket` override, then `$HERDR_CORE_SOCKET`, then `$XDG_RUNTIME_DIR`,
/// then `/run/user/<uid>` on Linux.
///
/// # Errors
/// Returns a human-readable reason when the session name or path is invalid, or
/// no runtime directory is available.
pub fn socket_path(
    socket: Option<&str>,
    session: &str,
    dirs: &RuntimeDirs,
) -> Result<PathBuf, String> {
    if !is_safe_session(session) {
        return Err(format!("invalid herdr-core session name {session:?}"));
    }
    if let Some(s) = socket.filter(|s| !s.is_empty()) {
        return validate_explicit_socket(s);
    }
    let candidates = dirs.candidates(session);
    if candidates.is_empty() {
        return Err("set the herdr-core socket path in the machine's settings".to_string());
    }
    Ok(candidates
        .iter()
        .find(|p| std::fs::metadata(p).is_ok_and(|m| m.file_type().is_socket()))
        .unwrap_or(&candidates[0])
        .clone())
}

struct Shared {
    path: PathBuf,
    slot: Mutex<Option<Arc<live::Live>>>,
}

impl Shared {
    fn live(&self) -> Result<Arc<live::Live>, BackendError> {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(live) = slot.as_ref().filter(|l| !l.is_dead()) {
            return Ok(Arc::clone(live));
        }
        *slot = None;
        let live = live::Live::dial(&self.path)?;
        *slot = Some(Arc::clone(&live));
        Ok(live)
    }
}

static SHARED: LazyLock<Mutex<HashMap<PathBuf, Weak<Shared>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn shared(path: &Path) -> Arc<Shared> {
    let mut reg = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(s) = reg.get(path).and_then(Weak::upgrade) {
        return s;
    }
    let s = Arc::new(Shared {
        path: path.to_path_buf(),
        slot: Mutex::new(None),
    });
    reg.insert(path.to_path_buf(), Arc::downgrade(&s));
    s
}

/// `herdr-core` backend implementing [`Backend`].
#[derive(Clone, Debug, Default)]
pub struct HerdrCoreBackend {
    dirs: Option<RuntimeDirs>,
    bound: Option<Result<PathBuf, String>>,
}

impl HerdrCoreBackend {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_runtime_dirs(dirs: RuntimeDirs) -> Self {
        Self {
            dirs: Some(dirs),
            bound: None,
        }
    }

    pub fn resolve(&self, hello: &ClientHello) -> Result<PathBuf, String> {
        let dirs = self.dirs.clone().unwrap_or_else(RuntimeDirs::from_env);
        socket_path(hello.herdr.socket.as_deref(), &hello.herdr.session, &dirs)
    }

    fn socket(&self) -> Result<PathBuf, BackendError> {
        let found = match &self.bound {
            Some(found) => found.clone(),
            None => self.resolve(&ClientHello {
                proto: wire::PROTO,
                client: wire::ClientInfo {
                    name: String::new(),
                    version: String::new(),
                },
                herdr: HerdrHello::default(),
            }),
        };
        found.map_err(BackendError::Unavailable)
    }
}

impl Backend for HerdrCoreBackend {
    fn id(&self) -> &'static str {
        "herdr-core"
    }

    fn discover(&self, hello: &ClientHello) -> Availability {
        let path = match self.resolve(hello) {
            Ok(p) => p,
            Err(reason) => return Availability::Unavailable { reason },
        };
        match std::fs::metadata(&path) {
            Ok(m) if m.file_type().is_socket() => Availability::Available,
            _ => Availability::Unavailable {
                reason: format!("no herdr-core socket at {}", path.display()),
            },
        }
    }

    fn bind(&self, hello: &ClientHello) -> Self {
        Self {
            dirs: self.dirs.clone(),
            bound: Some(self.resolve(hello)),
        }
    }

    fn call(&self, request: &Value) -> Result<Value, BackendError> {
        let path = self.socket()?;
        let live = shared(&path).live()?;
        methods::dispatch(&live, request)
    }

    fn subscribe(&self, _request: &Value) -> Result<Box<dyn EventSource>, BackendError> {
        let path = self.socket()?;
        let live = shared(&path).live()?;
        Ok(live.subscribe())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_socket_wins_and_rejects_relative_or_too_long_paths() {
        let dirs = RuntimeDirs {
            herdr_core_socket: Some(PathBuf::from("/env/hc.sock")),
            xdg_runtime_dir: Some(PathBuf::from("/run/user/1000")),
            uid: Some(1000),
        };
        assert_eq!(
            socket_path(Some("/custom/hc.sock"), "default", &dirs),
            Ok(PathBuf::from("/custom/hc.sock"))
        );
        assert!(socket_path(Some("relative.sock"), "default", &dirs).is_err());
        let long = format!("/{}", "a".repeat(MAX_SOCKET_PATH));
        assert!(socket_path(Some(&long), "default", &dirs).is_err());
    }

    #[test]
    fn falls_back_to_run_user_uid_when_xdg_runtime_dir_unset() {
        let dirs = RuntimeDirs {
            herdr_core_socket: None,
            xdg_runtime_dir: None,
            uid: Some(1000),
        };
        assert_eq!(
            socket_path(None, "default", &dirs),
            Ok(PathBuf::from("/run/user/1000/herdr-core/default.sock"))
        );
    }

    #[test]
    fn named_session_uses_session_sock_and_rejects_unsafe_names() {
        let dirs = RuntimeDirs {
            herdr_core_socket: None,
            xdg_runtime_dir: Some(PathBuf::from("/run/user/1000")),
            uid: Some(1000),
        };
        assert_eq!(
            socket_path(None, "work", &dirs),
            Ok(PathBuf::from("/run/user/1000/herdr-core/work.sock"))
        );
        assert!(socket_path(None, "../escape", &dirs).is_err());
        assert!(socket_path(Some("/ok.sock"), "bad/name", &dirs).is_err());
    }
}
