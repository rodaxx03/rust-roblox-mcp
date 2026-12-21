//! MCP over stdio: newline-delimited JSON-RPC 2.0. Tool calls run on their
//! own threads, so a slow call never blocks the next one.

use crate::config::{OfficialMode, VERSION};
use crate::tools::{self, App};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

static OUT: Mutex<()> = Mutex::new(());

// The client's capabilities (from initialize) and our requests to it.
static CAPS: Mutex<Option<Value>> = Mutex::new(None);
static CAPS_CV: Condvar = Condvar::new();
static PENDING: Mutex<Option<HashMap<String, mpsc::Sender<Value>>>> = Mutex::new(None);
static NEXT: AtomicU64 = AtomicU64::new(1);

/// The client's capabilities, waiting up to `wait` for initialize.
pub fn client_caps(wait: Duration) -> Value {
    let deadline = Instant::now() + wait;
    let mut g = CAPS.lock().unwrap();
    while g.is_none() {
        let now = Instant::now();
        if now >= deadline {
            return json!({});
        }
        g = CAPS_CV.wait_timeout(g, deadline - now).unwrap().0;
    }
    g.clone().unwrap_or(json!({}))
}

/// Send a request to the MCP client (elicitation, sampling, roots) and wait for its answer.
pub fn request_client(method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
    let cap = method.split('/').next().unwrap_or("");
    if client_caps(Duration::ZERO).get(cap).is_none() {
        return Err(format!("the MCP client does not support {method}"));
    }
    let id = format!("rrm-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let (tx, rx) = mpsc::channel();
    PENDING.lock().unwrap().get_or_insert_with(HashMap::new).insert(id.clone(), tx);
    send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
    let r = rx.recv_timeout(timeout);
    if let Some(m) = PENDING.lock().unwrap().as_mut() {
        m.remove(&id);
    }
    let msg = r.map_err(|_| format!("the MCP client did not answer {method}"))?;
    match msg.get("error") {
        Some(e) => Err(e["message"].as_str().unwrap_or("client error").to_string()),
        None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
    }
}

const PROTOCOLS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "rust-roblox-mcp drives Roblox Studio through a local bridge plugin \
(one round trip per call, a few milliseconds) and also proxies every tool of Roblox's official Studio MCP.

- Use the fast tools first: tree and find to see what exists, get to read, set/create/delete/clone to \
change, script and grep for code, exec for anything else in Luau, logs for output, undo, selection. \
They need no studio_id; pass studio (Edit, Server, Client or a session id) only to target a playtest \
side or one of several open Studios.
- Every change is one undo step and is rolled back if it fails; exec too.
- batch runs many calls in one round trip and one undo step, all or nothing: use it for known sequences.
- Headless: place open/new works on a .rbxl/.rbxlx file without Studio; the same tools then edit the \
file (in microseconds) until place save, close or launch. exec, logs and screenshots need Studio.
- Values are compact JSON: Vector3 [x,y,z], Color3 \"#rrggbb\", CFrame {pos,rot}, UDim2 [xs,xo,ys,yo], \
enums by name, instances by dotted path.
- Screenshots, play/stop, simulated input, assets and the toolbox, AI generation (mesh, material, \
texture, avatar, animation, scene), places, skills, permissions and Open Cloud come from the official \
Studio MCP tools.";

pub fn send(v: &Value) {
    let s = v.to_string();
    let _g = OUT.lock().unwrap();
    let mut o = io::stdout().lock();
    let _ = o.write_all(s.as_bytes());
    let _ = o.write_all(b"\n");
    let _ = o.flush();
}

fn reply(id: Value, result: Value) {
    send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
}

fn error(id: Value, code: i64, message: &str) {
    send(&json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }));
}

pub fn notify_tools_changed() {
    send(&json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" }));
}

fn initialize(app: &App, msg: &Value) -> Value {
    *CAPS.lock().unwrap() = Some(msg["params"]["capabilities"].clone());
    CAPS_CV.notify_all();
    let asked = msg["params"]["protocolVersion"].as_str().unwrap_or("");
    let version = if PROTOCOLS.contains(&asked) { asked } else { "2025-06-18" };
    let mut text = INSTRUCTIONS.to_string();
    if let Some(o) = &app.official {
        if app.cfg.official == OfficialMode::Lazy {
            text.push_str(
                " Here they are reached through the official tool (official_tools shows their schemas).",
            );
        }
        if let Some(theirs) = o.instructions(Duration::from_millis(1500)) {
            text.push_str("\n\nOfficial Studio MCP instructions (for its tools):\n");
            text.push_str(&theirs);
        }
    }
    if app.cfg.read_only {
        text.push_str("\n\nThis server runs read-only: tools that change the place are refused.");
    }
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": true } },
        "serverInfo": { "name": "rust-roblox-mcp", "version": VERSION },
        "instructions": text,
    })
}

fn dispatch(app: &Arc<App>, msg: Value) {
    let Some(method) = msg.get("method").and_then(Value::as_str).map(String::from) else {
        // a response to one of our requests
        if let Some(id) = msg.get("id").and_then(Value::as_str) {
            if let Some(tx) = PENDING.lock().unwrap().as_mut().and_then(|m| m.remove(id)) {
                let _ = tx.send(msg);
            }
        }
        return;
    };
    let Some(id) = msg.get("id").cloned() else {
        return; // notification
    };
    match method.as_str() {
        "initialize" => reply(id, initialize(app, &msg)),
        "ping" => reply(id, json!({})),
        "tools/list" => reply(id, json!({ "tools": tools::list(app) })),
        "tools/call" => {
            let app = app.clone();
            thread::spawn(move || {
                let p = &msg["params"];
                let name = p["name"].as_str().unwrap_or("").to_string();
                let args = p.get("arguments").cloned().unwrap_or(Value::Null);
                let meta = p.get("_meta").cloned();
                let r = tools::call(&app, &name, args, meta);
                reply(id, r);
            });
        }
        "resources/list" => reply(id, json!({ "resources": [] })),
        "prompts/list" => reply(id, json!({ "prompts": [] })),
        _ => error(id, -32601, &format!("method not found: {method}")),
    }
}

pub fn run(app: Arc<App>) {
    let stdin = io::stdin();
    let mut r = stdin.lock();
    let mut line = String::new();
    loop {
        line.clear();
        match r.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(t) {
            Ok(Value::Array(items)) => {
                for m in items {
                    dispatch(&app, m);
                }
            }
            Ok(m) => dispatch(&app, m),
            Err(e) => error(Value::Null, -32700, &format!("parse error: {e}")),
        }
    }
}
