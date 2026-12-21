//! Proxy to Roblox's official Studio MCP server (StudioMCP.exe).
//!
//! It is started in the background as a child process speaking MCP over
//! stdio. Its tool list is served from Studio's own tools-cache.json until the
//! live list arrives, so startup never waits for it. Every official tool keeps
//! its name, schema and result untouched: nothing the official server can do
//! is lost.

use crate::config::{Config, VERSION};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CALL_TIMEOUT: Duration = Duration::from_secs(15 * 60);

enum St {
    Idle,
    Starting,
    Ready,
    Failed(String),
}

struct Inner {
    state: St,
    stdin: Option<ChildStdin>,
    child: Option<Child>,
    gen: u64,
}

pub struct Official {
    cmd: Option<(String, Vec<String>)>,
    inner: Mutex<Inner>,
    cv: Condvar,
    pending: Mutex<HashMap<u64, mpsc::Sender<Value>>>,
    next: AtomicU64,
    tools: Mutex<Vec<Value>>,
    live: Mutex<bool>,
    instructions: Mutex<Option<String>>,
    studios: Mutex<Option<(Instant, Vec<Value>)>>,
    last_used: Mutex<Instant>,
    idle: Option<Duration>,
    /// results of tools whose answer does not change within a session
    memo: Mutex<HashMap<String, Value>>,
    on_list_changed: Box<dyn Fn() + Send + Sync>,
}

impl Official {
    pub fn new(cfg: &Config, on_list_changed: Box<dyn Fn() + Send + Sync>) -> Arc<Official> {
        Arc::new(Official {
            cmd: find_cmd(cfg),
            inner: Mutex::new(Inner { state: St::Idle, stdin: None, child: None, gen: 0 }),
            cv: Condvar::new(),
            pending: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            tools: Mutex::new(load_cache()),
            live: Mutex::new(false),
            instructions: Mutex::new(None),
            studios: Mutex::new(None),
            last_used: Mutex::new(Instant::now()),
            idle: (cfg.official_idle_mins > 0).then(|| Duration::from_secs(cfg.official_idle_mins * 60)),
            memo: Mutex::new(HashMap::new()),
            on_list_changed,
        })
    }

    pub fn command(&self) -> Option<String> {
        self.cmd.as_ref().map(|(p, a)| {
            if a.is_empty() { p.clone() } else { format!("{p} {}", a.join(" ")) }
        })
    }

    pub fn tools(&self) -> Vec<Value> {
        self.tools.lock().unwrap().clone()
    }

