//! Translates `herdr-core` terminals + `herdr-app` spaces into Herdr's
//! `session.snapshot` and event vocabulary.

use super::model::{Model, Terminal};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

pub const UNASSIGNED_WORKSPACE_ID: &str = "hc-unassigned";
pub const UNASSIGNED_TAB_ID: &str = "hc-unassigned:tab";

const AGENT_PROCESSES: [&str; 8] = [
    "claude", "codex", "omp", "pi", "opencode", "gemini", "crush", "agy",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Blocked,
    Working,
    Done,
    Idle,
    Unknown,
}

impl Status {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Blocked => "blocked",
            Self::Working => "working",
            Self::Done => "done",
            Self::Idle => "idle",
            Self::Unknown => "unknown",
        }
    }

    fn rollup_rank(self) -> u8 {
        match self {
            Self::Blocked => 4,
            Self::Done => 3,
            Self::Working => 2,
            Self::Idle => 1,
            Self::Unknown => 0,
        }
    }

    fn from_state(state: &str) -> Self {
        match state {
            "blocked" => Self::Blocked,
            "working" => Self::Working,
            "done" | "error" => Self::Done,
            "idle" => Self::Idle,
            _ => Self::Unknown,
        }
    }
}

fn rollup<'a>(statuses: impl Iterator<Item = &'a Status>) -> Status {
    statuses
        .copied()
        .max_by_key(|s| s.rollup_rank())
        .unwrap_or(Status::Unknown)
}

fn normalize_agent(raw: &str) -> Option<String> {
    let base = raw
        .rsplit('/')
        .next()
        .unwrap_or(raw)
        .trim_start_matches('-')
        .to_ascii_lowercase();
    if base.is_empty() {
        return None;
    }
    match base.as_str() {
        "agy" | "antigravity" => Some("antigravity".to_string()),
        "claude-code" | "claude" => Some("claude".to_string()),
        other if AGENT_PROCESSES.contains(&other) => Some(other.to_string()),
        _ => None,
    }
}

#[must_use]
pub fn pane_agent(term: &Terminal) -> (Status, Option<String>) {
    let status = term
        .status
        .as_ref()
        .map_or(Status::Unknown, |s| Status::from_state(&s.state));
    let agent = term
        .status
        .as_ref()
        .filter(|s| !s.app.is_empty())
        .and_then(|s| normalize_agent(&s.app).or_else(|| Some(s.app.to_ascii_lowercase())))
        .or_else(|| {
            term.foreground
                .as_ref()
                .and_then(|fg| normalize_agent(&fg.name))
        })
        .or_else(|| {
            term.foreground
                .as_ref()
                .and_then(|fg| fg.argv.first())
                .and_then(|a| normalize_agent(a))
        });
    (status, agent)
}

