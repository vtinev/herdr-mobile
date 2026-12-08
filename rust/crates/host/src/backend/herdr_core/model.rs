//! State model for `herdr-core` terminals and `herdr-app` layout documents.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};

fn null_as_empty<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Foreground {
    pub pid: i32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct TerminalStatus {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub msg: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub progress: Option<u8>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Terminal {
    pub address: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub cols: u16,
    #[serde(default)]
    pub rows: u16,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub pid: Option<i32>,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub labels: HashMap<String, String>,
    #[serde(default)]
    pub foreground: Option<Foreground>,
    #[serde(default)]
    pub status: Option<TerminalStatus>,
    #[serde(default)]
    pub status_ms: Option<i64>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub exit_code: Option<i32>,
}

impl Terminal {
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.state.is_empty() || self.state == "live"
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct AppDoc {
    #[serde(default)]
    pub spaces: Vec<Space>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Space {
    pub id: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub name: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub folder: String,
    #[serde(default)]
    pub tabs: Vec<Tab>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Tab {
    pub id: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub name: String,
    #[serde(default)]
    pub root: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Tab {
    /// Extracts all terminal addresses referenced inside this tab's layout tree,
    /// skipping non-terminal mod blocks.
    #[must_use]
    pub fn terminal_addresses(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            collect_terminals(root, &mut out);
        }
        out
    }
}

fn collect_terminals(node: &Value, out: &mut Vec<String>) {
    if let Some(addr) = node
        .pointer("/content/terminal")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out.push(addr.to_string());
    }
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for child in children {
            collect_terminals(child, out);
        }
    }
}

/// Complete live state of one `herdr-core` server as observed by `herdr-host`.
#[derive(Clone, Debug, Default)]
pub struct Model {
    pub version: String,
    pub terminals: BTreeMap<String, Terminal>,
    pub app_doc: Option<AppDoc>,
    pub doc_version: u64,
}

impl Model {
    pub fn load_terminals(&mut self, value: &Value) {
        self.terminals.clear();
        let Some(arr) = value.get("terminals").and_then(Value::as_array) else {
            return;
        };
        for item in arr {
            if let Ok(term) = serde_json::from_value::<Terminal>(item.clone()) {
                if term.is_live() {
                    self.terminals.insert(term.address.clone(), term);
                }
            }
        }
    }

    pub fn load_app_doc(&mut self, value: &Value) {
        self.doc_version = value.get("version").and_then(Value::as_u64).unwrap_or(0);
        self.app_doc = value
            .get("value")
            .filter(|v| !v.is_null())
            .and_then(|v| serde_json::from_value::<AppDoc>(v.clone()).ok());
    }

    /// Applies one `events.subscribe` notification payload to the model.
    /// Returns the terminal address if a specific terminal changed.
    pub fn apply_event(&mut self, notification: &Value) -> Option<String> {
        let ev = notification.get("params").unwrap_or(notification);
        let kind = ev
            .get("event")
            .or_else(|| ev.get("kind"))
            .or_else(|| ev.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");

        if kind == "doc"
            || ev.get("doc").is_some()
            || ev.get("name").and_then(Value::as_str) == Some("herdr-app")
        {
            let name = ev
                .get("name")
                .or_else(|| ev.pointer("/doc/name"))
                .and_then(Value::as_str);
            if name == Some("herdr-app") {
                if let Some(doc_obj) = ev.get("doc").filter(|v| v.is_object()) {
                    self.load_app_doc(doc_obj);
                } else {
                    self.load_app_doc(ev);
                }
            }
            return None;
        }

        if let Some(term_val) = ev.get("terminal").filter(|v| v.is_object()) {
            if let Ok(term) = serde_json::from_value::<Terminal>(term_val.clone()) {
                let addr = term.address.clone();
                if term.is_live() && kind != "removed" && kind != "finished" {
                    self.terminals.insert(addr.clone(), term);
                } else {
                    self.terminals.remove(&addr);
                }
                return Some(addr);
            }
        }
        if matches!(kind, "removed" | "finished") {
            if let Some(addr) = ev
                .get("address")
                .or_else(|| ev.get("terminal"))
                .and_then(Value::as_str)
            {
                self.terminals.remove(addr);
                return Some(addr.to_string());
            }
        }
        None
    }
}