    pub fn tool_names(&self) -> Vec<String> {
        self.tools
            .lock()
            .unwrap()
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str).map(String::from))
            .collect()
    }

    pub fn has_tool(&self, name: &str) -> bool {
        self.tools
            .lock()
            .unwrap()
            .iter()
            .any(|t| t.get("name").and_then(Value::as_str) == Some(name))
    }

    pub fn state(&self) -> String {
        if self.cmd.is_none() {
            return "not found".into();
        }
        match &self.inner.lock().unwrap().state {
            St::Idle => "idle".into(),
            St::Starting => "starting".into(),
            St::Ready => format!(
                "ready ({} tools{})",
                self.tools.lock().unwrap().len(),
                if *self.live.lock().unwrap() { "" } else { ", cached list" }
            ),
            St::Failed(e) => format!("failed: {e}"),
        }
    }

    /// The official server's own instructions, waiting at most `wait` for it to start.
    pub fn instructions(&self, wait: Duration) -> Option<String> {
        let deadline = Instant::now() + wait;
        let mut g = self.inner.lock().unwrap();
        while matches!(g.state, St::Starting) {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            g = self.cv.wait_timeout(g, deadline - now).unwrap().0;
        }
        drop(g);
        // not started yet (it starts on first use): the copy from last time
        self.instructions.lock().unwrap().clone().or_else(|| fs::read_to_string(instructions_cache()).ok())
    }

    /// Stop the official server after `idle` without calls; the next call starts it again.
    pub fn start_reaper(self: &Arc<Self>) {
        let Some(idle) = self.idle else { return };
        let me = Arc::downgrade(self);
        thread::spawn(move || loop {
            thread::sleep(Duration::from_secs(30));
            let Some(o) = me.upgrade() else { return };
            let quiet = o.last_used.lock().unwrap().elapsed() > idle && o.pending.lock().unwrap().is_empty();
            let mut g = o.inner.lock().unwrap();
            if quiet && matches!(g.state, St::Ready) {
                g.gen += 1; // the reader of the old child must not mark us failed
                g.stdin = None;
                if let Some(mut c) = g.child.take() {
                    let _ = c.kill();
                }
                g.state = St::Idle;
            }
        });
    }

    fn finish_boot(&self, r: Result<bool, String>) {
        let changed = {
            let mut g = self.inner.lock().unwrap();
            match r {
                Ok(changed) => {
                    g.state = St::Ready;
                    changed
                }
                Err(e) => {
                    if let Some(mut c) = g.child.take() {
                        let _ = c.kill();
                    }
                    g.stdin = None;
                    g.state = St::Failed(e);
                    false
                }
            }
        };
        self.cv.notify_all();
        if changed {
            (self.on_list_changed)();
        }
    }

    fn ensure_ready(self: &Arc<Self>, wait: Duration) -> Result<(), String> {
        if self.cmd.is_none() {
            return Err("the official Studio MCP (StudioMCP) was not found; set --official-cmd".into());
        }
        let deadline = Instant::now() + wait;
        let mut g = self.inner.lock().unwrap();
        loop {
            match &g.state {
                St::Ready => return Ok(()),
                St::Starting => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err("the official Studio MCP is still starting; try again".into());
                    }
                    g = self.cv.wait_timeout(g, deadline - now).unwrap().0;
                }
                St::Idle | St::Failed(_) => {
                    g.state = St::Starting;
                    drop(g);
                    let r = self.boot();
                    let out = r.as_ref().map(|_| ()).map_err(|e| e.clone());
                    self.finish_boot(r);
                    return out.map_err(|e| format!("official Studio MCP: {e}"));
                }
            }
        }
    }

    /// Start the child and do the MCP handshake. Ok(true) if its tool list
    /// differs from the one served so far.
    fn boot(self: &Arc<Self>) -> Result<bool, String> {
        let (prog, args) = self.cmd.clone().ok_or("not found")?;
        let mut c = Command::new(&prog);
        c.args(&args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        crate::runners::scrub_env(&mut c);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = c.spawn().map_err(|e| format!("cannot start {prog}: {e}"))?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let gen = {
            let mut g = self.inner.lock().unwrap();
            if let Some(mut old) = g.child.take() {
                let _ = old.kill();
            }
            g.gen += 1;
            g.stdin = Some(stdin);
            g.child = Some(child);
            g.gen
        };
        let me = self.clone();
        thread::spawn(move || me.reader(stdout, gen));

        let init = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                // what our own client can do, so official tools may ask the user
                // (elicitation), sample, or read roots through us
                "capabilities": forwardable_caps(),
                "clientInfo": { "name": "rust-roblox-mcp", "version": VERSION },
            }),
            Duration::from_secs(60),
        )?;
        if let Some(s) = init.get("instructions").and_then(Value::as_str) {
            *self.instructions.lock().unwrap() = Some(s.to_string());
            let _ = fs::create_dir_all(crate::auth::data_dir());
            let _ = fs::write(instructions_cache(), s);
        }
        self.write(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))?;
        self.refresh_tools()
    }

    fn refresh_tools(&self) -> Result<bool, String> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let r = self.request("tools/list", params, Duration::from_secs(60))?;
            if let Some(ts) = r.get("tools").and_then(Value::as_array) {
                all.extend(ts.iter().cloned());
            }
            cursor = r.get("nextCursor").and_then(Value::as_str).map(String::from);
            if cursor.is_none() {
                break;
            }
        }
        let names = |v: &[Value]| -> Vec<String> {
            let mut n: Vec<String> =
                v.iter().filter_map(|t| t["name"].as_str().map(String::from)).collect();
            n.sort();
            n
        };
        let mut t = self.tools.lock().unwrap();
        let changed = names(&t) != names(&all);
        *t = all;
        *self.live.lock().unwrap() = true;
        Ok(changed)
    }

    fn reader(self: Arc<Self>, stdout: ChildStdout, gen: u64) {
        let r = BufReader::new(stdout);
        for line in r.lines() {
            let Ok(line) = line else { break };
            let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else { continue };
            let method = msg.get("method").and_then(Value::as_str);
            match (msg.get("id"), method) {
                (Some(id), None) => {
                    if let Some(id) = id.as_u64() {
                        if let Some(tx) = self.pending.lock().unwrap().remove(&id) {
                            let _ = tx.send(msg);
                        }
                    }
                }
                (Some(id), Some(m)) => {
                    // A request from the official server to its client: answer ping,
                    // forward the rest (elicitation, sampling, roots) to our client.
                    if m == "ping" {
                        let _ = self.write(&json!({ "jsonrpc": "2.0", "id": id, "result": {} }));
                    } else {
                        let (me, id, m) = (self.clone(), id.clone(), m.to_string());
                        let params = msg.get("params").cloned().unwrap_or(json!({}));
                        thread::spawn(move || {
                            let reply = match crate::mcp::request_client(&m, params, Duration::from_secs(600)) {
                                Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
                                Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": e } }),
                            };
                            let _ = me.write(&reply);
                        });
                    }
                }
                (None, Some("notifications/progress" | "notifications/message")) => {
                    crate::mcp::send(&msg);
                }
                (None, Some("notifications/tools/list_changed")) => {
                    let me = self.clone();
                    thread::spawn(move || {
                        if let Ok(true) = me.refresh_tools() {
                            (me.on_list_changed)();
                        }
                    });
                }
                _ => {}
            }
        }
        // EOF: the child exited.
        let mut g = self.inner.lock().unwrap();
        if g.gen == gen {
            g.stdin = None;
            if let Some(mut c) = g.child.take() {
                let _ = c.kill();
            }
            if matches!(g.state, St::Ready) {
                g.state = St::Failed("exited".into());
            }
        }
        drop(g);
        self.pending.lock().unwrap().clear(); // wakes waiters with an error
        self.cv.notify_all();
    }

    fn write(&self, v: &Value) -> Result<(), String> {
        let mut g = self.inner.lock().unwrap();
        let w = g.stdin.as_mut().ok_or("official Studio MCP is not running")?;
        let mut s = v.to_string();
        s.push('\n');
        w.write_all(s.as_bytes()).and_then(|_| w.flush()).map_err(|e| e.to_string())
    }

    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, tx);
        if let Err(e) = self.write(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })) {
            self.pending.lock().unwrap().remove(&id);
            return Err(e);
        }
        match rx.recv_timeout(timeout) {
            Ok(msg) => {
                if let Some(err) = msg.get("error") {
                    Err(err.get("message").and_then(Value::as_str).unwrap_or("error").to_string())
                } else {
                    Ok(msg.get("result").cloned().unwrap_or(Value::Null))
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.pending.lock().unwrap().remove(&id);
                Err(format!("official Studio MCP did not answer {method} within {}s", timeout.as_secs()))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("official Studio MCP exited".into()),
        }
    }

    /// The official list_roblox_studios entries, cached for a few seconds.
    pub fn studios(self: &Arc<Self>) -> Result<Vec<Value>, String> {
        if let Some((t, v)) = self.studios.lock().unwrap().as_ref() {
            if t.elapsed() < Duration::from_secs(5) {
                return Ok(v.clone());
            }
        }
        let r = self.call_tool("list_roblox_studios", json!({}))?;
        let text = r["content"][0]["text"].as_str().unwrap_or("{}");
        let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        let list = v["studios"].as_array().cloned().unwrap_or_default();
        *self.studios.lock().unwrap() = Some((Instant::now(), list.clone()));
        Ok(list)
    }

    pub fn schema(&self, name: &str) -> Option<Value> {
        self.tools
            .lock()
            .unwrap()
            .iter()
            .find(|t| t.get("name").and_then(Value::as_str) == Some(name))
            .and_then(|t| t.get("inputSchema").cloned())
    }

    /// Call an official tool; returns its MCP result object unchanged.
    pub fn call_tool(self: &Arc<Self>, name: &str, args: Value) -> Result<Value, String> {
        self.call_tool_meta(name, args, None)
    }

    /// Same, passing the client's _meta (its progressToken) through.
    pub fn call_tool_meta(self: &Arc<Self>, name: &str, args: Value, meta: Option<Value>) -> Result<Value, String> {
        *self.last_used.lock().unwrap() = Instant::now();
        let key = MEMO_TOOLS.contains(&name).then(|| format!("{name} {args}"));
        if let Some(k) = &key {
            if let Some(v) = self.memo.lock().unwrap().get(k) {
                return Ok(v.clone());
            }
        }
        let r = self.call_tool_uncached(name, args, meta)?;
        if let Some(k) = key {
            if r.get("isError").and_then(Value::as_bool) != Some(true) {
                self.memo.lock().unwrap().insert(k, r.clone());
            }
        }
        Ok(r)
    }

    fn call_tool_uncached(self: &Arc<Self>, name: &str, args: Value, meta: Option<Value>) -> Result<Value, String> {
        self.ensure_ready(Duration::from_secs(90))?;
        *self.last_used.lock().unwrap() = Instant::now();
        let args = if args.is_null() { json!({}) } else { args };
        let mut params = json!({ "name": name, "arguments": args });
        if let Some(m) = meta.filter(Value::is_object) {
            params["_meta"] = m;
        }
        self.request("tools/call", params, CALL_TIMEOUT)
    }
}

