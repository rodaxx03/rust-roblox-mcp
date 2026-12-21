//! Local bridge to the Studio plugin.
//!
//! The plugin long-polls `POST /poll` on 127.0.0.1. Each poll carries the
//! results of the commands it just ran and is answered as soon as a new command
//! is queued, so a tool call costs one local HTTP round trip.
//!
//! Only one process can own the port. A second rust-roblox-mcp (another MCP
//! client) becomes a relay: it forwards calls to the owner through `POST /call`,
//! and takes the port over if the owner goes away.

use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

const POLL_HOLD: Duration = Duration::from_secs(15);

/// The bridge code the loader plugin runs, served from here so a new server
/// updates Studio without a restart.
pub const CORE: &str = include_str!("../plugin/core.lua");

pub fn core_hash() -> &'static str {
    static H: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    H.get_or_init(|| {
        // FNV-1a over the core and the version
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in CORE.bytes().chain(crate::config::VERSION.bytes()) {
            h ^= b as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
        format!("{:08x}", h as u32)
    })
}

/// Called before a command is queued for Studio (relayed ones too): thaws a
/// frozen background Studio so it can answer.
pub static WAKE: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();

/// Ports tried in order: the configured one, then the next two.
pub const PORT_SPAN: u16 = 3;
const ALIVE: Duration = Duration::from_secs(30);
const WAIT_FOR_PLUGIN: Duration = Duration::from_millis(5000);

pub const NO_PLUGIN: &str = "No Roblox Studio is connected to the rust-roblox-mcp bridge. \
Open Studio with the plugin installed (`rust-roblox-mcp install`, then restart Studio) and allow \
it to reach localhost if Studio asks. The official Studio MCP tools still work without it.";

struct Session {
    info: Value,
    last: Instant,
    polling: bool,
    queue: VecDeque<Value>,
}

impl Session {
    fn alive(&self) -> bool {
        self.polling || self.last.elapsed() < ALIVE
    }
    fn dm(&self) -> &str {
        self.info.get("dm").and_then(Value::as_str).unwrap_or("Edit")
    }
    fn place(&self) -> &str {
        self.info.get("place").and_then(Value::as_str).unwrap_or("")
    }
}

type Reply = Result<Value, String>;

#[derive(Default)]
struct State {
    sessions: HashMap<String, Session>,
    pending: HashMap<u64, mpsc::Sender<Reply>>,
}

pub struct Bridge {
    me: Weak<Bridge>,
    pub port: u16,
    token: String,
    st: Mutex<State>,
    cv: Condvar,
    next: AtomicU64,
    owner: AtomicBool,
    own_lock: Mutex<()>,
    /// commands handed to Studio and not answered yet
    inflight: std::sync::atomic::AtomicUsize,
}

impl Bridge {
    /// Own the first free port of the span, or relay to a rust-roblox-mcp
    /// that holds one; ports held by other programs are skipped.
    pub fn connect(base: u16) -> Arc<Bridge> {
        let token = crate::auth::token();
        for p in base..base.saturating_add(PORT_SPAN) {
            let b = Bridge::new(p);
            if b.try_own() {
                return b;
            }
            if http_post(p, &token, "/status", "{}", Duration::from_secs(2))
                .map(|t| t.contains("rust-roblox-mcp"))
                .unwrap_or(false)
            {
                return b; // relay
            }
        }
        Bridge::new(base)
    }

