//! Dispatches Herdr JSON requests (`ping`, `session.snapshot`, `pane.*`,
//! `agent.prompt`, `tab.*`, `workspace.*`) against a live `herdr-core` server.

use super::conn::{RpcClient, RpcError};
use super::keys::{key_bytes, translate_key};
use super::live::{Live, PaneLoc};
use super::model::{Space, Tab, Terminal};
use super::translate::{pane_agent, Status, UNASSIGNED_TAB_ID, UNASSIGNED_WORKSPACE_ID};
use crate::backend::BackendError;
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_LINES: u64 = 1000;
const MAX_LINES: u64 = 10_000;
static ID_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
enum Fail {
    Api { code: String, message: String },
    Backend(BackendError),
}

fn api(code: &str, message: impl Into<String>) -> Fail {
    Fail::Api {
        code: code.to_string(),
        message: message.into(),
    }
}

impl From<RpcError> for Fail {
    fn from(e: RpcError) -> Self {
        match e {
            RpcError::Api { message, .. } => Fail::Api {
                code: "error".to_string(),
                message,
            },
            RpcError::Backend(b) => Fail::Backend(b),
        }
    }
}

impl From<BackendError> for Fail {
    fn from(e: BackendError) -> Self {
        Fail::Backend(e)
    }
}

type R = Result<Value, Fail>;

fn ok() -> Value {
    json!({"type": "ok"})
}

fn str_param<'a>(p: &'a Value, key: &str) -> Result<&'a str, Fail> {
    p.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| api("invalid_request", format!("missing field `{key}`")))
}

fn pane_by_id(live: &Live, id: &str) -> Result<PaneLoc, Fail> {
    live.pane_loc(id)
        .ok_or_else(|| api("pane_not_found", format!("pane {id} not found")))
}

fn pane_of(live: &Live, p: &Value) -> Result<PaneLoc, Fail> {
    pane_by_id(live, str_param(p, "pane_id")?)
}

fn workspace_of(live: &Live, p: &Value) -> Result<String, Fail> {
    let id = str_param(p, "workspace_id")?;
    if id == UNASSIGNED_WORKSPACE_ID {
        return Err(api(
            "invalid_request",
            "cannot mutate synthetic unassigned terminals workspace",
        ));
    }
    if live.has_workspace(id) {
        return Ok(id.to_string());
    }
    Err(api(
        "workspace_not_found",
        format!("workspace {id} not found"),
    ))
}

fn tab_of(live: &Live, p: &Value) -> Result<(String, String), Fail> {
    let id = str_param(p, "tab_id")?;
    if id == UNASSIGNED_TAB_ID {
        return Err(api(
            "invalid_request",
            "cannot mutate synthetic unassigned terminals tab",
        ));
    }
    if let Some(ws) = live.tab_workspace(id) {
        return Ok((ws, id.to_string()));
    }
    Err(api("tab_not_found", format!("tab {id} not found")))
}

fn revision(text: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h & ((1 << 52) - 1)
}

fn gen_id(prefix: &str) -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}{ts:x}{seq:x}")
}

fn pane_read(live: &Live, loc: &PaneLoc, p: &Value) -> R {
    let source = p.get("source").and_then(Value::as_str).unwrap_or("recent");
    let lines = if source == "visible" {
        0
    } else {
        p.get("lines")
            .and_then(Value::as_u64)
            .filter(|l| *l > 0)
            .unwrap_or(DEFAULT_LINES)
            .min(MAX_LINES)
    };
    let r = live.rpc.call(
        "terminal.read",
        json!({"terminal": loc.pane_id, "lines": lines}),
    )?;
    let raw = r.get("text").and_then(Value::as_str).unwrap_or("");
    // Keep clean LF line endings: observed_session._parsePrompt slices after the
    // last `\r` on each line (for terminal carriage-return overwrites), so CRLF
    // would wipe every row to empty and break choice/permission detection.
    let text = raw.replace('\r', "");
    let truncated = !r.get("complete").and_then(Value::as_bool).unwrap_or(true);
    let rev = revision(&text);
    live.note_watch(&loc.pane_id, Some(rev));
    Ok(json!({
        "type": "pane_read",
        "read": {
            "pane_id": loc.pane_id,
            "workspace_id": loc.workspace_id,
            "tab_id": loc.tab_id,
            "source": source,
            "format": "plain",
            "revision": rev,
            "text": text,
            "truncated": truncated,
        }
    }))
}