/// Official tools whose answers do not change during a session.
const MEMO_TOOLS: &[&str] = &["get_best_practices", "list_roblox_skills", "get_roblox_skill"];

fn instructions_cache() -> PathBuf {
    crate::auth::data_dir().join("official-instructions.txt")
}

fn forwardable_caps() -> Value {
    let c = crate::mcp::client_caps(Duration::from_secs(3));
    let mut out = serde_json::Map::new();
    for k in ["elicitation", "sampling", "roots"] {
        if let Some(v) = c.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    Value::Object(out)
}

fn load_cache() -> Vec<Value> {
    let Some(base) = env::var_os("LOCALAPPDATA") else { return vec![] };
    let p = PathBuf::from(base).join("Roblox").join("StudioMCP").join("tools-cache.json");
    fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("tools").and_then(Value::as_array).cloned())
        .unwrap_or_default()
}

pub fn cache_len() -> usize {
    load_cache().len()
}

/// Newest RobloxStudioBeta in Studio's install folders.
pub fn find_studio() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        let p = PathBuf::from("/Applications/RobloxStudio.app/Contents/MacOS/RobloxStudio");
        return p.is_file().then_some(p);
    }
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for v in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        let Some(base) = env::var_os(v) else { continue };
        let Ok(rd) = fs::read_dir(PathBuf::from(base).join("Roblox").join("Versions")) else { continue };
        for e in rd.flatten() {
            let p = e.path().join("RobloxStudioBeta.exe");
            if let Ok(m) = fs::metadata(&p) {
                let t = m.modified().unwrap_or(UNIX_EPOCH);
                if best.as_ref().map_or(true, |(bt, _)| t > *bt) {
                    best = Some((t, p));
                }
            }
        }
    }
    best.map(|(_, p)| p)
}

