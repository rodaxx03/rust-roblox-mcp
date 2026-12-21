//! Tool definitions and dispatch.

use crate::bridge::Bridge;
use crate::config::{Config, OfficialMode, VERSION};
use crate::headless::Headless;
use crate::official::Official;
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::time::Duration;

pub struct App {
    pub cfg: Config,
    pub bridge: Arc<Bridge>,
    pub official: Option<Arc<Official>>,
    pub headless: Arc<Headless>,
    pub bg: Arc<crate::studio::Background>,
}

/// Fast tools served by the bridge plugin (plus `status`).
const OWN: &[&str] = &[
    "status", "tree", "find", "get", "set", "create", "delete", "clone", "script", "grep", "exec",
    "logs", "undo", "selection", "batch", "place", "insert", "play", "run", "toolbox", "studio",
];
const MUTATING_TOOLS: &[&str] = &["set", "create", "delete", "clone", "exec", "undo", "insert", "play", "run"];

/// Official tools that only read. Everything else is refused under --read-only.
const OFFICIAL_READ_ONLY: &[&str] = &[
    "list_roblox_studios", "get_studio_state", "search_game_tree", "inspect_instance",
    "script_read", "script_grep", "script_search", "get_console_output", "screen_capture",
    "capture_plugin_gui", "list_plugin_guis", "list_plugin_actions", "list_place",
    "search_asset", "get_permissions", "get_best_practices", "list_roblox_skills",
    "get_roblox_skill", "http_get", "wait_job_finished",
];

const MAX_BATCH: usize = 500;

const VALUES: &str = "Values: Vector3 [x,y,z]; Color3 \"#rrggbb\" (or [r,g,b] 0-1 or 0-255); \
CFrame {pos:[x,y,z],rot:[x,y,z] degrees} or {pos,lookAt}; UDim2 [xs,xo,ys,yo]; Enum, BrickColor and \
Font by name; Instance as a path. Paths use dots from game: Workspace.Map.Door (escape dots in names \
as \\. or use [\"a.b\"]).";

fn studio_schema() -> Value {
    json!({ "type": "string",
            "description": "Target: file for the place file open headless; a session id from status, or Edit|Server|Client during a playtest. Default: the headless file when one is open, else Studio's Edit datamodel." })
}

fn tool(name: &str, desc: &str, props: Value, required: &[&str], read_only: bool) -> Value {
    let mut p = props;
    p["studio"] = studio_schema();
    json!({
        "name": name,
        "description": desc,
        "inputSchema": { "type": "object", "properties": p, "required": required },
        "annotations": { "readOnlyHint": read_only },
    })
}