fn send_keys(live: &Live, loc: &PaneLoc, keys: &Value) -> Result<(), Fail> {
    let names: Vec<&str> = keys
        .as_array()
        .ok_or_else(|| api("invalid_request", "missing field `keys`"))?
        .iter()
        .map(|k| {
            k.as_str()
                .ok_or_else(|| api("invalid_request", "a key is not a string"))
        })
        .collect::<Result<_, _>>()?;
    let mapped: Vec<String> = names
        .iter()
        .map(|n| {
            translate_key(n).ok_or_else(|| api("invalid_request", format!("unknown key `{n}`")))
        })
        .collect::<Result<_, _>>()?;
    if mapped.is_empty() {
        return Ok(());
    }
    // Prefer instant framed attach DATA so interactive TUI drivers (like
    // ClaudeAskDriver) don't trip over `terminal.keys`'s ~3s quiet wait.
    if let Some(raw) = names
        .iter()
        .map(|n| key_bytes(n))
        .collect::<Option<Vec<Vec<u8>>>>()
    {
        let flat: Vec<u8> = raw.into_iter().flatten().collect();
        if RpcClient::write_terminal_bytes(&live.path, &loc.pane_id, &flat).is_ok() {
            return Ok(());
        }
    }
    live.rpc.call(
        "terminal.keys",
        json!({"terminal": loc.pane_id, "keys": mapped}),
    )?;
    Ok(())
}

fn bracketed_paste(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + 12);
    out.extend_from_slice(b"\x1b[200~");
    out.extend_from_slice(text.as_bytes());
    out.extend_from_slice(b"\x1b[201~");
    out
}

fn send_text_bytes(live: &Live, loc: &PaneLoc, text: &str) -> Result<(), Fail> {
    if text.is_empty() {
        return Ok(());
    }
    // Wrap in bracketed paste so Claude Code / Codex treat pasted image paths
    // as attachments rather than concatenated keystrokes.
    let pasted = bracketed_paste(text);
    if RpcClient::write_terminal_bytes(&live.path, &loc.pane_id, &pasted).is_ok() {
        return Ok(());
    }
    // Fallback for servers without framed mode (e.g. simple unit mocks).
    let keys: Vec<String> = text
        .chars()
        .filter(|c| *c != '\r')
        .map(|c| match c {
            '\n' => "shift+enter".to_string(),
            '\t' => "tab".to_string(),
            ' ' => "space".to_string(),
            other => other.to_string(),
        })
        .collect();
    if !keys.is_empty() {
        live.rpc.call(
            "terminal.keys",
            json!({"terminal": loc.pane_id, "keys": keys}),
        )?;
    }
    Ok(())
}

fn check_prompt_ready(live: &Live, pane_id: &str) -> Result<(), Fail> {
    let live_term = live
        .rpc
        .call("terminal.get", json!({"terminal": pane_id}))?;
    if let Ok(term) = serde_json::from_value::<Terminal>(live_term) {
        let (status, agent) = pane_agent(&term);
        if agent.is_none() {
            return Err(api("agent_not_found", "no agent runs in that pane"));
        }
        if status == Status::Blocked {
            return Err(api("agent_blocked", "the agent is waiting for an answer"));
        }
    } else if let Some((status, has_agent)) = live.pane_agent(pane_id) {
        if !has_agent {
            return Err(api("agent_not_found", "no agent runs in that pane"));
        }
        if status == Status::Blocked {
            return Err(api("agent_blocked", "the agent is waiting for an answer"));
        }
    }
    Ok(())
}

