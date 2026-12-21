//! Things done by other programs: Luau on the headless place with Lune, and
//! publishing it through Open Cloud with curl.

use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MARK: &str = "@@RRMCP_RESULT@@";

/// Keep our own reflection database to ourselves: other rbx-dom programs
/// (Lune, ...) read RBX_DATABASE too, and may not understand a newer one.
pub fn scrub_env(c: &mut Command) {
    if std::env::var_os("RRMCP_SET_RBX_DATABASE").is_some() {
        c.env_remove("RBX_DATABASE").env_remove("RRMCP_SET_RBX_DATABASE");
    }
}

fn hide(c: &mut Command) {
    scrub_env(c);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let _ = c;
}

pub fn temp_dir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("rust-roblox-mcp-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&d);
    d
}

fn lua_str(s: &str) -> String {
    let mut eq = String::from("=");
    while s.contains(&format!("]{eq}]")) {
        eq.push('=');
    }
    format!("[{eq}[{s}]{eq}]")
}

/// Run a program, killing it after `timeout`. Returns (exit ok, stdout, stderr).
fn run_with_timeout(mut c: Command, timeout: Duration) -> Result<(bool, String, String), String> {
    hide(&mut c);
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null()).spawn().map_err(|e| e.to_string())?;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let t_out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let t_err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            return Err(format!("stopped after {}s", timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Ok((status.success(), t_out.join().unwrap_or_default(), t_err.join().unwrap_or_default()))
}

/// Run `code` with Lune against the place in `place_in`; on success the
/// changed place is written to `place_out`.
pub fn lune(exe: &str, place_in: &Path, place_out: &Path, code: &str, timeout: Duration) -> Result<Value, String> {
    let script = format!(
        r#"local roblox = require("@lune/roblox")
local fs = require("@lune/fs")
local serde = require("@lune/serde")
local stdio = require("@lune/stdio")
local game = roblox.deserializePlace(fs.readFile({inp}))
local workspace = game:GetService("Workspace")
local out = {{}}
local function cap(prefix)
	return function(...)
		local t = table.pack(...)
		local s = {{}}
		for i = 1, t.n do s[i] = tostring(t[i]) end
		out[#out + 1] = prefix .. table.concat(s, " ")
	end
end
-- the same globals as in Studio
local Instance = roblox.Instance
local Vector3 = roblox.Vector3
local Vector2 = roblox.Vector2
local CFrame = roblox.CFrame
local Color3 = roblox.Color3
local BrickColor = roblox.BrickColor
local UDim = roblox.UDim
local UDim2 = roblox.UDim2
local Enum = roblox.Enum
local NumberRange = roblox.NumberRange
local NumberSequence = roblox.NumberSequence
local ColorSequence = roblox.ColorSequence
local NumberSequenceKeypoint = roblox.NumberSequenceKeypoint
local ColorSequenceKeypoint = roblox.ColorSequenceKeypoint
local Rect = roblox.Rect
local Ray = roblox.Ray
local Region3 = roblox.Region3
local Faces = roblox.Faces
local Axes = roblox.Axes
local Font = roblox.Font
local PhysicalProperties = roblox.PhysicalProperties
local Vector3int16 = roblox.Vector3int16
local Vector2int16 = roblox.Vector2int16
local Region3int16 = roblox.Region3int16
local Content = roblox.Content
local function user(game, workspace, print, warn, roblox)
{code}
end
local res = table.pack(pcall(user, game, workspace, cap(""), cap("[W] "), roblox))
if res[1] then fs.writeFile({outp}, roblox.serializePlace(game)) end
local vals = {{}}
for i = 2, res.n do vals[#vals + 1] = tostring(res[i]) end
stdio.write("\n{MARK}" .. serde.encode("json", {{ ok = res[1], values = vals, output = table.concat(out, "\n") }}))
"#,
        inp = lua_str(&place_in.to_string_lossy()),
        outp = lua_str(&place_out.to_string_lossy()),
    );
    let script_path = temp_dir().join("run.luau");
    std::fs::write(&script_path, script).map_err(|e| e.to_string())?;
    let mut c = Command::new(exe);
    c.arg("run").arg(&script_path);
    let (_ok, stdout, stderr) = run_with_timeout(c, timeout).map_err(|e| {
        if e.contains("program not found") || e.contains("cannot find") || e.contains("os error 2") {
            format!("Lune was not found ({exe}). Install it (https://lune-org.github.io/docs) or pass --lune <path>")
        } else {
            format!("lune: {e}")
        }
    })?;
    let Some(pos) = stdout.rfind(MARK) else {
        return Err(format!("lune failed: {}{}", stderr.trim(), stdout.trim()));
    };
    let v: Value = serde_json::from_str(&stdout[pos + MARK.len()..]).map_err(|e| format!("lune result: {e}"))?;
    let mut extra = stdout[..pos].trim().to_string();
    if !stderr.trim().is_empty() {
        extra.push_str(stderr.trim());
    }
    if !extra.is_empty() {
        let o = v["output"].as_str().unwrap_or("");
        return Ok(json!({ "ok": v["ok"], "values": v["values"], "output": format!("{o}\n{extra}").trim().to_string() }));
    }
    Ok(v)
}

/// POST the place to Open Cloud's place publishing API.
pub fn publish(key: &str, universe: u64, place: u64, version_type: &str, file: &Path) -> Result<Value, String> {
    let url = format!(
        "https://apis.roblox.com/universes/v1/{universe}/places/{place}/versions?versionType={version_type}"
    );
    let ctype = if file.extension().and_then(|e| e.to_str()) == Some("rbxlx") { "application/xml" } else { "application/octet-stream" };
    // the key goes through a header file, never the command line
    let hdr = temp_dir().join("publish.headers");
    std::fs::write(&hdr, format!("x-api-key: {key}\nContent-Type: {ctype}\n")).map_err(|e| e.to_string())?;
    let mut c = Command::new("curl");
    c.args(["-sS", "-X", "POST", &url, "-H"])
        .arg(format!("@{}", hdr.display()))
        .arg("--data-binary")
        .arg(format!("@{}", file.display()))
        .args(["-w", "\n%{http_code}"]);
    let r = run_with_timeout(c, Duration::from_secs(300));
    let _ = std::fs::remove_file(&hdr);
    let (_, out, err) = r.map_err(|e| format!("curl: {e}"))?;
    let (body, code) = out.trim_end().rsplit_once('\n').unwrap_or(("", out.trim()));
    if code.trim() != "200" {
        return Err(format!("Open Cloud answered {}: {}{}", code.trim(), body.trim(), err.trim()));
    }
    Ok(serde_json::from_str(body).unwrap_or(json!({ "response": body })))
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub const TOOLBOX_CATEGORIES: &[&str] = &["Model", "MeshPart", "Decal", "Audio", "Video", "Plugin", "FontFamily"];

/// Search the Creator Store (Toolbox) through its public API: no Studio and no login.
pub fn toolbox_search(query: &str, category: &str, limit: u64, page: Option<&str>, free_only: bool) -> Result<Value, String> {
    if !TOOLBOX_CATEGORIES.contains(&category) {
        return Err(format!("category must be one of {}", TOOLBOX_CATEGORIES.join(", ")));
    }
    let mut url = format!(
        "https://apis.roblox.com/toolbox-service/v2/assets:search?searchCategoryType={category}&query={}&maxPageSize={}",
        url_encode(query),
        // paid ones are dropped below: ask for more so a page still fills up
        if free_only { (limit * 3).clamp(1, 100) } else { limit.clamp(1, 100) }
    );
    if let Some(p) = page.filter(|p| !p.is_empty()) {
        url.push_str(&format!("&pageToken={}", url_encode(p)));
    }
    let mut c = Command::new("curl");
    c.args(["-sS", "-m", "30", "-A", "rust-roblox-mcp", "-w", "\n%{http_code}", &url]);
    let (_, out, err) = run_with_timeout(c, Duration::from_secs(40)).map_err(|e| format!("curl: {e}"))?;
    let (body, code) = out.trim_end().rsplit_once('\n').unwrap_or(("", out.trim()));
    if code.trim() != "200" {
        return Err(format!("the Toolbox API answered {}: {}{}", code.trim(), body.chars().take(300).collect::<String>(), err.trim()));
    }
    let v: Value = serde_json::from_str(body).map_err(|e| format!("Toolbox API: {e}"))?;
    let mut results = vec![];
    for a in v["creatorStoreAssets"].as_array().into_iter().flatten() {
        let asset = &a["asset"];
        let q = &a["creatorStoreProduct"]["purchasePrice"]["quantity"];
        let price = q["significand"].as_f64().unwrap_or(0.0) * 10f64.powi(q["exponent"].as_i64().unwrap_or(0) as i32);
        let free = price == 0.0;
        if free_only && !free {
            continue;
        }
        let mut r = json!({
            "id": asset["id"],
            "name": asset["name"].as_str().unwrap_or("").trim(),
            "creator": a["creator"]["name"],
            "free": free,
        });
        if a["creator"]["verified"].as_bool() == Some(true) {
            r["verified"] = json!(true);
        }
        if !free {
            r["price"] = json!(format!("{price:.2} {}", a["creatorStoreProduct"]["purchasePrice"]["currencyCode"].as_str().unwrap_or("")));
        }
        if let (Some(p), Some(n)) = (a["voting"]["upVotePercent"].as_u64(), a["voting"]["voteCount"].as_u64()) {
            if n > 0 {
                r["votes"] = json!(format!("{p}% of {n}"));
            }
        }
        let scripts = asset["scriptCount"].as_u64().unwrap_or(0);
        if scripts > 0 {
            r["scripts"] = json!(scripts);
        }
        if let Some(t) = asset["objectMeshSummary"]["triangles"].as_u64().filter(|t| *t > 0) {
            r["triangles"] = json!(t);
        }
        if let Some(u) = asset["updateTime"].as_str() {
            r["updated"] = json!(u.get(..10).unwrap_or(u));
        }
        results.push(r);
        if results.len() as u64 >= limit.max(1) {
            break;
        }
    }
    let mut out = json!({ "category": category, "total": v["totalResults"], "results": results });
    if let Some(t) = v["nextPageToken"].as_str().filter(|t| !t.is_empty()) {
        out["nextPage"] = json!(t);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn url_encoding() {
        assert_eq!(super::url_encode("pine tree & co/ü"), "pine%20tree%20%26%20co%2F%C3%BC");
    }
}
