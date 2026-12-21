//! install / uninstall / doctor / bench.

use crate::bridge::{http_post, Bridge};
use crate::config::{Config, DEFAULT_PORT, VERSION};
use crate::official;
use serde_json::{json, Value};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// println! that does not panic when stdout is a closed pipe (`| head`).
macro_rules! say {
    () => {{ use std::io::Write; let _ = writeln!(std::io::stdout()); }};
    ($($t:tt)*) => {{ use std::io::Write; let _ = writeln!(std::io::stdout(), $($t)*); }};
}

pub const PLUGIN: &str = include_str!("../plugin/RustRobloxMCP.lua");
const LOADER_VERSION: &str = "2";
const PLUGIN_FILE: &str = "RustRobloxMCP.lua";

pub fn plugin_source(port: u16, token: &str) -> String {
    PLUGIN
        .replacen(&format!("local PORT = {DEFAULT_PORT}"), &format!("local PORT = {port}"), 1)
        .replacen("local TOKEN = \"\"", &format!("local TOKEN = \"{token}\""), 1)
}

fn installed_token(p: &PathBuf) -> Option<String> {
    let s = fs::read_to_string(p).ok()?;
    let line = s.lines().find(|l| l.starts_with("local TOKEN = "))?;
    Some(line.trim_start_matches("local TOKEN = ").trim_matches('"').to_string())
}

pub fn plugin_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        return env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("Roblox").join("Plugins"));
    }
    if cfg!(target_os = "macos") {
        return env::var_os("HOME").map(|h| PathBuf::from(h).join("Documents").join("Roblox").join("Plugins"));
    }
    None
}

fn installed_version(p: &PathBuf) -> Option<String> {
    let s = fs::read_to_string(p).ok()?;
    let line = s.lines().find(|l| l.starts_with("local LOADER = "))?;
    Some(line.trim_start_matches("local LOADER = ").trim_matches('"').to_string())
}

fn exe() -> String {
    env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "rust-roblox-mcp".into())
}

pub fn install(cfg: &Config) -> i32 {
    let Some(dir) = plugin_dir() else {
        eprintln!("No Roblox Studio plugin folder on this OS. Save the output of `rust-roblox-mcp plugin` as a plugin from Studio.");
        return 1;
    };
    if let Err(e) = fs::create_dir_all(&dir) {
        eprintln!("cannot create {}: {e}", dir.display());
        return 1;
    }
    let path = dir.join(PLUGIN_FILE);
    if let Err(e) = fs::write(&path, plugin_source(cfg.port, &crate::auth::token())) {
        eprintln!("cannot write {}: {e}", path.display());
        return 1;
    }
    say!("[ok] Studio plugin (loader): {}", path.display());
    let exe = match install_binary() {
        Ok(p) => {
            say!("[ok] binary: {}", p.display());
            p.to_string_lossy().into_owned()
        }
        Err(e) => {
            say!("[--] binary not copied ({e}); using {}", exe());
            exe()
        }
    };
    if cfg.no_register {
        say!("[--] not registered (--no-register). Add it with:");
        say!("     claude mcp add --scope user roblox -- \"{exe}\"");
    } else {
        match register_claude(&exe) {
            Ok(msg) => say!("[ok] {msg}"),
            Err(e) => {
                say!("[--] {e}. Add it yourself with:");
                say!("     claude mcp add --scope user roblox -- \"{exe}\"");
                say!("     or {{\"mcpServers\": {{\"roblox\": {{\"command\": {}}}}}}}", json!(exe));
            }
        }
    }
    say!();
    say!("Restart Roblox Studio once so it loads the plugin; later updates of this server reach Studio without a restart.");
    say!("It proxies the official Studio MCP too, so it can replace the roblox-studio entry.");
    0
}

/// Copy this executable to a stable folder, so the registration survives the
/// download location going away.
fn install_binary() -> Result<PathBuf, String> {
    let me = env::current_exe().map_err(|e| e.to_string())?;
    let dir = crate::auth::data_dir().join("bin");
    let name = me.file_name().ok_or("no file name")?.to_owned();
    let dest = dir.join(name);
    if fs::canonicalize(&me).ok() == fs::canonicalize(&dest).ok() {
        return Ok(dest);
    }
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    fs::copy(&me, &dest).map_err(|e| format!("{}: {e} (is an MCP client still running it?)", dest.display()))?;
    Ok(dest)
}