/// The StudioMCP.exe path written in Roblox's own mcp.bat launcher.
fn from_mcp_bat() -> Option<PathBuf> {
    let bat = PathBuf::from(env::var_os("LOCALAPPDATA")?).join("Roblox").join("mcp.bat");
    let text = fs::read_to_string(bat).ok()?;
    text.split('"')
        .filter(|s| s.to_ascii_lowercase().ends_with("studiomcp.exe"))
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

/// Studio's ContentFolder from the registry; StudioMCP.exe sits next to it.
fn from_registry() -> Option<PathBuf> {
    let mut c = Command::new("reg");
    c.args(["query", r"HKCU\Software\Roblox\RobloxStudio", "/v", "ContentFolder"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let out = c.output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().find(|l| l.contains("ContentFolder"))?;
    let folder = line.split("REG_SZ").nth(1)?.trim();
    let p = PathBuf::from(folder).parent()?.join("StudioMCP.exe");
    p.is_file().then_some(p)
}

/// Locate the official server: --official-cmd, else the newest StudioMCP
/// in Studio's install folders, else Roblox's mcp.bat launcher.
pub fn find_cmd(cfg: &Config) -> Option<(String, Vec<String>)> {
    if let Some(c) = &cfg.official_cmd {
        if Path::new(c).is_file() {
            return Some((c.clone(), vec![]));
        }
        let mut parts = c.split_whitespace().map(String::from);
        let prog = parts.next()?;
        return Some((prog, parts.collect()));
    }
    let mut roots: Vec<PathBuf> = vec![];
    let exe = if cfg!(windows) { "StudioMCP.exe" } else { "StudioMCP" };
    if cfg!(windows) {
        for v in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(p) = env::var_os(v) {
                roots.push(PathBuf::from(p).join("Roblox").join("Versions"));
            }
        }
    }
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for r in roots {
        let Ok(rd) = fs::read_dir(&r) else { continue };
        for e in rd.flatten() {
            let p = e.path().join(exe);
            if let Ok(m) = fs::metadata(&p) {
                let t = m.modified().unwrap_or(UNIX_EPOCH);
                if best.as_ref().map_or(true, |(bt, _)| t > *bt) {
                    best = Some((t, p));
                }
            }
        }
    }
    if let Some((_, p)) = best {
        return Some((p.to_string_lossy().into_owned(), vec![]));
    }
    if cfg!(windows) {
        if let Some(p) = from_mcp_bat().or_else(from_registry) {
            return Some((p.to_string_lossy().into_owned(), vec![]));
        }
        if let Some(l) = env::var_os("LOCALAPPDATA") {
            let bat = PathBuf::from(l).join("Roblox").join("mcp.bat");
            if bat.is_file() {
                return Some(("cmd".into(), vec!["/C".into(), bat.to_string_lossy().into_owned()]));
            }
        }
    }
    if cfg!(target_os = "macos") {
        for p in [
            "/Applications/RobloxStudio.app/Contents/MacOS/StudioMCP",
            "/Applications/Roblox Studio.app/Contents/MacOS/StudioMCP",
        ] {
            if Path::new(p).is_file() {
                return Some((p.into(), vec![]));
            }
        }
    }
    None
}