fn own_tools(cfg: &Config) -> Vec<Value> {
    let paths = json!({ "type": "array", "items": { "type": "string" } });
    let props_sel = json!({ "description": "Property names to read, or \"*\" for every property. Default: the useful ones for the class." });
    let mut v = vec![
        tool("status",
            "Connection state: Studio sessions on the fast bridge (id, place, Edit/Server/Client datamodel), the proxied official Studio MCP, and server options.",
            json!({}), &[], true),
        tool("tree",
            "Instance hierarchy as indented text, one line per instance: `Name [Class] +N` (+N = children not expanded). With class or name it lists matching full paths instead. Start here.",
            json!({
                "path": { "type": "string", "description": "Root (default game)." },
                "depth": { "type": "integer", "description": "Levels to expand (default 2)." },
                "class": { "type": "string", "description": "Only descendants that IsA this class." },
                "name": { "type": "string", "description": "Only descendants whose name contains this (case-insensitive)." },
                "limit": { "type": "integer", "description": "Max lines (default 300)." },
            }), &[], true),
        tool("find",
            "Search descendants by class (IsA), name substring, CollectionService tag and/or attribute. Returns `path [Class]` lines, or full records when props is given.",
            json!({
                "root": { "type": "string" },
                "class": { "type": "string" }, "name": { "type": "string" },
                "tag": { "type": "string" }, "attribute": { "type": "string", "description": "Has this attribute." },
                "props": props_sel.clone(),
                "limit": { "type": "integer", "description": "Default 200." },
            }), &[], true),
        tool("get",
            &format!("Read instances: properties, attributes, tags, child count (and line count for scripts). {VALUES}"),
            json!({ "path": { "type": "string" }, "paths": paths.clone(), "props": props_sel,
                    "detail": { "type": "boolean", "description": "Every property, plus debug id, full name and child classes (like inspect_instance)." } }), &[], true),
        tool("set",
            &format!("Set properties on one or many instances, as one undo step (rolled back if any fails). Arrays and strings are coerced to the property's type. Name renames, Parent moves. Special keys: \"@Attr\" sets an attribute, \"$tags\" replaces tags ($addTags, $removeTags), \"Pivot\" moves a model or part (PivotTo; [x,y,z] keeps rotation), \"Scale\" scales a model, \"Source\" writes a script. \"$nil\" sets nil; explicit types as {{\"$type\":\"Vector3\",\"value\":[1,2,3]}}. {VALUES}"),
            json!({ "path": { "type": "string" }, "paths": paths.clone(),
                    "props": { "type": "object", "description": "Property name -> value." } }),
            &["props"], false),
        tool("create",
            "Create instances as one undo step (rolled back on error). One instance: class, name, parent, props, children (nested specs). Many: items:[{class,name,parent,props,children}]. Props are applied before parenting; Pivot positions models.",
            json!({
                "class": { "type": "string" }, "name": { "type": "string" },
                "parent": { "type": "string", "description": "Default Workspace." },
                "props": { "type": "object" },
                "children": { "type": "array", "items": { "type": "object" } },
                "items": { "type": "array", "items": { "type": "object" } },
            }), &[], false),
        tool("delete", "Remove instances (Parent = nil, one undo step).",
            json!({ "path": { "type": "string" }, "paths": paths.clone() }), &[], false),
        tool("clone",
            "Clone an instance count times into parent (default its own parent). offset [x,y,z] moves copy i by offset*i from the source pivot; with count > 1 copies are numbered (Name1, Name2...).",
            json!({
                "path": { "type": "string" }, "parent": { "type": "string" },
                "count": { "type": "integer" }, "offset": { "type": "array", "items": { "type": "number" } },
                "name": { "type": "string" },
            }), &["path"], false),
        tool("script",
            "Read and change scripts (the editor's unsaved text included). action read: numbered lines, from/to (default 2000 lines). write: replace the whole source; creates the script (and missing folders) with class if missing. edit: exact replacements edits:[{old,new,all?}], each old must match exactly once unless all is true; all apply or none (an empty old on a new or empty script sets its content). list: scripts under root with line counts.",
            json!({
                "action": { "type": "string", "enum": ["read", "write", "edit", "list"] },
                "path": { "type": "string" }, "root": { "type": "string" },
                "source": { "type": "string" },
                "edits": { "type": "array", "items": { "type": "object", "properties": {
                    "old": { "type": "string" }, "new": { "type": "string" }, "all": { "type": "boolean" } } } },
                "class": { "type": "string", "enum": ["Script", "LocalScript", "ModuleScript"] },
                "from": { "type": "integer" }, "to": { "type": "integer" },
            }), &["action"], false),
        tool("grep",
            "Search every script's source. Plain substring by default, regex:true for Lua patterns. Returns `path:line: text`; context adds lines around each match.",
            json!({
                "query": { "type": "string" }, "regex": { "type": "boolean" },
                "ignoreCase": { "type": "boolean" }, "root": { "type": "string" },
                "context": { "type": "integer" }, "limit": { "type": "integer", "description": "Default 200." },
            }), &["query"], true),
        tool("exec",
            "Run Luau in Studio as one transaction: one undo step, rolled back if it errors. Returns the returned values and print/warn output. `mcp` holds helpers (resolve, need, pathOf, enc, setProp, describe). Runs on Studio's main thread: call task.wait() every ~1000 items in big loops. undo:false skips the undo recording.",
            json!({
                "code": { "type": "string" }, "undo": { "type": "boolean" },
                "interruptible": { "type": "boolean", "description": "Yield briefly inside every loop, so a long or stuck loop keeps Studio responsive and can be cancelled on timeout. Experimental: code that cannot yield (inside metamethods, table.sort comparators) then errors." },
                "timeout": { "type": "integer", "description": "Seconds to wait (default 120)." },
            }), &["code"], false),
        tool("insert",
            "Insert a Roblox asset (model, mesh, decal, package...) by id with InsertService, as one undo step; falls back to the official insert_asset when InsertService refuses (e.g. an asset you may not load directly). Returns the new paths.",
            json!({
                "assetId": { "type": "integer" }, "parent": { "type": "string", "description": "Default Workspace." },
                "name": { "type": "string" }, "pivot": { "description": "Where to put it: [x,y,z] or {pos,rot}." },
            }), &["assetId"], false),
            tool("studio",
            "Roblox Studio in the background, so you never open it yourself: start runs Studio on a place file (default: the one open headless) with its window hidden, at full speed (screenshots work); the fast and official tools then work on it. It also starts by itself when a tool needs the engine (exec, play, insert, logs, screenshots...) while a file is open headless. stop saves the place, closes Studio and reopens the file headless; it also happens after the idle time. show / hide / minimize change its window; status reports it.",
            json!({
                "action": { "type": "string", "enum": ["start", "stop", "show", "hide", "minimize", "status"] },
                "path": { "type": "string", "description": "start: the place file (.rbxl/.rbxlx)." },
                "window": { "type": "string", "enum": ["hidden", "minimized", "visible"] },
                "save": { "type": "boolean", "description": "stop: save first (default true). false discards unsaved changes." },
            }), &["action"], false),
        tool("toolbox",
            "Search the Creator Store (the Toolbox) without Studio, also in headless mode: public data only, no login. Returns id, name, creator, free or price, votes, script count and triangles per asset; nextPage continues. Check scripts and votes before using a model. To add one, use insert (in Studio) with its id.",
            json!({
                "query": { "type": "string" },
                "category": { "type": "string", "enum": ["Model", "MeshPart", "Decal", "Audio", "Video", "Plugin", "FontFamily"], "description": "Default Model." },
                "limit": { "type": "integer", "description": "Results per page (default 10, max 100)." },
                "freeOnly": { "type": "boolean" },
                "page": { "type": "string", "description": "nextPage from the previous answer." },
            }), &["query"], true),
        tool("play",
            "Playtest: start (mode play = server and client, like F5; run = server only, like F8) or stop. While it runs, the Server and Client sessions appear in status and every fast tool takes studio: \"Server\" or \"Client\". Falls back to the official start_stop_play.",
            json!({
                "action": { "type": "string", "enum": ["start", "stop"] },
                "mode": { "type": "string", "enum": ["play", "run"] },
            }), &["action"], false),
        tool("run",
            "Run Luau on the place file open headless, with Lune (no Studio): game, workspace, print and roblox (Lune's library) are given; returned values and output come back, and the changed place replaces the open one as one undo step. Needs Lune installed (or --lune <path>).",
            json!({
                "code": { "type": "string" },
                "timeout": { "type": "integer", "description": "Seconds (default 60)." },
            }), &["code"], false),
        tool("logs",
            "Studio output since a sequence number; pass the returned next to read only new lines. level E = errors, W = warnings and errors. During a playtest use studio Server or Client for that side's output.",
            json!({
                "since": { "type": "integer" }, "limit": { "type": "integer", "description": "Default 100." },
                "level": { "type": "string", "enum": ["E", "W"] }, "clear": { "type": "boolean" },
            }), &[], true),
        tool("undo", "Undo (or redo:true) Studio history steps.",
            json!({ "redo": { "type": "boolean" }, "steps": { "type": "integer" } }), &[], false),
        tool("selection", "Get the Studio selection as paths, or replace it with set:[paths].",
            json!({ "set": paths }), &[], true),
        tool("place",
            "Headless place files: work on a .rbxl/.rbxlx (or .rbxm/.rbxmx) without Studio. open loads a file and makes it the default target of tree, find, get, set, create, delete, clone, script, grep, undo and batch (pass studio:\"Edit\" to reach Studio meanwhile); new creates a place with the usual services; save writes it (path to save as; atomic); close goes back to Studio; status shows the file; launch saves and opens the file in Roblox Studio, then closes it here so the tools follow Studio; publish uploads the open place to Roblox with Open Cloud (needs --opencloud-key with place publishing access). Headless has no engine: exec, logs and screenshots need Studio.",
            json!({
                "action": { "type": "string", "enum": ["open", "new", "save", "close", "status", "launch", "publish"] },
                "universeId": { "type": "integer", "description": "publish: the experience." },
                "placeId": { "type": "integer", "description": "publish: the place to replace." },
                "versionType": { "type": "string", "enum": ["Saved", "Published"], "description": "publish: Saved (default) keeps it private, Published makes it live." },
                "path": { "type": "string", "description": "Place file path (absolute, or relative to the server's folder)." },
                "force": { "type": "boolean", "description": "Discard unsaved headless changes / replace an existing file on new." },
            }), &["action"], false),
        tool("batch",
            "Run up to 500 of these tools in ONE round trip and ONE undo step: ops:[{tool, args}] with tool in tree, find, get, set, create, delete, clone, script, grep, exec, selection, logs. atomic (default true) rolls everything back at the first error and reports which op failed.",
            json!({
                "ops": { "type": "array", "items": { "type": "object", "properties": {
                    "tool": { "type": "string" }, "args": { "type": "object" } }, "required": ["tool"] } },
                "atomic": { "type": "boolean" },
                "timeout": { "type": "integer", "description": "Seconds to wait (default 120)." },
            }), &["ops"], false),
    ];
    if cfg.read_only {
        v.retain(|t| !MUTATING_TOOLS.contains(&t["name"].as_str().unwrap_or("")));
    }
    if !cfg.exec {
        v.retain(|t| t["name"] != "exec");
    }
    v
}