fn basename(path: &str) -> String {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

fn space_label(name: &str, first_cwd: Option<&str>, folder: &str) -> String {
    if !name.trim().is_empty() {
        return name.to_string();
    }
    if let Some(cwd) = first_cwd.filter(|c| !c.trim().is_empty()) {
        return basename(cwd);
    }
    if !folder.trim().is_empty() {
        return basename(folder);
    }
    "workspace".to_string()
}

#[derive(Clone, Debug)]
pub struct PaneView {
    pub id: String,
    pub workspace_id: String,
    pub tab_id: String,
    pub json: Value,
    pub status: Status,
    pub agent: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub title: Option<String>,
    pub completion_ms: Option<i64>,
    pub focused: bool,
}

#[derive(Clone, Debug, Default)]
pub struct View {
    pub workspaces: Vec<(String, Value)>,
    pub tabs: Vec<(String, Value)>,
    pub panes: Vec<PaneView>,
}

fn build_pane_view(workspace_id: &str, tab_id: &str, term: &Terminal) -> PaneView {
    let (status, agent) = pane_agent(term);
    let fg_cwd = term
        .foreground
        .as_ref()
        .map(|f| f.cwd.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&term.cwd);
    let cwd = if term.cwd.is_empty() {
        fg_cwd
    } else {
        term.cwd.as_str()
    };
    let status_title = term
        .status
        .as_ref()
        .map(|s| s.title.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let term_title = if !term.title.is_empty() {
        term.title.clone()
    } else if let Some(fg) = &term.foreground {
        fg.name.clone()
    } else {
        String::new()
    };
    let mut state_labels = BTreeMap::new();
    if let Some(st) = &term.status {
        if !st.msg.is_empty() && status != Status::Unknown {
            state_labels.insert(status.name().to_string(), st.msg.clone());
        }
    }
    let completion_ms = (status == Status::Done).then_some(term.status_ms).flatten();

    let mut j = Map::new();
    j.insert("pane_id".into(), json!(term.address));
    j.insert("terminal_id".into(), json!(term.address));
    j.insert("workspace_id".into(), json!(workspace_id));
    j.insert("tab_id".into(), json!(tab_id));
    j.insert("focused".into(), json!(false));
    j.insert("cwd".into(), json!(cwd));
    j.insert("foreground_cwd".into(), json!(fg_cwd));
    j.insert("agent".into(), json!(agent));
    j.insert("terminal_title".into(), json!(term_title));
    j.insert("terminal_title_stripped".into(), json!(term_title));
    j.insert("agent_status".into(), json!(status.name()));
    let pane_label = term
        .labels
        .get("herdr.name")
        .filter(|s| !s.is_empty())
        .cloned()
        .or_else(|| term.name.clone());
    j.insert("label".into(), json!(pane_label));
    if let Some(t) = &status_title {
        j.insert("title".into(), json!(t));
    }
    if !state_labels.is_empty() {
        j.insert("state_labels".into(), json!(state_labels));
    }

    PaneView {
        id: term.address.clone(),
        workspace_id: workspace_id.to_string(),
        tab_id: tab_id.to_string(),
        json: Value::Object(j),
        status,
        agent,
        labels: state_labels,
        title: status_title,
        completion_ms,
        focused: false,
    }
}

#[must_use]
pub fn render(model: &Model) -> View {
    let mut view = View::default();
    let mut assigned = HashSet::new();

    if let Some(doc) = &model.app_doc {
        for (si, space) in doc.spaces.iter().enumerate() {
            let mut space_statuses = Vec::new();
            let mut space_panes = 0usize;
            let mut active_tab_id: Option<String> = None;
            let mut first_terminal_cwd: Option<String> = None;
            let mut tab_num = 0usize;

            for tab in &space.tabs {
                let addrs = tab.terminal_addresses();
                if addrs.is_empty() {
                    // Non-terminal mod tabs (e.g. Insights) are skipped.
                    continue;
                }
                let mut tab_statuses = Vec::new();
                let mut tab_panes = 0usize;
                for addr in addrs {
                    let Some(term) = model.terminals.get(&addr).filter(|t| t.is_live()) else {
                        continue;
                    };
                    if !assigned.insert(addr.clone()) {
                        continue;
                    }
                    if first_terminal_cwd.is_none() {
                        let cwd = term
                            .foreground
                            .as_ref()
                            .map(|f| f.cwd.as_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&term.cwd);
                        if !cwd.is_empty() {
                            first_terminal_cwd = Some(cwd.to_string());
                        }
                    }
                    let pv = build_pane_view(&space.id, &tab.id, term);
                    tab_statuses.push(pv.status);
                    tab_panes += 1;
                    view.panes.push(pv);
                }
                if tab_panes == 0 {
                    continue;
                }
                tab_num += 1;
                if active_tab_id.is_none() {
                    active_tab_id = Some(tab.id.clone());
                }
                space_panes += tab_panes;
                let tab_status = rollup(tab_statuses.iter());
                space_statuses.extend(tab_statuses);
                view.tabs.push((
                    tab.id.clone(),
                    json!({
                        "tab_id": tab.id,
                        "workspace_id": space.id,
                        "number": tab_num,
                        "label": tab.name,
                        "focused": tab_num == 1,
                        "pane_count": tab_panes,
                        "agent_status": tab_status.name(),
                    }),
                ));
            }

            view.workspaces.push((
                space.id.clone(),
                json!({
                    "workspace_id": space.id,
                    "number": si + 1,
                    "label": space_label(&space.name, first_terminal_cwd.as_deref(), &space.folder),
                    "focused": false,
                    "pane_count": space_panes,
                    "tab_count": tab_num,
                    "active_tab_id": active_tab_id,
                    "agent_status": rollup(space_statuses.iter()).name(),
                }),
            ));
        }
    }

    // Group any live terminal not present in `herdr-app` doc under a synthetic workspace.
    let unassigned: Vec<&Terminal> = model
        .terminals
        .values()
        .filter(|t| t.is_live() && !assigned.contains(&t.address))
        .collect();
    if !unassigned.is_empty() {
        let mut statuses = Vec::new();
        for term in &unassigned {
            let pv = build_pane_view(UNASSIGNED_WORKSPACE_ID, UNASSIGNED_TAB_ID, term);
            statuses.push(pv.status);
            view.panes.push(pv);
        }
        let status = rollup(statuses.iter());
        let ws_num = view.workspaces.len() + 1;
        view.tabs.push((
            UNASSIGNED_TAB_ID.to_string(),
            json!({
                "tab_id": UNASSIGNED_TAB_ID,
                "workspace_id": UNASSIGNED_WORKSPACE_ID,
                "number": 1,
                "label": "Terminals",
                "focused": true,
                "pane_count": unassigned.len(),
                "agent_status": status.name(),
            }),
        ));
        view.workspaces.push((
            UNASSIGNED_WORKSPACE_ID.to_string(),
            json!({
                "workspace_id": UNASSIGNED_WORKSPACE_ID,
                "number": ws_num,
                "label": "Terminals",
                "focused": false,
                "pane_count": unassigned.len(),
                "tab_count": 1,
                "active_tab_id": UNASSIGNED_TAB_ID,
                "agent_status": status.name(),
            }),
        ));
    }

    view
}

fn event(name: &str, mut data: Value) -> Value {
    if let Some(o) = data.as_object_mut() {
        o.insert("type".into(), json!(name));
    }
    json!({"event": name, "data": data})
}

/// Tracks the last rendered view and pane revisions to emit Herdr events.
#[derive(Default)]
pub struct Feed {
    last: View,
    revs: HashMap<String, u64>,
}

impl Feed {
    fn with_revision(&self, pv: &PaneView) -> Value {
        let mut j = pv.json.clone();
        if let Some(o) = j.as_object_mut() {
            o.insert(
                "revision".into(),
                json!(self.revs.get(&pv.id).copied().unwrap_or(1)),
            );
        }
        j
    }

    #[must_use]
    pub fn pane(&self, id: &str) -> Option<&PaneView> {
        self.last.panes.iter().find(|p| p.id == id)
    }

    #[must_use]
    pub fn pane_json(&self, id: &str) -> Option<Value> {
        self.pane(id).map(|pv| self.with_revision(pv))
    }

    #[must_use]
    pub fn has_workspace(&self, id: &str) -> bool {
        self.last.workspaces.iter().any(|(w, _)| w == id)
    }

    #[must_use]
    pub fn workspace_of_tab(&self, tab: &str) -> Option<String> {
        self.last
            .tabs
            .iter()
            .find(|(id, _)| id == tab)
            .and_then(|(_, j)| j["workspace_id"].as_str().map(str::to_string))
    }

    #[must_use]
    pub fn listed(&self, kind: &str, id: &str) -> Option<Value> {
        let list = match kind {
            "workspace" => &self.last.workspaces,
            "tab" => &self.last.tabs,
            _ => return None,
        };
        list.iter().find(|(k, _)| k == id).map(|(_, v)| v.clone())
    }

    #[must_use]
    pub fn snapshot(&self, version: &str) -> Value {
        let panes: Vec<Value> = self
            .last
            .panes
            .iter()
            .map(|p| self.with_revision(p))
            .collect();
        let agents: Vec<Value> = self
            .last
            .panes
            .iter()
            .filter(|p| p.agent.is_some())
            .map(|p| {
                let mut a = json!({
                    "terminal_id": p.id,
                    "agent": p.agent,
                    "agent_status": p.status.name(),
                    "workspace_id": p.workspace_id,
                    "tab_id": p.tab_id,
                    "pane_id": p.id,
                    "focused": p.focused,
                    "revision": self.revs.get(&p.id).copied().unwrap_or(1),
                    "terminal_title": p.json["terminal_title"],
                    "terminal_title_stripped": p.json["terminal_title_stripped"],
                    "cwd": p.json["cwd"],
                    "foreground_cwd": p.json["foreground_cwd"],
                });
                if let Some(ms) = p.completion_ms {
                    a["completion_seq"] = json!(ms);
                }
                if !p.labels.is_empty() {
                    a["state_labels"] = json!(p.labels);
                }
                if let Some(t) = &p.title {
                    a["title"] = json!(t);
                }
                a
            })
            .collect();
        json!({
            "version": version,
            "protocol": 0,
            "workspaces": self.last.workspaces.iter().map(|(_, j)| j.clone()).collect::<Vec<_>>(),
            "tabs": self.last.tabs.iter().map(|(_, j)| j.clone()).collect::<Vec<_>>(),
            "panes": panes,
            "layouts": [],
            "agents": agents,
        })
    }

    /// Bumps a pane's revision and emits `pane_updated` when its screen changed.
    pub fn touch(&mut self, id: &str) -> Option<Value> {
        self.pane(id)?;
        let rev = self.revs.entry(id.to_string()).or_insert(1);
        *rev += 1;
        Some(event("pane_updated", json!({"pane": self.pane_json(id)?})))
    }

    /// Replaces the view and emits Herdr events for added/updated/removed panes
    /// and workspaces.
    pub fn apply(&mut self, next: View) -> Vec<Value> {
        let old_panes: HashMap<String, (Value, Status)> = self
            .last
            .panes
            .iter()
            .map(|p| (p.id.clone(), (p.json.clone(), p.status)))
            .collect();
        let new_ids: HashSet<String> = next.panes.iter().map(|p| p.id.clone()).collect();

        let mut events = Vec::new();
        for old in &self.last.panes {
            if !new_ids.contains(&old.id) {
                self.revs.remove(&old.id);
                events.push(event(
                    "pane_closed",
                    json!({
                        "pane_id": old.id,
                        "tab_id": old.tab_id,
                        "workspace_id": old.workspace_id,
                    }),
                ));
            }
        }

        for p in &next.panes {
            let prev = old_panes.get(&p.id);
            let changed = match prev {
                None => true,
                Some((prev_json, _)) => prev_json != &p.json,
            };
            if changed {
                let rev = self.revs.entry(p.id.clone()).or_insert(0);
                *rev += 1;
                let mut pj = p.json.clone();
                if let Some(o) = pj.as_object_mut() {
                    o.insert("revision".into(), json!(*rev));
                }
                events.push(event("pane_updated", json!({"pane": pj})));
            }
            if let Some((_, old_status)) = prev {
                if *old_status != p.status {
                    events.push(event(
                        "pane_agent_status_changed",
                        json!({
                            "pane_id": p.id,
                            "workspace_id": p.workspace_id,
                            "tab_id": p.tab_id,
                            "agent": p.agent,
                            "agent_status": p.status.name(),
                            "previous_status": old_status.name(),
                        }),
                    ));
                }
            }
        }

        let old_ws: HashMap<String, Value> = self.last.workspaces.iter().cloned().collect();
        for (id, ws) in &next.workspaces {
            if old_ws.get(id) != Some(ws) {
                events.push(event("workspace_updated", json!({"workspace": ws})));
            }
        }

        self.last = next;
        events
    }
}

#[must_use]
pub fn snapshot(model: &Model) -> Value {
    let mut feed = Feed::default();
    feed.apply(render(model));
    feed.snapshot(&model.version)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_model() -> Model {
        let terms: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/herdr_core/terminals_list.json"
        ))
        .expect("terminals fixture");
        let doc: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/herdr_core/doc_herdr_app.json"
        ))
        .expect("doc fixture");
        let mut m = Model {
            version: "0.1.23".to_string(),
            ..Model::default()
        };
        m.load_terminals(&terms);
        m.load_app_doc(&doc);
        m
    }

    #[test]
    fn snapshot_maps_spaces_tabs_and_terminals_to_herdr_workspaces() {
        let m = fixture_model();
        let snap = snapshot(&m);
        let workspaces = snap["workspaces"].as_array().expect("workspaces");
        let sp1 = workspaces
            .iter()
            .find(|w| w["workspace_id"] == "sp1")
            .expect("sp1");
        assert_eq!(sp1["label"], "wsl-cleanup");
        assert_eq!(sp1["agent_status"], "blocked");
        assert_eq!(sp1["pane_count"], 2);

        let panes = snap["panes"].as_array().expect("panes");
        let p_t31 = panes.iter().find(|p| p["pane_id"] == "t31").expect("t31");
        assert_eq!(p_t31["workspace_id"], "sp1");
        assert_eq!(p_t31["tab_id"], "tb2");
        assert_eq!(p_t31["agent_status"], "blocked");
        assert_eq!(p_t31["agent"], "antigravity");
        assert_eq!(p_t31["state_labels"]["blocked"], "Run git push?");
    }

    #[test]
    fn snapshot_skips_mod_blocks_and_stale_terminal_refs() {
        let m = fixture_model();
        let snap = snapshot(&m);
        let panes = snap["panes"].as_array().expect("panes");
        assert!(!panes.iter().any(|p| p["pane_id"] == "t_gone"));
        assert!(!panes.iter().any(|p| p["tab_id"] == "tb_mod"));
        let tabs = snap["tabs"].as_array().expect("tabs");
        assert!(!tabs.iter().any(|t| t["tab_id"] == "tb_mod"));
    }

    #[test]
    fn snapshot_groups_unassigned_terminals_when_app_doc_is_absent_or_partial() {
        let m = fixture_model();
        let snap = snapshot(&m);
        let panes = snap["panes"].as_array().expect("panes");
        let solo = panes.iter().find(|p| p["pane_id"] == "t99").expect("t99");
        assert_eq!(solo["workspace_id"], UNASSIGNED_WORKSPACE_ID);
        assert_eq!(solo["agent"], "codex");

        let mut headless = fixture_model();
        headless.load_app_doc(&json!({"value": null, "version": 0}));
        let hsnap = snapshot(&headless);
        assert_eq!(hsnap["workspaces"].as_array().expect("ws").len(), 1);
        assert_eq!(hsnap["panes"].as_array().expect("panes").len(), 3);
    }

    #[test]
    fn status_maps_osc_7501_states_and_falls_back_to_foreground_agent_name() {
        let m = fixture_model();
        assert_eq!(
            pane_agent(&m.terminals["t2n"]),
            (Status::Done, Some("claude".to_string()))
        );
        assert_eq!(
            pane_agent(&m.terminals["t31"]),
            (Status::Blocked, Some("antigravity".to_string()))
        );
        assert_eq!(
            pane_agent(&m.terminals["t99"]),
            (Status::Unknown, Some("codex".to_string()))
        );
    }

    #[test]
    fn workspace_label_uses_space_name_else_folder_basename() {
        let m = fixture_model();
        let snap = snapshot(&m);
        let ws = snap["workspaces"].as_array().expect("workspaces");
        let unnamed = ws
            .iter()
            .find(|w| w["workspace_id"] == "sp_unnamed")
            .expect("sp_unnamed");
        assert_eq!(unnamed["label"], "pricewatch");
    }

    #[test]
    fn unnamed_space_follows_first_live_terminal_cwd_over_stale_space_folder() {
        let mut m = fixture_model();
        // Make sp1 unnamed with stale folder /home/user, while its first terminal t2n
        // has foreground cwd /home/user/proj.
        let sp1 = &mut m.app_doc.as_mut().expect("doc").spaces[0];
        sp1.name.clear();
        sp1.folder = "/home/user".to_string();
        let snap = snapshot(&m);
        let ws = snap["workspaces"].as_array().expect("workspaces");
        let got = ws.iter().find(|w| w["workspace_id"] == "sp1").expect("sp1");
        assert_eq!(got["label"], "proj");
    }

    #[test]
    fn feed_emits_pane_agent_status_changed_and_reads_herdr_name_label() {
        let mut m = fixture_model();
        let mut feed = Feed::default();
        let _ = feed.apply(render(&m));

        // Change t2n status from done -> blocked and set herdr.name label.
        let t2n = m.terminals.get_mut("t2n").expect("t2n");
        t2n.status.as_mut().expect("t2n status").state = "blocked".to_string();
        t2n.labels
            .insert("herdr.name".to_string(), "auth-fixer".to_string());

        let events = feed.apply(render(&m));
        assert!(
            events
                .iter()
                .any(|e| e["event"] == "pane_agent_status_changed"
                    && e["data"]["pane_id"] == "t2n"
                    && e["data"]["agent_status"] == "blocked"),
            "{events:?}"
        );
        let pj = feed.pane_json("t2n").expect("t2n json");
        assert_eq!(pj["label"], "auth-fixer");
    }

    #[test]
    fn app_doc_roundtrip_preserves_unknown_desktop_fields() {
        let raw = json!({
            "activeSpaceId": "sp1",
            "spaces": [{
                "id": "sp1",
                "name": null,
                "folder": "/tmp/a",
                "color": "#ff00ff",
                "tabs": [{
                    "id": "tb1",
                    "name": null,
                    "pinned": true,
                    "root": null
                }]
            }]
        });
        let doc: super::super::model::AppDoc = serde_json::from_value(raw).expect("parse");
        let out = serde_json::to_value(&doc).expect("serialize");
        assert_eq!(out["activeSpaceId"], "sp1");
        assert_eq!(out["spaces"][0]["color"], "#ff00ff");
        assert_eq!(out["spaces"][0]["tabs"][0]["pinned"], true);
    }
}
