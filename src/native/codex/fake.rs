//! A scripted Codex daemon for the tests: it keeps threads, turns and
//! listed terminals, answers the calls a run makes, and can lose an answer
//! after doing what was asked, refuse a method, or go dark.

use super::rpc::{Failure, RpcError};
use super::runs::Call;
use futures::future::BoxFuture;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct FakeTurn {
    pub id: String,
    pub status: &'static str,
    pub client_id: Option<String>,
    pub text: String,
    /// The agent's last message, listed once the turn has ended.
    pub answer: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FakeThread {
    pub cwd: String,
    /// `notLoaded`, `idle`, `active` or `systemError`.
    pub status: &'static str,
    /// Oldest first.
    pub turns: Vec<FakeTurn>,
    /// Listed background terminals: process ids.
    pub terminals: Vec<String>,
}

#[derive(Default)]
pub struct State {
    pub threads: HashMap<String, FakeThread>,
    /// Methods whose answer is lost after the call took effect.
    pub lose: HashSet<&'static str>,
    /// Methods whose call takes effect and is answered with an empty object.
    pub garble: HashSet<&'static str>,
    /// Methods refused with an error, nothing done.
    pub refuse: HashSet<&'static str>,
    /// Every call is never sent.
    pub dark: bool,
    /// The posture `thread/start` answers with is not the worker's.
    pub wrong_posture: bool,
    /// What `thread/turns/list` lags behind by: the newest turns it leaves out.
    pub stale_turns: usize,
    /// Page size of the terminal list.
    pub terminal_page: usize,
    /// Empty pages, each with a cursor, the terminal list gives before its first real one.
    pub empty_terminal_pages: usize,
    /// Interrupts and terminations are answered and change nothing.
    pub stubborn: bool,
    /// The threads archived, in order.
    pub archived: Vec<String>,
    /// The models `model/list` offers.
    pub models: Vec<String>,
    /// The efforts it lists for each of them.
    pub efforts: Vec<String>,
    /// Every call, in order.
    pub calls: Vec<(String, Value)>,
    /// One call of this method waits: the first is told when it is reached,
    /// and the call goes on once the second is told.
    pub pause: Option<(&'static str, Arc<Notify>, Arc<Notify>)>,
    /// The context readings a connection has heard, by thread, oldest first.
    pub usage: HashMap<String, Vec<super::workers::Usage>>,
    next: u32,
}

#[derive(Default)]
pub struct FakeDaemon {
    pub state: Mutex<State>,
}

impl FakeDaemon {
    pub fn new() -> Self {
        let daemon = Self::default();
        daemon.with(|s| {
            s.terminal_page = 50;
            s.models = vec!["gpt-6.2-sol".into()];
            s.efforts = ["low", "medium", "high", "xhigh", "ultra"].map(String::from).to_vec();
        });
        daemon
    }

    pub fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.state.lock().unwrap())
    }

    pub fn thread(&self, id: &str) -> FakeThread {
        self.with(|s| s.threads[id].clone())
    }

    /// The worker ends the thread's newest turn as `status`.
    pub fn end_turn(&self, thread: &str, status: &'static str) {
        self.with(|s| {
            let t = s.threads.get_mut(thread).unwrap();
            t.turns.last_mut().unwrap().status = status;
            t.status = "idle";
        })
    }

    /// The worker ends the thread's newest turn as `status`, answering `text`.
    pub fn answer_turn(&self, thread: &str, status: &'static str, text: &str) {
        self.with(|s| {
            let t = s.threads.get_mut(thread).unwrap();
            let turn = t.turns.last_mut().unwrap();
            turn.status = status;
            turn.answer = Some(text.to_string());
            t.status = "idle";
        })
    }

    /// A turn the worker took and ended without bot-hq (as if sent before).
    pub fn push_turn(&self, thread: &str, status: &'static str, client_id: &str) {
        self.with(|s| {
            s.next += 1;
            let id = format!("tu-{}", s.next);
            let t = s.threads.get_mut(thread).unwrap();
            t.turns.push(FakeTurn { id, status, client_id: Some(client_id.into()), text: String::new(), answer: None });
        })
    }

    pub fn calls_of(&self, method: &str) -> usize {
        self.with(|s| s.calls.iter().filter(|(m, _)| m == method).count())
    }

    fn answer(&self, method: &str, params: &Value) -> Result<Value, Failure> {
        let mut s = self.state.lock().unwrap();
        s.calls.push((method.to_string(), params.clone()));
        if s.dark {
            return Err(Failure::NotSent { method: method.into() });
        }
        if s.refuse.contains(method) {
            return Err(Failure::Rpc { method: method.into(), error: RpcError { code: -32603, message: "refused by the test".into() } });
        }
        let thread_id = params.get("threadId").and_then(Value::as_str).map(str::to_owned);
        let not_found = |method: &str, id: &str| Failure::Rpc { method: method.into(), error: RpcError { code: -32600, message: format!("thread not found: {id}") } };
        let answer = match method {
            "model/list" => {
                let efforts: Vec<Value> = s.efforts.iter().map(|effort| json!({"reasoningEffort": effort, "description": effort})).collect();
                let listed: Vec<Value> = s.models.iter().map(|name| json!({"id": name, "model": name, "displayName": name, "hidden": false, "supportedReasoningEfforts": efforts})).collect();
                json!({"data": listed, "nextCursor": null})
            }
            "thread/start" => {
                s.next += 1;
                let id = format!("th-{}", s.next);
                let cwd = params["cwd"].as_str().unwrap().to_string();
                s.threads.insert(id.clone(), FakeThread { cwd: cwd.clone(), status: "idle", turns: vec![], terminals: vec![] });
                let network = s.wrong_posture;
                json!({
                    "thread": {"id": id},
                    "approvalPolicy": "never",
                    "sandbox": {"type": "workspaceWrite", "writableRoots": [], "networkAccess": network, "excludeTmpdirEnvVar": true, "excludeSlashTmp": true},
                    "activePermissionProfile": {"id": "bhq-worker", "extends": null},
                    "model": params["model"],
                    "modelProvider": "openai",
                    "runtimeWorkspaceRoots": [cwd],
                    "instructionSources": [],
                    "approvalsReviewer": "user",
                    "cwd": cwd,
                })
            }
            "thread/resume" => {
                let id = thread_id.unwrap();
                let network = s.wrong_posture;
                let Some(t) = s.threads.get_mut(&id) else { return Err(not_found(method, &id)) };
                if t.status == "notLoaded" {
                    t.status = "idle";
                }
                let cwd = params["cwd"].as_str().unwrap().to_string();
                json!({
                    "thread": {"id": id},
                    "approvalPolicy": "never",
                    "sandbox": {"type": "workspaceWrite", "writableRoots": [], "networkAccess": network, "excludeTmpdirEnvVar": true, "excludeSlashTmp": true},
                    "activePermissionProfile": {"id": "bhq-worker", "extends": null},
                    "model": "m",
                    "modelProvider": "openai",
                    "runtimeWorkspaceRoots": [cwd],
                    "instructionSources": [],
                    "approvalsReviewer": "user",
                    "cwd": cwd,
                })
            }
            "turn/start" => {
                let id = thread_id.unwrap();
                s.next += 1;
                let turn = format!("tu-{}", s.next);
                let Some(t) = s.threads.get_mut(&id) else { return Err(not_found(method, &id)) };
                if t.status == "notLoaded" {
                    return Err(not_found(method, &id));
                }
                let text = params["input"][0]["text"].as_str().unwrap_or_default().to_string();
                let client_id = params.get("clientUserMessageId").and_then(Value::as_str).map(str::to_owned);
                t.turns.push(FakeTurn { id: turn.clone(), status: "inProgress", client_id, text, answer: None });
                t.status = "active";
                json!({"turn": {"id": turn, "status": "inProgress", "items": []}})
            }
            "thread/read" => {
                let id = thread_id.unwrap();
                let Some(t) = s.threads.get(&id) else { return Err(not_found(method, &id)) };
                let status = if t.status == "active" { json!({"type": "active", "activeFlags": []}) } else { json!({"type": t.status}) };
                json!({"thread": {"id": id, "status": status, "cwd": t.cwd}})
            }
            "thread/turns/list" => {
                let id = thread_id.unwrap();
                let Some(t) = s.threads.get(&id) else { return Err(not_found(method, &id)) };
                let shown = t.turns.len().saturating_sub(s.stale_turns);
                let newest_first: Vec<&FakeTurn> = t.turns[..shown].iter().rev().collect();
                let start: usize = params.get("cursor").and_then(Value::as_str).map(|c| c.parse().unwrap()).unwrap_or(0);
                let limit = params["limit"].as_u64().unwrap_or(10) as usize;
                let page: Vec<Value> = newest_first
                    .iter()
                    .skip(start)
                    .take(limit)
                    .map(|turn| {
                        let mut item = json!({"type": "userMessage", "id": format!("i-{}", turn.id), "content": [{"type": "text", "text": turn.text}]});
                        if let Some(client) = &turn.client_id {
                            item["clientId"] = json!(client);
                        }
                        let mut items = vec![item];
                        if let (Some(answer), false) = (&turn.answer, turn.status == "inProgress") {
                            items.push(json!({"type": "agentMessage", "id": format!("a-{}", turn.id), "text": answer}));
                        }
                        json!({"id": turn.id, "status": turn.status, "items": items})
                    })
                    .collect();
                let next = (start + limit < newest_first.len()).then(|| (start + limit).to_string());
                json!({"data": page, "nextCursor": next, "backwardsCursor": null})
            }
            "thread/backgroundTerminals/list" => {
                let id = thread_id.unwrap();
                let page_size = s.terminal_page;
                let Some(t) = s.threads.get(&id) else { return Err(not_found(method, &id)) };
                if t.status == "notLoaded" {
                    return Err(not_found(method, &id));
                }
                let cursor = params.get("cursor").and_then(Value::as_str);
                let lead: usize = match cursor {
                    None => 0,
                    Some(c) => c.strip_prefix('e').map(|k| k.parse().unwrap()).unwrap_or(usize::MAX),
                };
                if lead < s.empty_terminal_pages {
                    let next = if lead + 1 < s.empty_terminal_pages { format!("e{}", lead + 1) } else { "0".to_string() };
                    return Ok(json!({"data": [], "nextCursor": next}));
                }
                let start: usize = cursor.filter(|c| !c.starts_with('e')).map(|c| c.parse().unwrap()).unwrap_or(0);
                let page: Vec<Value> = t.terminals.iter().skip(start).take(page_size).map(|p| json!({"processId": p, "command": "sleep 9", "cwd": t.cwd, "itemId": "i"})).collect();
                let next = (start + page_size < t.terminals.len()).then(|| (start + page_size).to_string());
                json!({"data": page, "nextCursor": next})
            }
            "turn/interrupt" => {
                let id = thread_id.unwrap();
                let turn = params["turnId"].as_str().unwrap().to_string();
                let stubborn = s.stubborn;
                let Some(t) = s.threads.get_mut(&id) else { return Err(not_found(method, &id)) };
                if !stubborn {
                    if let Some(found) = t.turns.iter_mut().find(|t| t.id == turn && t.status == "inProgress") {
                        found.status = "interrupted";
                    }
                    if t.turns.iter().all(|t| t.status != "inProgress") {
                        t.status = "idle";
                    }
                }
                json!({})
            }
            "thread/backgroundTerminals/terminate" => {
                let id = thread_id.unwrap();
                let process = params["processId"].as_str().unwrap().to_string();
                let stubborn = s.stubborn;
                let Some(t) = s.threads.get_mut(&id) else { return Err(not_found(method, &id)) };
                let had = t.terminals.contains(&process);
                if !stubborn {
                    t.terminals.retain(|p| *p != process);
                }
                json!({"terminated": had && !stubborn})
            }
            "thread/archive" => {
                let id = thread_id.unwrap();
                if s.archived.contains(&id) {
                    // Not known of the real daemon: the fake refuses it.
                    return Err(Failure::Rpc { method: method.into(), error: RpcError { code: -32600, message: format!("thread {id} is archived") } });
                }
                let Some(t) = s.threads.get_mut(&id) else { return Err(not_found(method, &id)) };
                t.status = "notLoaded";
                s.archived.push(id);
                json!({})
            }
            "thread/list" => {
                assert_eq!(params["archived"], json!(true), "the fake lists archived threads only");
                let asked: Vec<String> = params["includedThreadIds"].as_array().unwrap().iter().map(|id| id.as_str().unwrap().to_string()).collect();
                let listed: Vec<Value> = s.archived.iter().filter(|id| asked.contains(id)).map(|id| json!({"id": id, "cwd": s.threads[id].cwd})).collect();
                json!({"data": listed, "nextCursor": null})
            }
            "thread/unsubscribe" => {
                let id = thread_id.unwrap();
                if !s.threads.contains_key(&id) {
                    return Err(not_found(method, &id));
                }
                json!({"status": "unsubscribed"})
            }
            other => panic!("the fake daemon does not know {other}"),
        };
        if s.lose.contains(method) {
            return Err(Failure::Timeout { method: method.into(), after: Duration::from_secs(30) });
        }
        if s.garble.contains(method) {
            return Ok(json!({}));
        }
        Ok(answer)
    }
}