fn agent_prompt(live: &Live, p: &Value) -> R {
    let loc = pane_by_id(live, str_param(p, "target")?)?;
    let text = str_param(p, "text")?;
    check_prompt_ready(live, &loc.pane_id)?;

    // Prefer framed attach bracketed paste + Enter (matching rex/methods.rs):
    // `hc terminal.send` holds up to 60s when a draft (like a pasted image path)
    // is already in the terminal input.
    let pasted = bracketed_paste(text);
    if RpcClient::write_terminal_bytes(&live.path, &loc.pane_id, &pasted).is_ok() {
        std::thread::sleep(std::time::Duration::from_millis(150));
        check_prompt_ready(live, &loc.pane_id)?;
        if RpcClient::write_terminal_bytes(&live.path, &loc.pane_id, b"\r").is_ok() {
            return Ok(ok());
        }
    }

    match live.rpc.call(
        "terminal.send",
        json!({"terminal": loc.pane_id, "text": text, "force": false}),
    ) {
        Ok(_) => Ok(ok()),
        Err(RpcError::Api { message, .. }) if message.to_ascii_lowercase().contains("blocked") => {
            Err(api("agent_blocked", message))
        }
        Err(e) => Err(e.into()),
    }
}

fn process_info(live: &Live, loc: &PaneLoc) -> R {
    let t = live
        .rpc
        .call("terminal.get", json!({"terminal": loc.pane_id}))?;
    let foreground: Vec<Value> = t
        .get("foreground")
        .filter(|f| f.is_object())
        .map(|f| {
            let argv0 = f
                .get("argv")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .cloned()
                .unwrap_or(Value::Null);
            json!({
                "pid": f["pid"],
                "name": f["name"],
                "argv0": argv0,
                "cwd": f["cwd"],
            })
        })
        .into_iter()
        .collect();
    Ok(json!({
        "type": "pane_process_info",
        "process_info": {
            "pane_id": loc.pane_id,
            "foreground_processes": foreground,
            "shell_pid": t.get("pid").cloned().unwrap_or(Value::Null),
            "tty": null,
        }
    }))
}

fn spawn_shell(
    live: &Live,
    space_id: &str,
    tab_id: &str,
    cwd: Option<&str>,
) -> Result<String, Fail> {
    let mut params = json!({
        "labels": {
            "herdr.space": space_id,
            "herdr.tab": tab_id,
        }
    });
    if let Some(c) = cwd.filter(|c| !c.is_empty()) {
        params["cwd"] = json!(c);
    }
    let r = live.rpc.call("terminal.run", params)?;
    r.get("address")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| {
            Fail::Backend(BackendError::Failed(
                "terminal.run returned no address".into(),
            ))
        })
}

fn single_pane_root(tab_id: &str, addr: &str) -> Value {
    json!({
        "id": tab_id,
        "type": "row",
        "children": [{
            "id": gen_id("p"),
            "type": "block",
            "content": {"terminal": addr}
        }]
    })
}

fn new_tab(live: &Live, p: &Value) -> R {
    let space_id = workspace_of(live, p)?;
    let tab_id = gen_id("tb");
    let label = p
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let addr = spawn_shell(
        live,
        &space_id,
        &tab_id,
        p.get("cwd").and_then(Value::as_str),
    )?;
    let root = single_pane_root(&tab_id, &addr);
    live.update_app_doc(|doc| {
        if let Some(sp) = doc.spaces.iter_mut().find(|s| s.id == space_id) {
            sp.tabs.push(Tab {
                id: tab_id.clone(),
                name: label.clone(),
                root: Some(root.clone()),
                extra: Map::new(),
            });
        }
        Ok(())
    })?;
    let _ = live.refresh();
    Ok(json!({
        "type": "tab_created",
        "tab": live.listed("tab", &tab_id).unwrap_or_else(|| json!({"tab_id": tab_id, "workspace_id": space_id})),
        "root_pane": live.pane_json(&addr).unwrap_or_else(|| json!({"pane_id": addr})),
    }))
}