/// Official tools listed directly in smart mode: the ones agents reach for most.
const SMART_DIRECT: &[&str] = &["screen_capture", "start_stop_play", "get_studio_state", "insert_asset", "search_asset"];

/// An official tool with a short description and the auto-filled arguments optional.
fn trim_tool(t: &Value) -> Value {
    let mut t = t.clone();
    let d = t["description"].as_str().unwrap_or("");
    let first: String = d.split("\n\n").next().unwrap_or(d).chars().take(400).collect();
    t["description"] = json!(format!("[official] {first}"));
    if let Some(props) = t["inputSchema"]["properties"].as_object_mut() {
        props.remove("studio_id");
        for p in props.values_mut() {
            if let Some(s) = p["description"].as_str() {
                let s: String = s.chars().take(160).collect();
                p["description"] = json!(s);
            }
        }
    }
    if let Some(req) = t["inputSchema"]["required"].as_array_mut() {
        req.retain(|r| r != "studio_id" && r != "datamodel_type");
    }
    if let Some(a) = t.as_object_mut() {
        a.remove("outputSchema");
    }
    t
}

fn lazy_tools(o: &Official, skip: &[String]) -> Vec<Value> {
    let list = if o.tool_names().is_empty() {
        "call official_tools to list them".to_string()
    } else {
        signatures(o, skip)
    };
    vec![
        json!({
            "name": "official",
            "description": format!("Call a tool of Roblox's official Studio MCP, proxied unchanged (same arguments, same result). studio_id and datamodel_type (Edit) are filled in when left out. Read a full schema with official_tools only when the signature below is not enough. Use it for what the fast tools do not cover: screenshots, play/stop, input, assets, AI generation, places, skills, Open Cloud. Tools: {list}."),
            "inputSchema": { "type": "object", "properties": {
                "tool": { "type": "string" },
                "arguments": { "type": "object" },
            }, "required": ["tool"] },
        }),
        json!({
            "name": "official_tools",
            "description": "Describe official Studio MCP tools: without names, one line each; with names, their full descriptions and input schemas.",
            "inputSchema": { "type": "object", "properties": {
                "names": { "type": "array", "items": { "type": "string" } },
            } },
            "annotations": { "readOnlyHint": true },
        }),
    ]
}

pub fn list(app: &App) -> Vec<Value> {
    let mut v = own_tools(&app.cfg);
    if let Some(o) = &app.official {
        match app.cfg.official {
            OfficialMode::Full => {
                for t in o.tools() {
                    let name = t["name"].as_str().unwrap_or("");
                    if OWN.contains(&name) {
                        continue;
                    }
                    if app.cfg.read_only && !OFFICIAL_READ_ONLY.contains(&name) {
                        continue;
                    }
                    v.push(t);
                }
            }
            OfficialMode::Lazy => v.extend(lazy_tools(o, &[])),
            OfficialMode::Smart => {
                let mut direct = vec![];
                for t in o.tools() {
                    let name = t["name"].as_str().unwrap_or("").to_string();
                    if SMART_DIRECT.contains(&name.as_str()) && (!app.cfg.read_only || OFFICIAL_READ_ONLY.contains(&name.as_str())) {
                        v.push(trim_tool(&t));
                        direct.push(name);
                    }
                }
                v.extend(lazy_tools(o, &direct));
            }
            OfficialMode::Off => {}
        }
    }
    v
}

fn text_result(text: String, is_error: bool) -> Value {
    let mut r = json!({ "content": [ { "type": "text", "text": text } ] });
    if is_error {
        r["isError"] = json!(true);
    }
    r
}

fn ok_value(v: Value) -> Value {
    match v {
        Value::String(s) => text_result(s, false),
        other => text_result(other.to_string(), false),
    }
}