    pub fn new(port: u16) -> Arc<Bridge> {
        let token = crate::auth::token();
        Arc::new_cyclic(|w| Bridge {
            me: w.clone(),
            port,
            token,
            st: Mutex::new(State::default()),
            cv: Condvar::new(),
            next: AtomicU64::new(1),
            owner: AtomicBool::new(false),
            own_lock: Mutex::new(()),
            inflight: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    pub fn is_owner(&self) -> bool {
        self.owner.load(Ordering::Acquire)
    }

    /// Bind the port if nobody else has it. Returns whether this process owns it.
    pub fn try_own(&self) -> bool {
        if self.is_owner() {
            return true;
        }
        let _g = self.own_lock.lock().unwrap();
        if self.is_owner() {
            return true;
        }
        match tiny_http::Server::http(("127.0.0.1", self.port)) {
            Ok(server) => {
                let me = self.me.upgrade().expect("bridge alive");
                thread::Builder::new()
                    .name("bridge-http".into())
                    .spawn(move || {
                        for rq in server.incoming_requests() {
                            let b = me.clone();
                            thread::spawn(move || handle(&b, rq));
                        }
                    })
                    .expect("spawn bridge thread");
                self.owner.store(true, Ordering::Release);
                true
            }
            Err(_) => false,
        }
    }

    // ---- plugin side ------------------------------------------------------

    fn poll(&self, body: &Value) -> Value {
        let sid = match body.get("session").and_then(Value::as_str) {
            Some(s) => s.to_string(),
            None => return json!({ "error": "missing session" }),
        };
        // wait=false: the plugin's worker delivering results; answer at once
        let wait = body.get("wait").and_then(Value::as_bool).unwrap_or(true);
        let mut st = self.st.lock().unwrap();
        {
            let s = st.sessions.entry(sid.clone()).or_insert_with(|| Session {
                info: Value::Null,
                last: Instant::now(),
                polling: true,
                queue: VecDeque::new(),
            });
            if let Some(info) = body.get("info") {
                s.info = info.clone();
            }
            s.last = Instant::now();
            if wait {
                s.polling = true;
            }
        }
        if let Some(rs) = body.get("results").and_then(Value::as_array) {
            for r in rs {
                let Some(id) = r.get("id").and_then(Value::as_u64) else { continue };
                if let Some(tx) = st.pending.remove(&id) {
                    let res = if r.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                        Ok(r.get("value").cloned().unwrap_or(Value::Null))
                    } else {
                        Err(r.get("error").and_then(Value::as_str).unwrap_or("plugin error").to_string())
                    };
                    let _ = tx.send(res);
                }
            }
        }
        st.sessions
            .retain(|_, s| s.polling || s.last.elapsed() < Duration::from_secs(120));
        self.cv.notify_all();
        if !wait {
            let cmds: Vec<Value> = st.sessions.get_mut(&sid).map(|s| s.queue.drain(..).collect()).unwrap_or_default();
            return json!({ "commands": cmds, "core": core_hash() });
        }
        let deadline = Instant::now() + POLL_HOLD;
        loop {
            let Some(s) = st.sessions.get_mut(&sid) else {
                return json!({ "commands": [], "core": core_hash() });
            };
            if !s.queue.is_empty() {
                let cmds: Vec<Value> = s.queue.drain(..).collect();
                s.polling = false;
                s.last = Instant::now();
                return json!({ "commands": cmds, "core": core_hash() });
            }
            let now = Instant::now();
            if now >= deadline {
                s.polling = false;
                s.last = now;
                return json!({ "commands": [], "core": core_hash() });
            }
            st = self.cv.wait_timeout(st, deadline - now).unwrap().0;
        }
    }

    // ---- tool side --------------------------------------------------------

    fn pick(st: &State, target: Option<&str>) -> Result<String, String> {
        let mut alive: Vec<(&String, &Session)> =
            st.sessions.iter().filter(|(_, s)| s.alive()).collect();
        if alive.is_empty() {
            return Err(NO_PLUGIN.into());
        }
        // Most recent first; Edit before play datamodels.
        alive.sort_by(|a, b| {
            (a.1.dm() != "Edit")
                .cmp(&(b.1.dm() != "Edit"))
                .then(b.1.last.cmp(&a.1.last))
        });
        let target = target.map(str::trim).filter(|t| !t.is_empty());
        let Some(t) = target else {
            return Ok(alive[0].0.clone());
        };
        let tl = t.to_lowercase();
        for (id, s) in &alive {
            if id.as_str() == t
                || id.starts_with(t)
                || s.dm().eq_ignore_ascii_case(t)
                || s.place().to_lowercase() == tl
            {
                return Ok((*id).clone());
            }
        }
        let list: Vec<String> = alive
            .iter()
            .map(|(id, s)| format!("{id} ({} {})", s.place(), s.dm()))
            .collect();
        Err(format!("no Studio session matches '{t}'. Connected: {}", list.join(", ")))
    }

    pub fn inflight(&self) -> usize {
        self.inflight.load(Ordering::Acquire)
    }

    pub fn call_local(&self, target: Option<&str>, op: &str, args: Value, timeout: Duration) -> Reply {
        self.inflight.fetch_add(1, Ordering::AcqRel);
        let r = self.call_local_inner(target, op, args, timeout);
        self.inflight.fetch_sub(1, Ordering::AcqRel);
        if let Some(w) = WAKE.get() {
            w(); // the idle time starts now, not when the command was queued
        }
        r
    }

    fn call_local_inner(&self, target: Option<&str>, op: &str, args: Value, timeout: Duration) -> Reply {
        if let Some(w) = WAKE.get() {
            w();
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        let sid = {
            let mut st = self.st.lock().unwrap();
            let until = Instant::now() + WAIT_FOR_PLUGIN;
            let sid = loop {
                match Self::pick(&st, target) {
                    Ok(s) => break s,
                    Err(e) => {
                        let now = Instant::now();
                        if now >= until {
                            return Err(e);
                        }
                        st = self.cv.wait_timeout(st, until - now).unwrap().0;
                    }
                }
            };
            st.pending.insert(id, tx);
            st.sessions
                .get_mut(&sid)
                .expect("picked session")
                .queue
                .push_back(json!({ "id": id, "op": op, "args": args }));
            sid
        };
        self.cv.notify_all();
        match rx.recv_timeout(timeout) {
            Ok(r) => r,
            Err(_) => {
                // Ask the plugin to stop it: a queued op is dropped, a running one
                // is cancelled at its next yield and its recording rolled back.
                let mut st = self.st.lock().unwrap();
                st.pending.remove(&id);
                if let Some(s) = st.sessions.get_mut(&sid) {
                    let cid = self.next.fetch_add(1, Ordering::Relaxed);
                    s.queue.push_back(json!({ "id": cid, "op": "cancel", "args": { "id": id } }));
                }
                drop(st);
                self.cv.notify_all();
                Err(format!(
                    "timed out after {}s waiting for Studio (op '{op}'); asked Studio to cancel it. Code that never yields cannot be stopped and runs to the end.",
                    timeout.as_secs()
                ))
            }
        }
    }

    /// Run `op` in a Studio session, locally or through the owning process.
    pub fn call(&self, target: Option<&str>, op: &str, args: Value, timeout: Duration) -> Reply {
        if self.is_owner() {
            return self.call_local(target, op, args, timeout);
        }
        let body = json!({
            "op": op, "args": args.clone(), "studio": target,
            "timeout_ms": timeout.as_millis() as u64,
        });
        match http_post(self.port, &self.token, "/call", &body.to_string(), timeout + Duration::from_secs(5)) {
            Ok(text) => {
                let v: Value = serde_json::from_str(&text).map_err(|e| format!("bad relay reply: {e}"))?;
                if v.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                    Ok(v.get("value").cloned().unwrap_or(Value::Null))
                } else {
                    Err(v.get("error").and_then(Value::as_str).unwrap_or("relay error").to_string())
                }
            }
            Err(e) => {
                if self.try_own() {
                    self.call_local(target, op, args, timeout)
                } else {
                    Err(format!("port {} is held by another program that is not rust-roblox-mcp ({e})", self.port))
                }
            }
        }
    }

    /// Drop the sessions of a place whose Studio this server just closed.
    pub fn forget_place(&self, place: &str) {
        let mut st = self.st.lock().unwrap();
        st.sessions.retain(|_, s| s.place() != place);
    }

    pub fn sessions(&self) -> Value {
        if !self.is_owner() && !self.try_own() {
            return http_post(self.port, &self.token, "/status", "{}", Duration::from_secs(3))
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                .and_then(|v| v.get("sessions").cloned())
                .unwrap_or_else(|| json!([]));
        }
        let st = self.st.lock().unwrap();
        let mut out: Vec<Value> = st
            .sessions
            .iter()
            .filter(|(_, s)| s.alive())
            .map(|(id, s)| {
                json!({
                    "id": id, "dm": s.dm(), "place": s.place(),
                    "placeId": s.info.get("placeId"), "plugin": s.info.get("version"),
                    "loader": s.info.get("loader"), "core": s.info.get("core"),
                    "busy": !s.polling,
                })
            })
            .collect();
        out.sort_by(|a, b| a["dm"].as_str().cmp(&b["dm"].as_str()));
        Value::Array(out)
    }
}

fn header(rq: &tiny_http::Request, name: &str) -> Option<String> {
    rq.headers()
        .iter()
        .find(|h| h.field.to_string().eq_ignore_ascii_case(name))
        .map(|h| h.value.to_string())
}

fn handle(b: &Bridge, mut rq: tiny_http::Request) {
    // Only local, non-browser clients: a browser page can neither send the
    // custom header without a preflight we never answer, nor hide its Origin.
    let host_ok = header(&rq, "Host")
        .map(|h| {
            let h = h.to_ascii_lowercase();
            h.starts_with("127.0.0.1") || h.starts_with("localhost") || h.starts_with("[::1]")
        })
        .unwrap_or(false);
    if !host_ok || header(&rq, "Origin").is_some() || header(&rq, "X-Roblox-MCP").is_none() {
        let _ = rq.respond(tiny_http::Response::from_string("forbidden").with_status_code(403));
        return;
    }
    if !ct_eq(header(&rq, "X-Roblox-MCP-Token").unwrap_or_default().as_bytes(), b.token.as_bytes()) {
        let _ = rq.respond(
            tiny_http::Response::from_string("bad token: run `rust-roblox-mcp install` and restart Studio").with_status_code(403),
        );
        return;
    }
    let mut body = String::new();
    let _ = rq.as_reader().read_to_string(&mut body);
    let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let out = match rq.url() {
        "/poll" => b.poll(&v),
        "/call" => {
            let op = v.get("op").and_then(Value::as_str).unwrap_or("");
            let target = v.get("studio").and_then(Value::as_str);
            let t = v.get("timeout_ms").and_then(Value::as_u64).unwrap_or(30_000);
            let args = v.get("args").cloned().unwrap_or(json!({}));
            match b.call_local(target, op, args, Duration::from_millis(t)) {
                Ok(val) => json!({ "ok": true, "value": val }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "/core" => json!({ "hash": core_hash(), "version": crate::config::VERSION, "source": CORE }),
        "/status" => json!({
            "server": "rust-roblox-mcp", "version": crate::config::VERSION,
            "sessions": b.sessions(),
        }),
        _ => {
            let _ = rq.respond(tiny_http::Response::from_string("not found").with_status_code(404));
            return;
        }
    };
    let ct = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
    let _ = rq.respond(tiny_http::Response::from_string(out.to_string()).with_header(ct));
}

/// Constant-time comparison, so the token cannot be guessed byte by byte.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Minimal HTTP/1.1 POST for relaying to another rust-roblox-mcp.
pub fn http_post(port: u16, token: &str, path: &str, body: &str, timeout: Duration) -> io::Result<String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(500))?;
    s.set_read_timeout(Some(timeout))?;
    s.set_nodelay(true)?;
    write!(
        s,
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Roblox-MCP: relay\r\nX-Roblox-MCP-Token: {token}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    s.write_all(body.as_bytes())?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    let (head, rest) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| io::Error::other("bad HTTP reply"))?;
    let status_ok = head.lines().next().map(|l| l.contains(" 200")).unwrap_or(false);
    if !status_ok {
        return Err(io::Error::other(head.lines().next().unwrap_or("").to_string()));
    }
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        return Ok(dechunk(rest));
    }
    Ok(rest.to_string())
}

fn dechunk(mut s: &str) -> String {
    let mut out = String::new();
    while let Some((size, rest)) = s.split_once("\r\n") {
        let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
        if n == 0 || rest.len() < n {
            break;
        }
        out.push_str(&rest[..n]);
        s = rest[n..].trim_start_matches("\r\n");
    }
    out
}