fn new_workspace(live: &Live, p: &Value) -> R {
    let space_id = gen_id("sp");
    let tab_id = gen_id("tb");
    let label = p
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let cwd = p
        .get("cwd")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let addr = spawn_shell(live, &space_id, &tab_id, Some(&cwd))?;
    let root = single_pane_root(&tab_id, &addr);
    live.update_app_doc(|doc| {
        doc.spaces.push(Space {
            id: space_id.clone(),
            name: label.clone(),
            folder: cwd.clone(),
            tabs: vec![Tab {
                id: tab_id.clone(),
                name: String::new(),
                root: Some(root.clone()),
                extra: Map::new(),
            }],
            extra: Map::new(),
        });
        Ok(())
    })?;
    let _ = live.refresh();
    Ok(json!({
        "type": "workspace_created",
        "workspace": live.listed("workspace", &space_id).unwrap_or_else(|| json!({"workspace_id": space_id})),
        "tab": live.listed("tab", &tab_id).unwrap_or_else(|| json!({"tab_id": tab_id, "workspace_id": space_id})),
        "root_pane": live.pane_json(&addr).unwrap_or_else(|| json!({"pane_id": addr})),
    }))
}

fn remove_terminal_from_node(node: &mut Value, addr: &str) -> bool {
    if node.pointer("/content/terminal").and_then(Value::as_str) == Some(addr) {
        return true;
    }
    if let Some(children) = node.get_mut("children").and_then(Value::as_array_mut) {
        children.retain_mut(|c| !remove_terminal_from_node(c, addr));
        return children.is_empty();
    }
    false
}