impl Call for FakeDaemon {
    fn call<'a>(&'a self, method: &'a str, params: Value) -> BoxFuture<'a, Result<Value, Failure>> {
        Box::pin(async move {
            let paused = self.with(|s| match &s.pause {
                Some((at, _, _)) if *at == method => s.pause.take(),
                _ => None,
            });
            if let Some((_, reached, release)) = paused {
                reached.notify_one();
                release.notified().await;
            }
            self.answer(method, &params)
        })
    }
}

/// The tests' worker homes: every home is served by one [`FakeDaemon`],
/// whose generation the test sets, and which the test can refuse to attest.
pub struct FakeDaemons {
    pub daemon: Arc<FakeDaemon>,
    pub generation: Arc<Mutex<String>>,
    /// The refusal `ready` answers with, when set.
    pub refuse_ready: Mutex<Option<super::daemon::Refusal>>,
    /// The worktrees `ready` attested, in order.
    pub attested: Mutex<Vec<std::path::PathBuf>>,
    /// The refusal `open_conn` answers with, when set (a daemon down, a home signed out).
    pub refuse_open: Mutex<Option<super::daemon::Refusal>>,
    /// The daemon is not serving: an observation is refused `daemon_down`;
    /// `ready` (or a removal's open) starts it again.
    pub down: std::sync::atomic::AtomicBool,
    /// How many times a daemon was started.
    pub starts: std::sync::atomic::AtomicUsize,
    /// What `alive` answers of a generation (`Yes` when not named).
    pub alive: Mutex<HashMap<String, super::census::Alive>>,
    /// What the census finds, and what it was asked of (the session, the worktree).
    pub survivors: Mutex<Vec<super::census::Survivor>>,
    pub censused: Mutex<Vec<(u32, std::path::PathBuf)>>,
    /// `ready` waits here when set: it tells the first, then waits for the second.
    pub ready_pause: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    fences: super::runs::Fences,
}

