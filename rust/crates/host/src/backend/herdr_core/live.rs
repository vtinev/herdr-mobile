//! Shared live connection to one `herdr-core` server: RPC client, live state
//! model, event fan-out, and `herdr-app` document helpers.

use super::conn::{EventStream, RpcClient, RpcError};
use super::model::{AppDoc, Model};
use super::translate::{render, Feed, Status};
use crate::backend::{BackendError, EventSource};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Debug)]
pub struct PaneLoc {
    pub pane_id: String,
    pub workspace_id: String,
    pub tab_id: String,
}

struct SubQueue {
    items: Mutex<(VecDeque<Value>, bool)>,
    cv: Condvar,
}

impl SubQueue {
    fn new() -> Self {
        Self {
            items: Mutex::new((VecDeque::new(), false)),
            cv: Condvar::new(),
        }
    }

    fn push(&self, item: Value) {
        let mut g = lock(&self.items);
        if !g.1 {
            g.0.push_back(item);
            self.cv.notify_one();
        }
    }

    fn close(&self) {
        let mut g = lock(&self.items);
        g.1 = true;
        self.cv.notify_all();
    }

    fn pop(&self) -> Option<Value> {
        let mut g = lock(&self.items);
        loop {
            if let Some(item) = g.0.pop_front() {
                return Some(item);
            }
            if g.1 {
                return None;
            }
            g = self.cv.wait(g).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

struct WatchedPane {
    until: Instant,
    last_hash: Option<u64>,
}

pub struct Live {
    pub path: PathBuf,
    pub rpc: RpcClient,
    state: Mutex<(Model, Feed)>,
    subs: Mutex<Vec<Arc<SubQueue>>>,
    watched: Mutex<HashMap<String, WatchedPane>>,
    dead: AtomicBool,
}

impl Live {
    /// Connects to `herdr-core` at `path`, loads initial state (`server.status`,
    /// `terminal.list`, `doc.get("herdr-app")`), and starts the background
    /// `events.subscribe` loop.
    ///
    /// # Errors
    /// Returns [`BackendError`] if connecting or initial state load fails.
    pub fn dial(path: &Path) -> Result<Arc<Self>, BackendError> {
        let rpc = RpcClient::connect(path)?;
        let status = rpc
            .call("server.status", json!({}))
            .map_err(BackendError::from)?;
        let terms = rpc
            .call("terminal.list", json!({"all": false}))
            .map_err(BackendError::from)?;
        let doc = rpc
            .call("doc.get", json!({"name": "herdr-app"}))
            .unwrap_or_else(|_| json!({"value": null, "version": 0}));

        let mut model = Model {
            version: status
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or("0.0.0")
                .to_string(),
            ..Model::default()
        };
        model.load_terminals(&terms);
        model.load_app_doc(&doc);

        let mut feed = Feed::default();
        let _ = feed.apply(render(&model));

        let live = Arc::new(Self {
            path: path.to_path_buf(),
            rpc,
            state: Mutex::new((model, feed)),
            subs: Mutex::new(Vec::new()),
            watched: Mutex::new(HashMap::new()),
            dead: AtomicBool::new(false),
        });

        // Lightweight watcher for panes actively read/typed into: `herdr-core`
        // `events.subscribe` does not emit per-byte PTY events, so watching the
        // active pane for 5s after each read/write pushes `pane_updated` within
        // 250ms while costing zero CPU/radio at rest.
        {
            let weak = Arc::downgrade(&live);
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_millis(250));
                let Some(live) = weak.upgrade() else {
                    break;
                };
                if live.is_dead() {
                    break;
                }
                live.poll_watched();
            });
        }

        // Start background event stream; if subscribe fails (e.g. test server
        // without events), continue serving request/response cleanly.
        if let Ok(mut stream) = EventStream::subscribe(path, &["herdr-app"]) {
            let weak = Arc::downgrade(&live);
            std::thread::spawn(move || {
                while let Some(item) = stream.next_event() {
                    let Some(live) = weak.upgrade() else {
                        break;
                    };
                    match item {
                        Ok(ev) => live.on_event(&ev),
                        Err(_) => {
                            live.mark_dead();
                            break;
                        }
                    }
                }
                if let Some(live) = weak.upgrade() {
                    live.mark_dead();
                }
            });
        }

        Ok(live)
    }

    fn on_event(&self, ev: &Value) {
        let out_events = {
            let mut g = lock(&self.state);
            let (model, feed) = &mut *g;
            let _ = model.apply_event(ev);
            feed.apply(render(model))
        };
        if !out_events.is_empty() {
            let subs = lock(&self.subs).clone();
            for q in subs {
                for e in &out_events {
                    q.push(e.clone());
                }
            }
        }
    }

    fn mark_dead(&self) {
        self.dead.store(true, Ordering::Release);
        let subs = lock(&self.subs).clone();
        for q in subs {
            q.close();
        }
    }