pub fn call(app: &App, name: &str, args: Value, meta: Option<Value>) -> Value {
    let args = if args.is_object() { args } else { json!({}) };
    let r = match name {
        "status" => Ok(status(app)),
        "place" => place(app, &args),
        "insert" => insert(app, args, meta.clone()),
        "play" => play(app, args, meta.clone()),
        "run" => run_lune(app, &args),
        "studio" => studio_tool(app, &args),
        "toolbox" => (|| crate::runners::toolbox_search(
            args.get("query").and_then(Value::as_str).filter(|q| !q.trim().is_empty()).ok_or("query required")?,
            args.get("category").and_then(Value::as_str).unwrap_or("Model"),
            args.get("limit").and_then(Value::as_u64).unwrap_or(10),
            args.get("page").and_then(Value::as_str),
            args.get("freeOnly").and_then(Value::as_bool).unwrap_or(false),
        ))(),
        "official" => {
            let tool = args.get("tool").and_then(Value::as_str).unwrap_or("").to_string();
            let a = args.get("arguments").cloned().unwrap_or(json!({}));
            return call_official(app, &tool, a, meta);
        }
        "official_tools" => official_tools(app, &args),
        n if OWN.contains(&n) => plugin_tool(app, n, args),
        other => {
            if app.official.as_ref().is_some_and(|o| o.has_tool(other) || app.cfg.official == OfficialMode::Full) {
                return call_official(app, other, args, meta);
            }
            Err(format!("unknown tool '{other}'"))
        }
    };
    match r {
        Ok(v) => ok_value(v),
        Err(e) => text_result(e, true),
    }
}

fn call_official(app: &App, tool: &str, args: Value, meta: Option<Value>) -> Value {
    let Some(o) = &app.official else {
        return text_result("the official Studio MCP proxy is off (--official off)".into(), true);
    };
    if tool.is_empty() {
        return text_result("give tool: the official tool's name".into(), true);
    }
    if app.cfg.read_only && !OFFICIAL_READ_ONLY.contains(&tool) {
        return text_result(format!("'{tool}' can change the place; this server runs --read-only"), true);
    }
    if o.schema(tool).is_some_and(|s| s["properties"].get("studio_id").is_some()) {
        if let Err(e) = ensure_studio(app) {
            return text_result(e, true);
        }
    }
    // awake for the whole official call (it talks to Studio by itself)
    let _awake = app.bg.hold();
    let args = match fill_official_args(app, o, tool, args) {
        Ok(a) => a,
        Err(e) => return text_result(e, true),
    };
    match o.call_tool_meta(tool, args, meta) {
        Ok(r) => r,
        Err(e) => text_result(e, true),
    }
}

