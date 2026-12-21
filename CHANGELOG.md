# Changelog

## 0.2.0

The first public build. Windows: download `rust-roblox-mcp-0.2.0-windows.zip`, extract it and run `install.bat`; restart Roblox Studio once.

### New

- **21 fast tools** over a local plugin bridge: `tree`, `find`, `get`, `set`, `create`, `delete`, `clone`, `script`, `grep`, `exec`, `logs`, `undo`, `selection`, `batch`, `toolbox`, `insert`, `play`, `place`, `run`, `studio`, `status`. One HTTP round trip on localhost per call, compact JSON, no `studio_id`.
- **`batch`**: up to 500 calls in one round trip and one undo step; atomic by default, so the first error rolls everything back and names the step.
- **Official Studio MCP proxied**: every tool of Roblox's own `StudioMCP` keeps its name, schema and result. In the default `smart` mode the five most used (screenshots, play/stop, studio state, asset search and insert) are listed directly and the rest sit behind `official` / `official_tools` with their parameters: 28 KB of tool list instead of about 150 KB. `studio_id` and `datamodel_type` are filled in for you. The official server starts on first use and stops after 10 idle minutes.
- **Headless place files** (rbx-dom): `place open` / `new` / `save` / `close` work on `.rbxl` / `.rbxlx` without Studio, with the same tools, transactions and undo, in 0.2-0.7 ms per call. Properties go through Roblox's reflection data (`BrickColor` -> `Color`, legacy `Font` -> `FontFace`, `Position` / `Pivot` through `CFrame`); model `Scale` works like `ScaleTo`; `grep` uses a port of Lua's pattern matcher.
- **Studio in the background**: when a tool needs the engine and a file is open headless, a hidden Studio starts on that file; `studio stop`, the idle timer or the end of the session save it, close it and reopen the file headless. Only the Studio this server started is ever touched.
- **Suspended between calls**: that Studio is suspended 0.25 s after the last call and resumed in milliseconds before the next one. On a 5000-part place: idle CPU 56-134 % of a core -> 0 %, RAM in use 2,182 MB -> 36 MB; one call every 3 s: CPU 60 % -> 8.9 %, RAM 2,066 MB -> 509 MB, latency 32 -> 34 ms. No Studio setting is changed.
- **Toolbox search without Studio** through Roblox's public Creator Store API: id, creator, free or price, votes, script count, triangles.
- **`insert`** (InsertService, falls back to the official `insert_asset`) and **`play`** (play or run, stop, falls back to `start_stop_play`). During a play test the Server side connects to the bridge too.
- **`run`**: Luau on the headless file with Lune, the changed place coming back as one undo step.
- **`place publish`** with an Open Cloud key (implemented to the documented API; not yet run against a live experience).
- **`exec` with `interruptible: true`**: every loop yields now and then, so a stuck loop can be cancelled.
- **Plugin loader**: the installed plugin is tiny and fetches the bridge from the server, so updating the server updates Studio without a restart.
- **`install`** copies the binary to a stable folder, installs the loader and registers with Claude Code; `install.bat` also writes a connector for other MCP clients and can add itself to Claude Desktop (with a backup).
- **`doctor`**, **`selftest`** (what this Studio allows: Luau, undo, scripts, ReflectionService, InsertService, playtests) and **`update-reflection`** (adds classes Studio knows and rbx-dom does not, saved for this program only).

### Faster

| | official Studio MCP | rust-roblox-mcp |
|---|---|---|
| Run Luau | 71-83 ms | 18 ms |
| Read a part | 48 ms | 18 ms |
| Hierarchy of Workspace | 48-65 ms | 17 ms |
| Read a script | 50 ms | 17 ms |
| Create 100 parts | 82 ms | 31 ms, one undo step |

### Security

- The bridge listens on 127.0.0.1 only and needs a per-user token (compared in constant time), the `X-Roblox-MCP` header, a local `Host` and no `Origin`; browsers cannot reach it.
- `--read-only` refuses every change, official tools included; `--exec off` refuses Luau.
- Studio rendering or other global settings are never changed. Child programs (Lune, StudioMCP) do not inherit this program's reflection database.

### Known limits

- A call to Studio costs one frame (16.7 ms). With no pauses between calls, suspending saves RAM but little CPU.
- Plugins cannot reach the network from a playtest's Client side, so Client work goes through the official tools.
- Only Windows was tested end to end.

## 0.1.0

- Rust MCP server with the plugin bridge, typed tools, `batch`, transactions and the official Studio MCP proxy. Not released.