    #[must_use]
    pub fn is_dead(&self) -> bool {
        self.dead.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn snapshot(&self) -> Value {
        let g = lock(&self.state);
        g.1.snapshot(&g.0.version)
    }

    #[must_use]
    pub fn pane_loc(&self, id: &str) -> Option<PaneLoc> {
        let g = lock(&self.state);
        let p = g.1.pane(id)?;
        Some(PaneLoc {
            pane_id: p.id.clone(),
            workspace_id: p.workspace_id.clone(),
            tab_id: p.tab_id.clone(),
        })
    }

    #[must_use]
    pub fn pane_agent(&self, id: &str) -> Option<(Status, bool)> {
        let g = lock(&self.state);
        let p = g.1.pane(id)?;
        Some((p.status, p.agent.is_some()))
    }

    #[must_use]
    pub fn pane_json(&self, id: &str) -> Option<Value> {
        let g = lock(&self.state);
        g.1.pane_json(id)
    }

    #[must_use]
    pub fn has_workspace(&self, id: &str) -> bool {
        let g = lock(&self.state);
        g.1.has_workspace(id)
    }

    #[must_use]
    pub fn tab_workspace(&self, id: &str) -> Option<String> {
        let g = lock(&self.state);
        g.1.workspace_of_tab(id)
    }

    #[must_use]
    pub fn listed(&self, kind: &str, id: &str) -> Option<Value> {
        let g = lock(&self.state);
        g.1.listed(kind, id)
    }

    /// Re-fetches `terminal.list` and `doc.get("herdr-app")` and updates the model.
    ///
    /// # Errors
    /// Returns [`BackendError`] if `terminal.list` fails.
    pub fn refresh(&self) -> Result<(), BackendError> {
        let terms = self
            .rpc
            .call("terminal.list", json!({"all": false}))
            .map_err(BackendError::from)?;
        let doc = self
            .rpc
            .call("doc.get", json!({"name": "herdr-app"}))
            .unwrap_or_else(|_| json!({"value": null, "version": 0}));
        let out_events = {
            let mut g = lock(&self.state);
            let (model, feed) = &mut *g;
            model.load_terminals(&terms);
            model.load_app_doc(&doc);
            feed.apply(render(model))
        };
        if !out_events.is_empty() {
            let subs = lock(&self.subs).clone();
            for q in subs {
                for e in &out_events {
                    q.push(e.clone());
                }
            }
        }
        Ok(())
    }

    /// Reads the `herdr-app` document, applies `mutate`, and writes back with
    /// optimistic `version` concurrency, retrying once on version conflict.
    ///
    /// # Errors
    /// Returns [`RpcError`] if the mutation or `doc.set` fails after retry.
    pub fn update_app_doc<F>(&self, mut mutate: F) -> Result<(), RpcError>
    where
        F: FnMut(&mut AppDoc) -> Result<(), RpcError>,
    {
        for attempt in 0..2 {
            let current = self.rpc.call("doc.get", json!({"name": "herdr-app"}))?;
            let version = current.get("version").and_then(Value::as_u64).unwrap_or(0);
            let mut doc: AppDoc = match current.get("value") {
                None | Some(Value::Null) => AppDoc::default(),
                Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
                    RpcError::Backend(BackendError::Failed(format!(
                        "refusing to overwrite unreadable herdr-app doc: {e}"
                    )))
                })?,
            };
            mutate(&mut doc)?;
            let value = serde_json::to_value(&doc)
                .map_err(|e| RpcError::Backend(BackendError::Failed(e.to_string())))?;
            match self.rpc.call(
                "doc.set",
                json!({"name": "herdr-app", "value": value, "version": version}),
            ) {
                Ok(_) => return Ok(()),
                Err(RpcError::Api { message, .. })
                    if attempt == 0 && message.to_ascii_lowercase().contains("conflict") => {}
                Err(e) => return Err(e),
            }
        }
        Err(RpcError::Backend(BackendError::Failed(
            "herdr-app doc update conflicted twice".to_string(),
        )))
    }

    /// Marks `pane_id` as actively viewed/interacted with for 5s so screen
    /// changes emit `pane_updated` within ~250ms.
    pub fn note_watch(&self, pane_id: &str, hash: Option<u64>) {
        let mut w = lock(&self.watched);
        let entry = w.entry(pane_id.to_string()).or_insert(WatchedPane {
            until: Instant::now() + Duration::from_secs(5),
            last_hash: hash,
        });
        entry.until = Instant::now() + Duration::from_secs(5);
        if hash.is_some() {
            entry.last_hash = hash;
        }
    }

    fn poll_watched(&self) {
        let now = Instant::now();
        let ids: Vec<(String, Option<u64>)> = {
            let mut w = lock(&self.watched);
            w.retain(|_, v| v.until > now);
            w.iter().map(|(k, v)| (k.clone(), v.last_hash)).collect()
        };
        if ids.is_empty() || lock(&self.subs).is_empty() {
            return;
        }
        for (id, prev_hash) in ids {
            let Ok(r) = self
                .rpc
                .call("terminal.read", json!({"terminal": id, "lines": 60}))
            else {
                continue;
            };
            let text = r.get("text").and_then(Value::as_str).unwrap_or("");
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for b in text.bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
            if prev_hash != Some(h) {
                {
                    let mut w = lock(&self.watched);
                    if let Some(entry) = w.get_mut(&id) {
                        entry.last_hash = Some(h);
                    }
                }
                let ev = {
                    let mut g = lock(&self.state);
                    g.1.touch(&id)
                };
                if let Some(ev) = ev {
                    let subs = lock(&self.subs).clone();
                    for q in subs {
                        q.push(ev.clone());
                    }
                }
            }
        }
    }

    #[must_use]
    pub fn subscribe(&self) -> Box<dyn EventSource> {
        let q = Arc::new(SubQueue::new());
        lock(&self.subs).push(Arc::clone(&q));
        Box::new(LiveEvents { queue: q })
    }
}

struct LiveEvents {
    queue: Arc<SubQueue>,
}

impl EventSource for LiveEvents {
    fn ack(&self) -> Value {
        json!({"id": "events", "result": {"type": "ok"}})
    }

    fn next_event(&mut self) -> Option<Result<Value, BackendError>> {
        self.queue.pop().map(Ok)
    }

    fn closer(&self) -> Box<dyn Fn() + Send + Sync> {
        let q = Arc::clone(&self.queue);
        Box::new(move || q.close())
    }
}