fn run(live: &Arc<Live>, method: &str, p: &Value) -> R {
    match method {
        "ping" => {
            let v = live.rpc.call("server.status", json!({}))?;
            Ok(json!({"type": "pong", "version": v["version"], "protocol": 0}))
        }
        "session.snapshot" => {
            let _ = live.refresh();
            Ok(json!({"type": "session_snapshot", "snapshot": live.snapshot()}))
        }
        "pane.read" => pane_read(live, &pane_of(live, p)?, p),
        "pane.send_text" => {
            let loc = pane_of(live, p)?;
            send_text_bytes(live, &loc, str_param(p, "text")?)?;
            Ok(ok())
        }
        "pane.send_keys" => {
            let loc = pane_of(live, p)?;
            send_keys(live, &loc, p.get("keys").unwrap_or(&Value::Null))?;
            Ok(ok())
        }
        "pane.send_input" => {
            let loc = pane_of(live, p)?;
            let text = p
                .get("text")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty());
            let keys_val = p.get("keys").filter(|k| !k.is_null());
            let mut key_names: Vec<&str> = Vec::new();
            if let Some(keys) = keys_val {
                // Validate keys before sending text.
                for k in keys.as_array().into_iter().flatten() {
                    if let Some(n) = k.as_str() {
                        if translate_key(n).is_none() {
                            return Err(api("invalid_request", format!("unknown key `{n}`")));
                        }
                        key_names.push(n);
                    }
                }
            }
            // Instant path: send bracketed-pasted text + encoded key bytes via framed attach DATA.
            if let Some(encoded_keys) = key_names
                .iter()
                .map(|n| key_bytes(n))
                .collect::<Option<Vec<Vec<u8>>>>()
            {
                let mut payload = Vec::new();
                if let Some(t) = text {
                    payload.extend_from_slice(&bracketed_paste(t));
                }
                for kb in encoded_keys {
                    payload.extend_from_slice(&kb);
                }
                if payload.is_empty()
                    || RpcClient::write_terminal_bytes(&live.path, &loc.pane_id, &payload).is_ok()
                {
                    return Ok(ok());
                }
            }
            // Fallback for servers without framed mode (e.g. simple unit mocks).
            let is_only_enter = key_names.len() == 1 && key_names[0] == "enter";
            if let (Some(t), true) = (text, is_only_enter) {
                live.rpc.call(
                    "terminal.send",
                    json!({"terminal": loc.pane_id, "text": t, "force": true}),
                )?;
                return Ok(ok());
            }
            if let Some(t) = text {
                send_text_bytes(live, &loc, t)?;
            }
            if let Some(keys) = keys_val {
                send_keys(live, &loc, keys)?;
            }
            Ok(ok())
        }
        "agent.prompt" => agent_prompt(live, p),
        "pane.process_info" => process_info(live, &pane_of(live, p)?),
        "pane.close" => {
            let loc = pane_of(live, p)?;
            live.rpc
                .call("terminal.kill", json!({"terminal": loc.pane_id}))?;
            let pane_id = loc.pane_id.clone();
            let _ = live.update_app_doc(|doc| {
                for sp in &mut doc.spaces {
                    sp.tabs.retain_mut(|t| {
                        let Some(root) = &mut t.root else {
                            return true;
                        };
                        !remove_terminal_from_node(root, &pane_id)
                    });
                }
                Ok(())
            });
            let _ = live.refresh();
            Ok(ok())
        }
        "pane.rename" => {
            let loc = pane_of(live, p)?;
            let label = p.get("label").and_then(Value::as_str).unwrap_or("");
            live.rpc.call(
                "terminal.label",
                json!({"terminal": loc.pane_id, "labels": {"herdr.name": label}}),
            )?;
            let _ = live.refresh();
            Ok(ok())
        }
        "tab.create" => new_tab(live, p),
        "tab.rename" => {
            let (ws, tab_id) = tab_of(live, p)?;
            let label = str_param(p, "label")?.to_string();
            live.update_app_doc(|doc| {
                if let Some(sp) = doc.spaces.iter_mut().find(|s| s.id == ws) {
                    if let Some(t) = sp.tabs.iter_mut().find(|t| t.id == tab_id) {
                        t.name = label.clone();
                    }
                }
                Ok(())
            })?;
            let _ = live.refresh();
            Ok(ok())
        }
        "tab.close" => {
            let (ws, tab_id) = tab_of(live, p)?;
            let mut to_kill = Vec::new();
            live.update_app_doc(|doc| {
                to_kill.clear();
                if let Some(sp) = doc.spaces.iter_mut().find(|s| s.id == ws) {
                    if let Some(pos) = sp.tabs.iter().position(|t| t.id == tab_id) {
                        to_kill = sp.tabs[pos].terminal_addresses();
                        sp.tabs.remove(pos);
                    }
                }
                Ok(())
            })?;
            for addr in to_kill {
                let _ = live.rpc.call("terminal.kill", json!({"terminal": addr}));
            }
            let _ = live.refresh();
            Ok(ok())
        }
        "workspace.create" => new_workspace(live, p),
        "workspace.rename" => {
            let ws = workspace_of(live, p)?;
            let label = str_param(p, "label")?.to_string();
            live.update_app_doc(|doc| {
                if let Some(sp) = doc.spaces.iter_mut().find(|s| s.id == ws) {
                    sp.name = label.clone();
                }
                Ok(())
            })?;
            let _ = live.refresh();
            Ok(ok())
        }
        "workspace.close" => {
            let ws = workspace_of(live, p)?;
            let mut to_kill = Vec::new();
            live.update_app_doc(|doc| {
                to_kill.clear();
                if let Some(pos) = doc.spaces.iter().position(|s| s.id == ws) {
                    for tab in &doc.spaces[pos].tabs {
                        to_kill.extend(tab.terminal_addresses());
                    }
                    doc.spaces.remove(pos);
                }
                Ok(())
            })?;
            for addr in to_kill {
                let _ = live.rpc.call("terminal.kill", json!({"terminal": addr}));
            }
            let _ = live.refresh();
            Ok(ok())
        }
        other => Err(api("invalid_request", format!("unknown variant `{other}`"))),
    }
}

/// Executes one Herdr request against `live` and returns a Herdr-shaped answer.
///
/// # Errors
/// Returns [`BackendError`] on transport failures.
pub fn dispatch(live: &Arc<Live>, request: &Value) -> Result<Value, BackendError> {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let method = request.get("method").and_then(Value::as_str).unwrap_or("");
    let params = match request.get("params") {
        Some(p) if p.is_object() => p.clone(),
        _ => json!({}),
    };
    let mut out = Map::new();
    out.insert("id".into(), id);
    match run(live, method, &params) {
        Ok(result) => {
            out.insert("result".into(), result);
        }
        Err(Fail::Api { code, message }) => {
            out.insert("error".into(), json!({"code": code, "message": message}));
        }
        Err(Fail::Backend(e)) => return Err(e),
    }
    Ok(Value::Object(out))
}