impl Default for FakeDaemons {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeDaemons {
    pub fn new() -> Self {
        Self {
            daemon: Arc::new(FakeDaemon::new()),
            generation: Arc::new(Mutex::new("100@boot/1.0".into())),
            refuse_ready: Mutex::new(None),
            attested: Mutex::new(Vec::new()),
            refuse_open: Mutex::new(None),
            down: Default::default(),
            starts: Default::default(),
            alive: Default::default(),
            survivors: Default::default(),
            censused: Default::default(),
            ready_pause: Default::default(),
            fences: Default::default(),
        }
    }
}

struct FakeConn {
    daemon: Arc<FakeDaemon>,
    generation: Arc<Mutex<String>>,
}

impl super::workers::Daemon for FakeConn {
    fn call(&self) -> &dyn Call {
        &*self.daemon
    }

    fn generation_now(&self) -> Result<String, super::daemon::Refusal> {
        Ok(self.generation.lock().unwrap().clone())
    }

    fn versions(&self) -> (Option<String>, Option<String>) {
        (Some("0.172.0".into()), Some("0.172.0".into()))
    }

    fn usage(&self, thread: &str) -> Vec<super::workers::Usage> {
        self.daemon.with(|s| s.usage.get(thread).cloned().unwrap_or_default())
    }
}

impl super::workers::Daemons for FakeDaemons {
    fn ready<'a>(&'a self, _home: &'a std::path::Path, worktree: &'a std::path::Path) -> BoxFuture<'a, Result<Arc<dyn super::workers::Daemon>, super::daemon::Refusal>> {
        Box::pin(async move {
            let pause = self.ready_pause.lock().unwrap().clone();
            if let Some((reached, release)) = pause {
                reached.notify_one();
                release.notified().await;
            }
            self.attested.lock().unwrap().push(worktree.to_path_buf());
            if let Some(refusal) = self.refuse_ready.lock().unwrap().clone() {
                return Err(refusal);
            }
            // As `daemon::ensure_serving`: a daemon is started only for whoever may still ask.
            if self.down.load(std::sync::atomic::Ordering::SeqCst) {
                if let Err(no_longer) = crate::native::asked::still().await {
                    return Err((super::runs::NO_LONGER_ASKED, format!("{no_longer:#}; the worker daemon was not started")));
                }
            }
            self.serve();
            Ok(Arc::new(FakeConn { daemon: self.daemon.clone(), generation: self.generation.clone() }) as Arc<dyn super::workers::Daemon>)
        })
    }

    fn open_conn<'a>(&'a self, _home: &'a std::path::Path, start: bool) -> BoxFuture<'a, Result<Arc<dyn super::workers::Daemon>, super::daemon::Refusal>> {
        Box::pin(async move {
            if let Some(refusal) = self.refuse_open.lock().unwrap().clone() {
                return Err(refusal);
            }
            if start {
                self.serve();
            } else if self.down.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(("daemon_down", "the worker daemon is not serving".into()));
            }
            Ok(Arc::new(FakeConn { daemon: self.daemon.clone(), generation: self.generation.clone() }) as Arc<dyn super::workers::Daemon>)
        })
    }

    fn fences(&self) -> &super::runs::Fences {
        &self.fences
    }

    fn alive(&self, generation: &str) -> super::census::Alive {
        self.alive.lock().unwrap().get(generation).copied().unwrap_or(super::census::Alive::Yes)
    }

    fn census(&self, session: u32, worktree: &std::path::Path) -> Result<Vec<super::census::Survivor>, String> {
        self.censused.lock().unwrap().push((session, worktree.to_path_buf()));
        Ok(self.survivors.lock().unwrap().clone())
    }
}

impl FakeDaemons {
    /// The daemon dies: its process (of the generation now) is gone, it is
    /// not serving, and its threads are not loaded by anybody.
    pub fn die(&self) {
        let generation = self.generation.lock().unwrap().clone();
        self.alive.lock().unwrap().insert(generation, super::census::Alive::No);
        self.down.store(true, std::sync::atomic::Ordering::SeqCst);
        self.daemon.with(|s| {
            for thread in s.threads.values_mut() {
                thread.status = "notLoaded";
            }
        });
    }

    /// A daemon is started when it is not serving: a new generation.
    fn serve(&self) {
        if self.down.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut generation = self.generation.lock().unwrap();
            *generation = format!("{}@boot/2.0", 100 + self.starts.load(std::sync::atomic::Ordering::SeqCst));
        }
    }
}