/// Fill studio_id (and datamodel_type = Edit) when the caller left them out,
/// so official tools need no list_roblox_studios round trip either.
fn fill_official_args(app: &App, o: &Arc<Official>, tool: &str, mut args: Value) -> Result<Value, String> {
    if !args.is_object() {
        args = json!({});
    }
    let Some(schema) = o.schema(tool) else { return Ok(args) };
    let props = schema.get("properties").cloned().unwrap_or(json!({}));
    let required: Vec<&str> = schema["required"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    if props.get("datamodel_type").is_some() && args.get("datamodel_type").is_none() && required.contains(&"datamodel_type") {
        args["datamodel_type"] = json!("Edit");
    }
    if props.get("studio_id").is_some() && args.get("studio_id").is_none() {
        let studios = o.studios()?;
        let id = match studios.len() {
            0 => return Err("no Roblox Studio is open (the official MCP lists none)".into()),
            1 => studios[0]["id"].clone(),
            _ => {
                // the Studio whose place is the one the bridge targets by default
                let place = app.bridge.sessions().as_array().and_then(|a| {
                    a.iter().find(|s| s["dm"] == "Edit").and_then(|s| s["place"].as_str().map(String::from))
                });
                let m: Vec<&Value> = studios.iter().filter(|s| place.is_some() && s["name"].as_str() == place.as_deref()).collect();
                if m.len() == 1 {
                    m[0]["id"].clone()
                } else {
                    let names: Vec<String> = studios.iter().map(|s| format!("{} ({})", s["name"].as_str().unwrap_or("?"), s["id"].as_str().unwrap_or("?"))).collect();
                    return Err(format!("several Studios are open; pass studio_id: {}", names.join(", ")));
                }
            }
        };
        args["studio_id"] = id;
    }
    Ok(args)
}

/// `name(a, b, c?)` for each official tool, without the auto-filled arguments.
fn signatures(o: &Official, skip: &[String]) -> String {
    let mut out = vec![];
    for t in o.tools() {
        let name = t["name"].as_str().unwrap_or("?");
        if skip.iter().any(|s| s == name) {
            continue;
        }
        let req: Vec<&str> = t["inputSchema"]["required"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let mut params = vec![];
        if let Some(p) = t["inputSchema"]["properties"].as_object() {
            for k in p.keys() {
                if k == "studio_id" || k == "datamodel_type" {
                    continue;
                }
                params.push(if req.contains(&k.as_str()) { k.clone() } else { format!("{k}?") });
            }
        }
        out.push(format!("{name}({})", params.join(", ")));
    }
    out.join("; ")
}

fn official_tools(app: &App, args: &Value) -> Result<Value, String> {
    let o = app.official.as_ref().ok_or("the official Studio MCP proxy is off")?;
    let tools = o.tools();
    if tools.is_empty() {
        return Err(format!("official tool list not available yet ({})", o.state()));
    }
    let wanted: Vec<&str> = args
        .get("names")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if wanted.is_empty() {
        let lines: Vec<String> = tools
            .iter()
            .map(|t| {
                let d = t["description"].as_str().unwrap_or("");
                let first = d.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
                let first: String = first.chars().take(140).collect();
                format!("{}: {first}", t["name"].as_str().unwrap_or("?"))
            })
            .collect();
        return Ok(Value::String(lines.join("\n")));
    }
    let picked: Vec<Value> = tools
        .into_iter()
        .filter(|t| wanted.contains(&t["name"].as_str().unwrap_or("")))
        .collect();
    if picked.is_empty() {
        return Err(format!("no official tool named {}", wanted.join(", ")));
    }
    Ok(Value::Array(picked))
}

fn status(app: &App) -> Value {
    json!({
        "server": format!("rust-roblox-mcp {VERSION}"),
        "bridge": {
            "port": app.bridge.port,
            "role": if app.bridge.is_owner() { "owner" } else { "relay" },
            "sessions": app.bridge.sessions(),
        },
        "official": app.official.as_ref().map(|o| json!({
            "mode": app.cfg.official.as_str(),
            "state": o.state(),
            "command": o.command(),
        })),
        "headless": app.headless.status(),
        "backgroundStudio": background_status(app),
        "readOnly": app.cfg.read_only,
        "exec": app.cfg.exec,
    })
}

/// Map a tool call to a plugin op: (op, args, mutating).
fn to_op(tool: &str, mut args: Value) -> Result<(String, Value, bool), String> {
    if let Some(o) = args.as_object_mut() {
        o.remove("studio");
        o.remove("timeout");
    }
    let (op, mutating) = match tool {
        "tree" | "find" | "get" | "grep" | "logs" | "selection" => (tool.to_string(), false),
        "set" | "create" | "delete" | "clone" | "undo" | "exec" => (tool.to_string(), true),
        "script" => {
            let action = match args.get("action").and_then(Value::as_str) {
                Some(a) => a.to_string(),
                None if args.get("edits").is_some() => "edit".into(),
                None if args.get("source").is_some() => "write".into(),
                None if args.get("path").is_some() => "read".into(),
                None => "list".into(),
            };
            match action.as_str() {
                "read" | "list" => (format!("script_{action}"), false),
                "write" | "edit" => (format!("script_{action}"), true),
                other => return Err(format!("script action must be read, write, edit or list (got '{other}')")),
            }
        }
        "batch" | "status" | "place" | "insert" | "play" | "run" | "toolbox" | "studio" => return Err(format!("'{tool}' cannot run inside batch")),
        other => return Err(format!("unknown tool '{other}' in batch")),
    };
    Ok((op, args, mutating))
}

fn plugin_tool(app: &App, name: &str, args: Value) -> Result<Value, String> {
    let studio = args.get("studio").and_then(Value::as_str).map(String::from);
    let timeout_arg = args.get("timeout").and_then(Value::as_u64);
    let mut args = args;
    if name == "exec" && args.get("interruptible").and_then(Value::as_bool).unwrap_or(false) {
        let code = args["code"].as_str().unwrap_or("").to_string();
        args["code"] = json!(crate::luau_tick::instrument(&code));
    }
    let (op, payload, mutating, has_exec) = if name == "batch" {
        let ops = args.get("ops").and_then(Value::as_array).ok_or("ops must be an array")?;
        if ops.len() > MAX_BATCH {
            return Err(format!("batch takes at most {MAX_BATCH} ops (got {})", ops.len()));
        }
        let mut out = Vec::with_capacity(ops.len());
        let (mut mutating, mut has_exec) = (false, false);
        for (i, o) in ops.iter().enumerate() {
            let t = o
                .get("tool")
                .or_else(|| o.get("op"))
                .and_then(Value::as_str)
                .ok_or_else(|| format!("op {}: missing tool", i + 1))?;
            let a = o.get("args").cloned().unwrap_or_else(|| json!({}));
            let (op, a, m) = to_op(t, a).map_err(|e| format!("op {}: {e}", i + 1))?;
            mutating |= m;
            has_exec |= op == "exec";
            out.push(json!({ "op": op, "args": a }));
        }
        let atomic = args.get("atomic").and_then(Value::as_bool).unwrap_or(true);
        ("batch".to_string(), json!({ "ops": out, "atomic": atomic }), mutating, has_exec)
    } else {
        let (op, a, m) = to_op(name, args)?;
        let is_exec = op == "exec";
        (op, a, m, is_exec)
    };
    if mutating && app.cfg.read_only {
        return Err("this server runs --read-only: changes are refused".into());
    }
    if has_exec && !app.cfg.exec {
        return Err("running Luau is disabled (--exec off)".into());
    }
    let default = match op.as_str() {
        "exec" | "batch" | "grep" => app.cfg.timeout_secs.max(120),
        _ => app.cfg.timeout_secs,
    };
    let timeout = Duration::from_secs(timeout_arg.unwrap_or(default).max(1));
    let mut to_file = match studio.as_deref().map(str::trim) {
        Some(t) if t.eq_ignore_ascii_case("file") => true,
        Some(t) if !t.is_empty() => false,
        _ => app.headless.is_open(),
    };
    let explicit_file = studio.as_deref().is_some_and(|t| t.trim().eq_ignore_ascii_case("file"));
    if to_file && !explicit_file && (ENGINE_OPS.contains(&op.as_str()) || has_exec) && app.cfg.background_studio {
        ensure_studio(app)?;
        to_file = false;
    } else if !to_file {
        ensure_studio(app)?;
    }
    app.bg.touch();
    if to_file {
        return Ok(compact(app.headless.call(&op, &payload)?));
    }
    // a playtest side the bridge does not reach: straight to the official tools
    if let Some(dm) = studio.as_deref().map(str::trim).filter(|t| t.eq_ignore_ascii_case("server") || t.eq_ignore_ascii_case("client")) {
        let connected = app.bridge.sessions().as_array().is_some_and(|a| a.iter().any(|s| s["dm"].as_str().is_some_and(|d| d.eq_ignore_ascii_case(dm))));
        if !connected {
            if let Some(r) = playtest_fallback(app, Some(dm), &op, &payload) {
                return r;
            }
        }
    }
    match app.bridge.call(studio.as_deref(), &op, payload.clone(), timeout) {
        Ok(v) => Ok(compact(v)),
        Err(e) => playtest_fallback(app, studio.as_deref(), &op, &payload).unwrap_or(Err(e)),
    }
}

/// During a playtest the plugin cannot reach the bridge from the Server and
/// Client datamodels (Roblox applies the game's HTTP rules there). For those
/// targets, exec and logs go through the official tools instead.
fn playtest_fallback(app: &App, studio: Option<&str>, op: &str, payload: &Value) -> Option<Result<Value, String>> {
    let dm = match studio.map(str::trim) {
        Some(t) if t.eq_ignore_ascii_case("server") => "Server",
        Some(t) if t.eq_ignore_ascii_case("client") => "Client",
        _ => return None,
    };
    app.official.as_ref()?;
    let (tool, args) = match op {
        "exec" => ("execute_luau", json!({ "code": payload["code"].clone(), "datamodel_type": dm })),
        "logs" => ("get_console_output", json!({})),
        _ => return None,
    };
    let r = call_official(app, tool, args, None);
    let text = r["content"][0]["text"].as_str().unwrap_or("").to_string();
    Some(if r["isError"].as_bool() == Some(true) {
        Err(format!("{dm} (via official {tool}): {text}"))
    } else {
        Ok(json!({ "via": format!("official {tool} ({dm})"), "result": text }))
    })
}

/// Drop empty objects/nulls the plugin may leave, to keep replies short.
fn compact(v: Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, x) in m {
                if !x.is_null() {
                    out.insert(k, compact(x));
                }
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.into_iter().map(compact).collect()),
        other => other,
    }
}

