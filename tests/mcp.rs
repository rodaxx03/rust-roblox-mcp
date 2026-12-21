//! Drives the real binary over stdio, headless, without Studio.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Server {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    id: u64,
}

impl Server {
    fn start(port: u16, extra: &[&str]) -> Server {
        let mut child = Command::new(env!("CARGO_BIN_EXE_rust-roblox-mcp"))
            .args(["--official", "off", "--background-studio", "off", "--port", &port.to_string()])
            .args(extra)
            .env("RRMCP_TOKEN", "test-token-0123456789abcdef")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut s = Server { child, stdin, out, id: 0 };
        let init = s.rpc("initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }));
        assert_eq!(init["result"]["serverInfo"]["name"], "rust-roblox-mcp");
        s
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let msg = json!({ "jsonrpc": "2.0", "id": self.id, "method": method, "params": params });
        writeln!(self.stdin, "{msg}").unwrap();
        loop {
            let mut line = String::new();
            assert!(self.out.read_line(&mut line).unwrap() > 0, "server closed");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == json!(self.id) {
                return v;
            }
        }
    }

    fn call(&mut self, name: &str, args: Value) -> (bool, String) {
        let r = self.rpc("tools/call", json!({ "name": name, "arguments": args }));
        let res = &r["result"];
        (res["isError"].as_bool().unwrap_or(false), res["content"][0]["text"].as_str().unwrap_or("").to_string())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn tmp(name: &str) -> String {
    let d = std::env::temp_dir().join(format!("rrmcp-it-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name).to_string_lossy().replace('\\', "/")
}

#[test]
fn headless_session_over_mcp() {
    let mut s = Server::start(free_port(), &[]);
    let tools = s.rpc("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    for n in ["tree", "get", "set", "create", "script", "batch", "place"] {
        assert!(names.contains(&n), "{n} missing");
    }
    let path = tmp("it.rbxlx");
    let (err, _) = s.call("place", json!({ "action": "new", "path": path, "force": true }));
    assert!(!err);
    let (err, t) = s.call("create", json!({ "class": "Part", "name": "P", "props": { "Position": [1, 2, 3] } }));
    assert!(!err, "{t}");
    let (_, t) = s.call("get", json!({ "path": "Workspace.P", "props": ["Position"] }));
    assert!(t.contains("[1,2,3]"), "{t}");
    let (err, t) = s.call("exec", json!({ "code": "return 1" }));
    assert!(err && t.contains("Studio"), "{t}");
    let (err, _) = s.call("place", json!({ "action": "save" }));
    assert!(!err);
    assert!(std::fs::read_to_string(&path).unwrap().contains("<roblox"));
}

#[test]
fn read_only_refuses_changes() {
    let mut s = Server::start(free_port(), &["--read-only"]);
    let tools = s.rpc("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(!names.contains(&"set") && !names.contains(&"exec"));
    let (err, _) = s.call("place", json!({ "action": "new", "path": tmp("ro.rbxl"), "force": true }));
    assert!(err);
}

#[test]
fn bridge_rejects_missing_token_and_browsers() {
    let port = free_port();
    let _s = Server::start(port, &[]);
    let post = |headers: &str| -> String {
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(c, "POST /status HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{headers}Content-Length: 2\r\nConnection: close\r\n\r\n{{}}").unwrap();
        let mut b = String::new();
        c.read_to_string(&mut b).unwrap();
        b.lines().next().unwrap_or("").to_string()
    };
    assert!(post("X-Roblox-MCP: x\r\n").contains("403"), "no token");
    assert!(post("X-Roblox-MCP: x\r\nX-Roblox-MCP-Token: wrong\r\n").contains("403"), "wrong token");
    assert!(post("X-Roblox-MCP: x\r\nX-Roblox-MCP-Token: test-token-0123456789abcdef\r\nOrigin: http://evil\r\n").contains("403"), "browser");
    assert!(post("X-Roblox-MCP: x\r\nX-Roblox-MCP-Token: test-token-0123456789abcdef\r\n").contains("200"), "valid");
}

#[test]
fn publish_needs_a_key_and_run_needs_a_file() {
    let mut s = Server::start(free_port(), &[]);
    let (err, t) = s.call("run", json!({ "code": "return 1" }));
    assert!(err && t.contains("headless"), "{t}");
    let (err, _) = s.call("place", json!({ "action": "new", "path": tmp("pub.rbxl"), "force": true }));
    assert!(!err);
    let (err, t) = s.call("place", json!({ "action": "publish", "universeId": 1, "placeId": 2 }));
    assert!(err && t.contains("API key"), "{t}");
    let (err, t) = s.call("exec", json!({ "code": "while true do end", "interruptible": true }));
    assert!(err && t.contains("Studio"), "headless exec still refuses: {t}");
}

#[test]
fn toolbox_search_without_studio() {
    // needs the network; skipped when the Toolbox API cannot be reached
    let mut s = Server::start(free_port(), &[]);
    let (err, t) = s.call("toolbox", json!({ "query": "pine tree", "limit": 3, "freeOnly": true }));
    if err && (t.contains("curl") || t.contains("answered")) {
        eprintln!("toolbox API unreachable, skipped: {t}");
        return;
    }
    assert!(!err, "{t}");
    let v: Value = serde_json::from_str(&t).unwrap();
    assert!(v["results"].as_array().is_some_and(|a| !a.is_empty() && a.iter().all(|r| r["free"] == true && r["id"].is_u64())), "{t}");
    let (err, t) = s.call("toolbox", json!({ "query": "x", "category": "Banana" }));
    assert!(err && t.contains("category"), "{t}");
}