/// `claude mcp add --scope user roblox -- <exe>`, when Claude Code is installed.
fn register_claude(exe: &str) -> Result<String, String> {
    let claude = if cfg!(windows) { "claude.cmd" } else { "claude" };
    let run = |args: &[&str]| {
        let mut c = std::process::Command::new(claude);
        c.args(args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        c.output()
    };
    let list = run(&["mcp", "get", "roblox"]).or_else(|_| Err("Claude Code (claude) is not on PATH".to_string()))?;
    let existing = String::from_utf8_lossy(&list.stdout).to_string();
    if list.status.success() {
        if existing.contains(exe) {
            return Ok("already registered with Claude Code as 'roblox'".into());
        }
        return Err("Claude Code already has a server called 'roblox' pointing elsewhere; left it unchanged".into());
    }
    let out = run(&["mcp", "add", "--scope", "user", "roblox", "--", exe]).map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok("registered with Claude Code as 'roblox' (user scope)".into())
    } else {
        Err(format!("claude mcp add failed: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

pub fn uninstall() -> i32 {
    let Some(dir) = plugin_dir() else { return 1 };
    let path = dir.join(PLUGIN_FILE);
    match fs::remove_file(&path) {
        Ok(()) => {
            say!("Removed {}", path.display());
            0
        }
        Err(e) => {
            eprintln!("{}: {e}", path.display());
            1
        }
    }
}

pub fn doctor(cfg: &Config) -> i32 {
    let mut ok = true;
    say!("rust-roblox-mcp {VERSION}");
    match plugin_dir().map(|d| d.join(PLUGIN_FILE)) {
        Some(p) if p.is_file() => {
            let v = installed_version(&p).unwrap_or_else(|| "?".into());
            let note = if v == LOADER_VERSION { "" } else { "  <- old loader, run `rust-roblox-mcp install`" };
            say!("[ok] plugin loader {v} at {}{note} (core {} is served by the server)", p.display(), crate::bridge::core_hash());
            if installed_token(&p).as_deref() != Some(crate::auth::token().as_str()) {
                ok = false;
                say!("[!!] the plugin's token does not match {}; run `rust-roblox-mcp install` and restart Studio", crate::auth::token_path().display());
            }
        }
        Some(p) => {
            ok = false;
            say!("[--] plugin not installed ({}); run `rust-roblox-mcp install`", p.display());
        }
        None => say!("[--] no plugin folder on this OS"),
    }
    let bridge = Bridge::new(cfg.port);
    if bridge.try_own() {
        say!("[ok] port {} is free; waiting 3s for Studio to connect...", cfg.port);
        std::thread::sleep(Duration::from_secs(3));
    } else {
        match http_post(cfg.port, &crate::auth::token(), "/status", "{}", Duration::from_secs(3)) {
            Ok(_) => say!("[ok] port {}: another rust-roblox-mcp is running (this one would relay)", cfg.port),
            Err(e) => {
                ok = false;
                say!("[!!] port {} is used by something else ({e}); pick another with --port", cfg.port);
            }
        }
    }
    let sessions = bridge.sessions();
    match sessions.as_array() {
        Some(a) if !a.is_empty() => {
            for s in a {
                say!("[ok] Studio connected: {} {} ({})", s["place"], s["dm"], s["id"]);
            }
        }
        _ => {
            ok = false;
            say!("[--] no Studio connected (is Studio open with the plugin, and the Rust MCP button on?)");
        }
    }
    match official::find_cmd(cfg) {
        Some((p, a)) => say!("[ok] official Studio MCP: {p} {}", a.join(" ")),
        None => say!("[--] official Studio MCP not found (official tools unavailable; set --official-cmd)"),
    }
    let n = official::cache_len();
    if n > 0 {
        say!("[ok] official tool list cached: {n} tools");
    }
    if ok { 0 } else { 1 }
}

pub fn bench(cfg: &Config) -> i32 {
    let n: usize = cfg.rest.first().and_then(|s| s.parse().ok()).unwrap_or(100);
    let bridge = Bridge::connect(cfg.port);
    let t = Duration::from_secs(20);
    eprintln!("waiting for Studio...");
    let start = Instant::now();
    loop {
        match bridge.call(None, "ping", json!({}), t) {
            Ok(_) => break,
            Err(e) if start.elapsed() > Duration::from_secs(20) => {
                eprintln!("{e}");
                return 1;
            }
            Err(_) => {}
        }
    }
    let t0 = Instant::now();
    for _ in 0..n {
        if let Err(e) = bridge.call(None, "ping", json!({}), t) {
            eprintln!("{e}");
            return 1;
        }
    }
    let single = t0.elapsed();
    let ops: Vec<Value> = (0..n).map(|_| json!({ "op": "ping", "args": {} })).collect();
    let t1 = Instant::now();
    if let Err(e) = bridge.call(None, "batch", json!({ "ops": ops, "atomic": false }), t) {
        eprintln!("{e}");
        return 1;
    }
    let batched = t1.elapsed();
    let t2 = Instant::now();
    let tree = bridge.call(None, "tree", json!({ "path": "game", "depth": 2 }), t);
    let tree_t = t2.elapsed();
    say!("{n} round trips: {:.1} ms total, {:.2} ms each", ms(single), ms(single) / n as f64);
    say!("{n} ops in one batch: {:.1} ms", ms(batched));
    say!("tree game depth 2: {:.1} ms{}", ms(tree_t), if tree.is_ok() { "" } else { " (failed)" });
    0
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn wait_session(bridge: &Bridge, secs: u64) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(secs) {
        if bridge.call(None, "ping", json!({}), Duration::from_secs(5)).is_ok() {
            return true;
        }
    }
    false
}

pub fn selftest(cfg: &Config) -> i32 {
    let mut fails = 0;
    let mut line = |ok: bool, what: &str, note: String| {
        if !ok {
            fails += 1;
        }
        say!("[{}] {what}{}", if ok { "ok" } else { "!!" }, if note.is_empty() { String::new() } else { format!(": {note}") });
    };
    say!("rust-roblox-mcp {VERSION} selftest (core {})", crate::bridge::core_hash());
    let bridge = Bridge::connect(cfg.port);
    line(true, "bridge", format!("port {} ({})", bridge.port, if bridge.is_owner() { "owner" } else { "relay" }));
    eprintln!("waiting up to 20s for Studio...");
    if wait_session(&bridge, 20) {
        match bridge.call(None, "selftest", json!({}), Duration::from_secs(30)) {
            Ok(r) => {
                line(true, "Studio reaches the bridge", format!("{} ({}, Studio {})", r["base"].as_str().unwrap_or("?"), r["dm"].as_str().unwrap_or("?"), r["studio"].as_str().unwrap_or("?")));
                line(r["loader"].as_str() == Some(LOADER_VERSION), "plugin loader", format!("version {}", r["loader"]));
                line(r["loadstring"] == true || r["moduleFallback"] == true, "running Luau (exec)",
                    format!("loadstring {}, ModuleScript fallback {}", r["loadstring"], r["moduleFallback"]));
                line(r["changeHistory"] == true, "undo recordings (ChangeHistoryService)", String::new());
                line(r["scriptSource"] == true, "script editing (ScriptEditorService)", String::new());
                line(r["reflection"] == true, "ReflectionService (get props \"*\", update-reflection)", String::new());
                line(r["insertService"] == true, "InsertService (insert)", String::new());
                line(r["studioTestService"] == true, "StudioTestService (play)", String::new());
            }
            Err(e) => line(false, "plugin selftest", e),
        }
    } else {
        line(false, "Studio", "none connected; open Studio with the plugin installed (rust-roblox-mcp install)".into());
    }
    match official::find_cmd(cfg) {
        Some((p, _)) => {
            let o = official::Official::new(cfg, Box::new(|| {}));
            match o.call_tool("get_studio_state", json!({})) {
                Ok(r) if r["isError"].as_bool() != Some(true) => line(true, "official Studio MCP", format!("{} ({} tools)", p, o.tool_names().len())),
                Ok(r) => line(true, "official Studio MCP starts", format!("{} tools; get_studio_state: {}", o.tool_names().len(), r["content"][0]["text"].as_str().unwrap_or("").chars().take(80).collect::<String>())),
                Err(e) => line(false, "official Studio MCP", e),
            }
        }
        None => line(false, "official Studio MCP", "not found; set --official-cmd".into()),
    }
    #[cfg(feature = "headless")]
    {
        let h = crate::headless::Headless::default();
        let p = crate::runners::temp_dir().join("selftest.rbxl");
        let r = h
            .new_place(&p, true)
            .and_then(|_| h.call("create", &json!({ "class": "Part", "name": "T" })))
            .and_then(|_| h.save(None, true))
            .and_then(|_| h.close(true))
            .and_then(|_| h.open(&p, false))
            .and_then(|_| h.call("get", &json!({ "path": "Workspace.T" })));
        line(r.is_ok(), "headless place files", r.err().unwrap_or_default());
        let db = if crate::reflect::local_db_path().is_file() { "updated from Studio" } else { "bundled" };
        line(true, "headless class data", db.into());
    }
    if fails == 0 { 0 } else { 1 }
}

pub fn update_reflection(cfg: &Config) -> i32 {
    #[cfg(not(feature = "headless"))]
    {
        let _ = cfg;
        eprintln!("this build has no headless support");
        1
    }
    #[cfg(feature = "headless")]
    {
        let bridge = Bridge::connect(cfg.port);
        eprintln!("waiting up to 20s for Studio...");
        if !wait_session(&bridge, 20) {
            eprintln!("no Studio connected");
            return 1;
        }
        let dump = match bridge.call(Some("Edit"), "reflection_dump", json!({}), Duration::from_secs(180)) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("reading Studio's classes failed: {e}");
                return 1;
            }
        };
        match crate::reflect::merge_and_save(&dump) {
            Ok(m) => {
                say!(
                    "Studio {}: added {} classes, {} properties, {} enums, {} enum items to the bundled data.",
                    m.studio, m.classes, m.properties, m.enums, m.enum_items
                );
                say!("Saved to {} (used by rust-roblox-mcp only; restart MCP clients to load it).", crate::reflect::local_db_path().display());
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        }
    }
}