fn place(app: &App, args: &Value) -> Result<Value, String> {
    let action = args.get("action").and_then(Value::as_str).unwrap_or("status");
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
    let path = args.get("path").and_then(Value::as_str).filter(|p| !p.trim().is_empty()).map(std::path::PathBuf::from);
    let h = &app.headless;
    match action {
        "status" => Ok(json!({ "headless": h.status(), "studioSessions": app.bridge.sessions() })),
        "open" => h.open(&path.ok_or("path required")?, force),
        "new" => {
            if app.cfg.read_only {
                return Err("this server runs --read-only".into());
            }
            h.new_place(&path.ok_or("path required")?, force)
        }
        "save" => {
            if app.cfg.read_only {
                return Err("this server runs --read-only: saving is refused".into());
            }
            h.save(path.as_deref(), force)
        }
        "close" => h.close(force),
        "launch" => {
            let file = match (&path, h.path()) {
                (Some(p), _) => p.clone(),
                (None, Some(p)) => p,
                (None, None) => return Err("path required (no place file is open)".into()),
            };
            if h.path().as_ref() == Some(&file) && h.dirty() {
                if app.cfg.read_only {
                    return Err("unsaved headless changes and --read-only: cannot save before launch".into());
                }
                h.save(None, force)?;
            }
            let studio = crate::official::find_studio().ok_or("Roblox Studio was not found")?;
            let abs = std::fs::canonicalize(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            let abs = abs.to_string_lossy().trim_start_matches(r"\\?\").to_string();
            std::process::Command::new(&studio)
                .args(["-task", "EditFile", "-localPlaceFile", &abs])
                .spawn()
                .map_err(|e| format!("cannot start Studio: {e}"))?;
            if h.path().is_some() {
                h.close(true)?;
            }
            Ok(json!({
                "launched": abs,
                "note": "Studio is starting; the fast tools reach it once its plugin connects (status shows the session). Headless file closed.",
            }))
        }
        "publish" => publish(app, args),
        other => Err(format!("place action must be open, new, save, close, status, launch or publish (got '{other}')")),
    }
}

fn insert(app: &App, args: Value, meta: Option<Value>) -> Result<Value, String> {
    if app.cfg.read_only {
        return Err("this server runs --read-only".into());
    }
    let studio = args.get("studio").and_then(Value::as_str).map(String::from);
    let mut a = args.clone();
    if let Some(o) = a.as_object_mut() {
        o.remove("studio");
    }
    ensure_studio(app)?;
    app.bg.touch();
    match app.bridge.call(studio.as_deref(), "insert", a, Duration::from_secs(app.cfg.timeout_secs.max(60))) {
        Ok(v) => Ok(compact(v)),
        Err(e) => {
            let Some(_) = &app.official else { return Err(e) };
            let mut oa = json!({ "assetId": args["assetId"].clone() });
            if let Some(p) = args.get("parent") {
                oa["parentPath"] = p.clone();
            }
            let r = call_official(app, "insert_asset", oa, meta);
            if r["isError"].as_bool() == Some(true) {
                return Err(format!("InsertService: {e}; official insert_asset: {}", r["content"][0]["text"].as_str().unwrap_or("failed")));
            }
            Ok(json!({ "via": "official insert_asset", "insertServiceError": e, "result": r["content"][0]["text"] }))
        }
    }
}

fn play(app: &App, args: Value, meta: Option<Value>) -> Result<Value, String> {
    if app.cfg.read_only {
        return Err("this server runs --read-only".into());
    }
    let action = args.get("action").and_then(Value::as_str).unwrap_or("start");
    ensure_studio(app)?;
    app.bg.touch();
    let sessions = app.bridge.sessions();
    let has = |dm: &str| sessions.as_array().is_some_and(|a| a.iter().any(|s| s["dm"] == dm));
    let target = if action == "stop" && has("Server") { "Server" } else { "Edit" };
    let a = json!({ "action": action, "mode": args.get("mode").cloned().unwrap_or(json!("play")) });
    match app.bridge.call(Some(target), "play", a, Duration::from_secs(30)) {
        Ok(v) => Ok(compact(v)),
        Err(e) => {
            if app.official.is_none() {
                return Err(e);
            }
            let r = call_official(app, "start_stop_play", json!({ "is_start": action != "stop" }), meta);
            if r["isError"].as_bool() == Some(true) {
                return Err(format!("{e}; official start_stop_play: {}", r["content"][0]["text"].as_str().unwrap_or("failed")));
            }
            Ok(json!({ "via": "official start_stop_play", "result": r["content"][0]["text"] }))
        }
    }
}

fn run_lune(app: &App, args: &Value) -> Result<Value, String> {
    if app.cfg.read_only || !app.cfg.exec {
        return Err("running code is disabled on this server".into());
    }
    if !app.headless.is_open() {
        return Err("run works on the place file open headless: place action open or new first (in Studio use exec)".into());
    }
    let code = args.get("code").and_then(Value::as_str).ok_or("code required")?;
    let timeout = Duration::from_secs(args.get("timeout").and_then(Value::as_u64).unwrap_or(60).max(1));
    let dir = crate::runners::temp_dir();
    let (inp, out) = (dir.join("in.rbxl"), dir.join("out.rbxl"));
    let _ = std::fs::remove_file(&out);
    app.headless.export_to(&inp)?;
    let exe = app.cfg.lune.clone().unwrap_or_else(|| "lune".into());
    let r = crate::runners::lune(&exe, &inp, &out, code, timeout)?;
    let ok = r["ok"].as_bool().unwrap_or(false);
    let mut res = json!({ "ok": ok, "output": r["output"] });
    let vals = r["values"].as_array().cloned().unwrap_or_default();
    if ok {
        if out.is_file() {
            app.headless.import_from(&out)?;
            res["undo"] = json!(true);
        }
        if !vals.is_empty() {
            res["result"] = if vals.len() == 1 { vals[0].clone() } else { Value::Array(vals) };
        }
        Ok(res)
    } else {
        let msg = vals.first().and_then(Value::as_str).unwrap_or("error").to_string();
        let output = r["output"].as_str().unwrap_or("");
        Err(if output.is_empty() { msg } else { format!("{output}\n{msg}") } + "\n(the place is unchanged)")
    }
}

fn publish(app: &App, args: &Value) -> Result<Value, String> {
    if app.cfg.read_only {
        return Err("this server runs --read-only".into());
    }
    let key = app.cfg.opencloud_key.as_deref().ok_or("publishing needs an Open Cloud API key with place publishing access: --opencloud-key or RRMCP_OPENCLOUD_KEY")?;
    let universe = args.get("universeId").and_then(Value::as_u64).ok_or("universeId required")?;
    let place = args.get("placeId").and_then(Value::as_u64).ok_or("placeId required")?;
    let vt = args.get("versionType").and_then(Value::as_str).unwrap_or("Saved");
    if vt != "Saved" && vt != "Published" {
        return Err("versionType must be Saved or Published".into());
    }
    if !app.headless.is_open() {
        return Err("publish uploads the place file open headless: place action open first".into());
    }
    let file = crate::runners::temp_dir().join("publish.rbxl");
    app.headless.export_to(&file)?;
    let r = crate::runners::publish(key, universe, place, vt, &file);
    let _ = std::fs::remove_file(&file);
    Ok(json!({ "published": r?, "universeId": universe, "placeId": place, "versionType": vt }))
}

// ---------------------------------------------------------------------------
// Background Studio
// ---------------------------------------------------------------------------

/// Ops that need the engine: on a headless file they move to a background Studio.
const ENGINE_OPS: &[&str] = &["exec", "logs", "selection"];

fn window_mode(app: &App, args: Option<&Value>) -> crate::studio::Window {
    args.and_then(|a| a.get("window")).and_then(Value::as_str)
        .and_then(crate::studio::Window::parse)
        .or_else(|| crate::studio::Window::parse(&app.cfg.studio_window))
        .unwrap_or(crate::studio::Window::Hidden)
}

fn file_name(p: &std::path::Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn session_for(app: &App, place: &std::path::Path) -> bool {
    let name = file_name(place);
    app.bridge.sessions().as_array().is_some_and(|a| a.iter().any(|s| s["dm"] == "Edit" && s["place"].as_str() == Some(name.as_str())))
}

fn any_edit_session(app: &App) -> bool {
    app.bridge.sessions().as_array().is_some_and(|a| a.iter().any(|s| s["dm"] == "Edit"))
}

/// Make sure a Studio is there for an engine tool: a connected one is used as
/// is; otherwise, with a file open headless, a hidden Studio starts on it.
fn ensure_studio(app: &App) -> Result<(), String> {
    app.bg.touch();
    app.bg.thaw();
    if !app.bridge.is_owner() {
        // the background Studio may belong to the server we relay to: a ping
        // through it thaws that Studio before an official tool talks to it
        let _ = app.bridge.call(None, "ping", json!({}), Duration::from_secs(5));
    }
    if any_edit_session(app) {
        return Ok(());
    }
    if !app.cfg.background_studio || !app.headless.is_open() {
        if app.bg.alive() {
            // ours is still starting: wait for it below
        } else {
            return Ok(()); // the call reports "no Studio" itself
        }
    }
    if !app.bg.alive() {
        start_background(app, None, window_mode(app, None))?;
    }
    wait_for_session(app, Duration::from_secs(120))
}

fn wait_for_session(app: &App, max: Duration) -> Result<(), String> {
    let Some(place) = app.bg.place() else { return Ok(()) };
    let _awake = app.bg.hold();
    let start = std::time::Instant::now();
    while start.elapsed() < max {
        app.bg.touch();
        app.bg.thaw();
        if session_for(app, &place) {
            return Ok(());
        }
        if !app.bg.alive() {
            return Err("the background Studio exited while starting (is Studio logged in?)".into());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err(format!("the background Studio did not connect within {}s; studio action show shows its window", max.as_secs()))
}

fn start_background(app: &App, path: Option<std::path::PathBuf>, window: crate::studio::Window) -> Result<Value, String> {
    if app.cfg.read_only {
        return Err("this server runs --read-only".into());
    }
    let place = match path.or_else(|| app.headless.path()) {
        Some(p) => p,
        None => return Err("give path: the place file to open (or open one headless first)".into()),
    };
    let ext = place.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext != "rbxl" && ext != "rbxlx" {
        return Err("Studio opens .rbxl or .rbxlx place files".into());
    }
    // hand the file over: save the headless copy, then let Studio own it
    if app.headless.path().as_deref() == Some(place.as_path()) {
        if app.headless.dirty() {
            app.headless.save(None, false)?;
        }
        app.headless.close(true)?;
    }
    if !place.is_file() {
        return Err(format!("{} does not exist", place.display()));
    }
    let mut lock = place.as_os_str().to_owned();
    lock.push(".lock");
    if std::path::Path::new(&lock).exists() {
        return Err(format!("{} is already open in a Studio; use that one", place.display()));
    }
    let exe = crate::official::find_studio().ok_or("Roblox Studio was not found")?;
    let abs = std::fs::canonicalize(&place).map_err(|e| e.to_string())?;
    let abs = std::path::PathBuf::from(abs.to_string_lossy().trim_start_matches(r"\\?\").to_string());
    let t = std::time::Instant::now();
    let pid = app.bg.start(&exe, &abs, window)?;
    write_marker(app);
    // hide the splash and main window as they appear
    let bg = app.bg.clone();
    std::thread::spawn(move || {
        bg.tame_windows_for(Duration::from_secs(90));
        write_marker_from(&bg);
    });
    Ok(json!({ "started": abs.to_string_lossy(), "pid": pid, "window": window.as_str(), "ms": t.elapsed().as_millis() as u64 }))
}

/// Save, close and stop our background Studio; reopen the file headless.
fn stop_background(app: &App, save: bool, reopen: bool) -> Result<Value, String> {
    let Some(place) = app.bg.place() else {
        return Err("no background Studio is running".into());
    };
    let _awake = app.bg.hold();
    let mut saved = false;
    if session_for(app, &place) && app.official.is_some() {
        if save {
            let r = call_official(app, "save_place", json!({}), None);
            if r["isError"].as_bool() == Some(true) {
                return Err(format!("not stopped: saving failed ({}); stop with save false to discard", r["content"][0]["text"].as_str().unwrap_or("?")));
            }
            saved = true;
        }
        let _ = call_official(app, "close_place", json!({}), None);
    } else if save {
        return Err("not stopped: Studio is not connected, so it cannot be saved; show it, or stop with save false".into());
    }
    app.bg.kill();
    app.bridge.forget_place(&file_name(&place));
    let _ = std::fs::remove_file(marker_path());
    let mut out = json!({ "stopped": place.to_string_lossy(), "saved": saved });
    if reopen && app.headless.path().is_none() {
        if let Ok(v) = app.headless.open(&place, false) {
            out["reopenedHeadless"] = json!(true);
            let _ = v;
        }
    }
    Ok(out)
}

fn studio_tool(app: &App, args: &Value) -> Result<Value, String> {
    let action = args.get("action").and_then(Value::as_str).unwrap_or("status");
    match action {
        "status" => Ok(background_status(app)),
        "start" => {
            let path = args.get("path").and_then(Value::as_str).filter(|p| !p.trim().is_empty()).map(std::path::PathBuf::from);
            let mut r = start_background(app, path, window_mode(app, Some(args)))?;
            wait_for_session(app, Duration::from_secs(120))?;
            r["connected"] = json!(true);
            Ok(r)
        }
        "stop" => stop_background(app, args.get("save").and_then(Value::as_bool).unwrap_or(true), true),
        "show" | "hide" | "minimize" => {
            let mode = match action {
                "show" => crate::studio::Window::Visible,
                "hide" => crate::studio::Window::Hidden,
                _ => crate::studio::Window::Minimized,
            };
            app.bg.set_window(mode)?;
            write_marker(app);
            Ok(json!({ "window": mode.as_str() }))
        }
        other => Err(format!("studio action must be start, stop, show, hide, minimize or status (got '{other}')")),
    }
}

fn background_status(app: &App) -> Value {
    if !app.bg.alive() {
        return json!({ "running": false, "auto": app.cfg.background_studio });
    }
    let mem = app.bg.memory_mb();
    let g = app.bg.run.lock().unwrap();
    let Some(r) = g.as_ref() else { return json!({ "running": false }) };
    json!({
        "running": true,
        "place": r.place.to_string_lossy(),
        "window": r.window.as_str(),
        "upSecs": r.started.elapsed().as_secs(),
        "idleSecs": app.bg.idle_for().as_secs(),
        "frozen": r.frozen,
        "ramMB": mem,
        "frozenSecs": (r.frozen_total.as_secs()),
        "freezesAfterIdleMs": app.cfg.studio_freeze_ms,
        "trimmed": r.trimmed,
        "stopsAfterIdleMins": app.cfg.studio_idle_mins,
    })
}

// A marker so a crashed server never leaves a hidden Studio behind.
fn marker_path() -> std::path::PathBuf {
    crate::auth::data_dir().join("background-studio.json")
}

fn write_marker(app: &App) {
    write_marker_from(&app.bg);
}

fn write_marker_from(bg: &crate::studio::Background) {
    if let Some(pid) = bg.pid() {
        let _ = std::fs::create_dir_all(crate::auth::data_dir());
        let _ = std::fs::write(marker_path(), json!({ "pid": pid, "server": std::process::id() }).to_string());
    }
}

/// A previous server died with its Studio hidden: bring that Studio's windows back.
pub fn recover_background(_app: &App) {
    let Ok(text) = std::fs::read_to_string(marker_path()) else { return };
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    // the server that started it is still running (we are a second client): not ours to touch
    if let Some(server) = v["server"].as_u64() {
        if crate::studio::process_alive(server as u32) {
            return;
        }
    }
    let _ = std::fs::remove_file(marker_path());
    let Some(pid) = v["pid"].as_u64() else { return };
    crate::studio::reveal_process(pid as u32);
}

/// Freeze the background Studio after a short idle time; it is thawed before
/// the next command. Never during a playtest (game time would stop).
fn start_freezer(app: &Arc<App>) {
    if app.cfg.studio_freeze_ms == 0 {
        return;
    }
    let after = Duration::from_millis(app.cfg.studio_freeze_ms);
    let trim = Duration::from_millis(app.cfg.studio_trim_ms);
    // look often enough that the pause between two calls is caught
    let tick = Duration::from_millis((app.cfg.studio_freeze_ms / 4).clamp(100, 2000));
    let weak = Arc::downgrade(app);
    std::thread::spawn(move || loop {
        std::thread::sleep(tick);
        let Some(app) = weak.upgrade() else { return };
        if app.bg.is_frozen() {
            app.bg.trim_if_frozen_for(trim);
            continue;
        }
        if !app.bg.alive() || app.bg.idle_for() < after || app.bg.is_busy() || app.bridge.inflight() > 0 {
            continue;
        }
        // never while it is still starting: its plugin has to connect first
        match app.bg.place() {
            Some(p) if session_for(&app, &p) => {}
            _ => continue,
        }
        let sessions = app.bridge.sessions();
        let busy = sessions.as_array().is_some_and(|a| a.iter().any(|s| s["dm"] != "Edit" || s["busy"] == true));
        if !busy {
            app.bg.freeze();
        }
    });
}

pub fn start_studio_reaper(app: &Arc<App>) {
    start_freezer(app);
    if app.cfg.studio_idle_mins == 0 {
        return;
    }
    let idle = Duration::from_secs(app.cfg.studio_idle_mins * 60);
    let weak = Arc::downgrade(app);
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(20));
        let Some(app) = weak.upgrade() else { return };
        if app.bg.alive() && app.bg.idle_for() > idle {
            let _ = stop_background(&app, true, true);
        }
    });
}

pub fn shutdown(app: &App) {
    if app.bg.alive() {
        if stop_background(app, true, false).is_err() {
            // could not save: leave it running, visible, for the user
            let _ = app.bg.set_window(crate::studio::Window::Visible);
        }
    }
}
