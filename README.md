# rust-roblox-mcp

**Roblox Studio MCP in Rust: typed, batched, transactional tools over a local bridge, plus every tool of the official Studio MCP.**

Inspired by [rust-blender-mcp](https://github.com/EL4CTEO/rust-blender-mcp), rebuilt for Roblox Studio.

- **21 fast tools** (`tree` `find` `get` `set` `create` `delete` `clone` `script` `grep` `exec` `logs` `undo` `selection` `batch` `toolbox` `insert` `play` `place` `run` `studio` `status`): one local round trip each, compact JSON, no `studio_id` dance.
- **Headless**: `place open` / `place new` loads a `.rbxl` / `.rbxlx` file straight into the server (Rust, [rbx-dom](https://github.com/rojo-rbx/rbx-dom)) and the same tools edit it **without Studio**, in well under a millisecond per call; `place save` writes it, `place launch` opens it in Studio.
- **You never open Studio**: work on a place file headless, and when a tool needs the engine (`exec`, playtests, screenshots, inserting assets, AI generation...) a **hidden Studio starts on the same file by itself**, runs at full speed, and is saved and closed again when idle, leaving the file headless.
- **`batch`** runs up to 500 calls in one round trip and **one undo step**, all or nothing.
- **Every change is a transaction**: one `ChangeHistoryService` step, rolled back if it fails, `exec` included.
- **Nothing from the official MCP is lost**: the official `StudioMCP` runs as a child process and every one of its tools (screenshots, play/stop, input, assets, AI mesh/material/texture/avatar/animation/scene generation, places, skills, permissions, Open Cloud ...) is proxied with its name, schema and result unchanged.
- **Less context**: in the default `smart` mode the five official tools agents use most (screenshots, play/stop, studio state, asset search and insert) are listed directly with trimmed schemas, and the other ~45 sit behind `official` / `official_tools`: 28 KB of tool list instead of ~150 KB (`lazy`: 13 KB; `full`: all of them).
- One native binary, starts in milliseconds. The official server starts on first use (its tool list comes from Studio's own cache meanwhile) and stops again after 10 idle minutes.
- **No Studio restart for updates**: the installed plugin is a small loader; the bridge code comes from the server, so a new server version reaches Studio at its next poll.
- `--read-only` and `--exec off` for safe sessions. Several MCP clients can share one Studio: the second server relays through the first.

## How it is faster

The official Studio MCP is already a native program, so the gain does not come from "Rust instead of X". It comes from doing less per call:

| | official Studio MCP | rust-roblox-mcp |
|---|---|---|
| Change 100 parts | 100 tool calls (or one hand-written `execute_luau`) | 1 `batch` or 1 `set` with `paths` |
| Undo / failure | each call separate | one undo step, rolled back on error |
| Tool schemas in context | ~50 tools, ~150 KB | 15 small tools + 2 proxy tools |
| Targeting Studio | `studio_id` + `datamodel_type` on each call | default Edit session; `studio: "Server"` when needed |
| Output | verbose JSON | compact text/JSON (`Name [Class] +N` trees, `#rrggbb`, `[x,y,z]`) |

Each fast call is one HTTP request on localhost: the plugin long-polls, and every poll carries the results of the commands it just ran.

### Measured

Same Studio, same place, same MCP client, Windows 11. Official tools were called through this server's proxy (it adds well under 1 ms).

| | official Studio MCP | rust-roblox-mcp |
|---|---|---|
| Run `return 1` | `execute_luau` 71-83 ms | `exec` 18 ms |
| Read a part | `inspect_instance` 48 ms, 600 chars | `get` 18 ms, 220 chars |
| Hierarchy of Workspace | `search_game_tree` 48-65 ms, 390 chars | `tree` 17 ms, 82 chars |
| Read a script | `script_read` 50 ms | `script` 17 ms |
| 100 operations | 100 calls | one `batch`: 18 ms |
| 100 new parts | `execute_luau` with a hand-written loop, 82 ms | `create` with items, 31 ms, one undo step |
| Server start to `initialize` reply | | 23 ms (`--official off`), 130 ms with the official proxy |
| `tools/list` | ~150 KB | 12.7 KB (`lazy`) |

A bridge round trip is bound by Studio's frame: about 16.7 ms at 60 fps, whatever the work. That is why `batch` matters: 200 operations still take one frame. Reproduce with `rust-roblox-mcp bench 200` while Studio is open.

## Headless place files

No Studio needed: the server reads and writes place files itself, with Roblox's reflection database for property types, defaults, enums and class checks.

```json
{"tool": "place", "args": {"action": "new", "path": "C:/games/Arena.rbxl"}}
{"tool": "create", "args": {"class": "Model", "name": "Tower", "props": {"Pivot": {"pos": [0,10,0], "rot": [0,45,0]}},
  "children": [{"class": "Part", "name": "Base", "props": {"Size": [10,2,10], "Anchored": true, "BrickColor": "Bright red"}}]}}
{"tool": "script", "args": {"action": "write", "path": "ServerScriptService.Systems.Combat", "class": "Script", "source": "print('hi')"}}
{"tool": "place", "args": {"action": "save"}}
{"tool": "place", "args": {"action": "launch"}}
```

- While a file is open it is the default target of `tree` `find` `get` `set` `create` `delete` `clone` `script` `grep` `undo` `batch`; pass `studio: "Edit"` to reach Studio meanwhile, or `studio: "file"` to be explicit. `--place <file>` opens one at startup.
- Same JSON in and out as in Studio, the same transactions (snapshot, rolled back on error, 30 undo steps) and the same paths. Missing folders are created for new scripts.
- Values the file format stores differently are translated as Studio does: `Position` / `Orientation` / `Pivot` go through `CFrame` (models move all their parts and keep `WorldPivot`), `BrickColor` migrates to `Color`, legacy `Font` to `FontFace`. Properties a place file never stores are refused instead of silently lost.
- `save` is atomic (temp file, then rename); `save` with `path` converts between binary `.rbxl` and XML `.rbxlx`. `open`, `new` and `close` refuse to drop unsaved changes unless `force`.
- `Scale` on a model works headless like `ScaleTo` (parts, attachments, joints, meshes, particles, lights, fire/smoke, beams, hip height, about the pivot), and `grep` with `regex` uses a port of Lua's own pattern matcher, so it finds what `string.find` finds in Studio.
- No engine runs headless, so `exec`, `logs` and screenshots need Studio (`place launch`).

Measured on the same machine: create 5000 parts in one call 119 ms, change 1000 of them 69 ms, save 10 ms, reopen 39 ms, a typical `get` / `set` / `script` call 0.2-0.7 ms. A place built headless and opened in Studio reads back identical positions, rotations, colours, fonts, attributes, tags, pivots and scripts.

## Studio in the background

Open a place file headless (`place open` / `place new`) and keep working: tools that need the engine start Roblox Studio on that file with its windows hidden, and everything then goes to it.

```
place open C:/games/Arena.rbxl      headless, no Studio: edits take well under 1 ms
exec "return #workspace:GetChildren()"
   -> saves the file, starts a hidden Studio on it (about 15-20 s the first time), runs there
screen_capture ...                  works hidden; set / get / exec now go to that Studio (about 17 ms)
studio stop                         (or 10 idle minutes) saves, closes Studio, reopens the file headless
```

- Measured with the window hidden: bridge calls 16.7 ms (the same as a visible Studio), screenshots work. Minimized is slower (about 26 ms per call).
- `studio` tool: `start` (any `.rbxl`/`.rbxlx`, default the headless file), `stop` (saves first; `save: false` discards), `show` / `hide` / `minimize` to look at it, `status`.
- Only the Studio this server started is ever hidden or closed; a Studio you opened yourself is used as it is and never touched. A place already open in a Studio (it has a `.lock`) is not opened twice.
- Closing is safe: save with the official `save_place`, `close_place`, then end the process; the lock file goes away. If saving fails, Studio is left running instead of losing work. When the MCP client goes away the same happens; if the server is killed outright, the next start shows that hidden Studio again instead of leaving it invisible.
- Dialogs Studio opens later are not hidden, so a prompt never waits unseen.

### Frozen between calls

A hidden Studio still runs its frame loop: on a 5000-part place it used 56-134 % of a CPU core, 7-14 % GPU and 2.2 GB of RAM while doing nothing, and an agent spends most of its time thinking between calls. So, like Blender's background mode, which never runs a loop it does not need, the server **suspends Studio 0.25 s after the last call** and resumes it (in a few ms) before the next one: from this server, a relay, or an official tool. After 20 s suspended it also hands its working set back to Windows (kept compressed or on standby); afterwards Studio only pulls back the memory it really touches.

Measured on this machine, 5000-part place, hidden Studio, an agent-like load of one call (get / exec / set / find) at a time for 55-60 s:

| One call every | no suspend | suspend after 0.25 s |
|---|---|---|
| 3 s | CPU 60 %, RAM 2,066 MB, 32 / 35 ms (median / p90) | **CPU 8.9 %, RAM 509 MB, 34 / 41 ms** |
| 1 s | (about 70 % CPU) | CPU 31.7 %, RAM 542 MB, 33 / 38 ms |
| 0.3 s (no real pauses) | (90-110 % CPU) | CPU 75 %, RAM 594 MB, 33 / 36 ms |
| idle | CPU 56-134 %, GPU 7-14 %, RAM 2.2 GB | **CPU 0 %, GPU 0 %, RAM 35 MB** |

While Studio works it runs exactly as usual: no setting is changed and nothing is lowered. It is never suspended while a command, an official tool, a start, save or stop is in progress, during a playtest (game time would stop), while it is still starting, or while its window is shown. After 5 minutes suspended, edits, undo, screenshots, official tools and inserting assets from Roblox (so its sign-in stays valid) all worked. `--studio-freeze <secs>` (0.25; 0 = never) and `--studio-trim <secs>` (20) tune it. Private (committed) memory stays reserved: Windows may page it out, it is not freed.

What Studio cannot do like Blender's `-b`: it always creates its window, GPU device and render loop (there is no documented headless switch, and plugins may not turn 3D rendering off), and its settings are global per Windows user. Running it less, as above, is the lever that is left.

Tried and rejected, because they cost speed, features or the user's own settings: Windows efficiency mode (calls 38 ms instead of 17, Luau 8 % slower, no CPU saved); lowering render quality or the frame rate manager (global, persisted Studio settings that also change your own Studio and screenshots); turning off 3D rendering (not allowed for plugins); pointing the camera at empty space (only 15 % less CPU, one call stalled 13.7 s, and the camera is saved in the place); trimming memory on every call (refaults cost up to a second); FFlag overrides and removing built-in plugins (unsupported changes to Studio).

## Install

**Windows, ready to use:** download `rust-roblox-mcp-<version>-windows.zip` from the [Releases](../../releases) page, extract it and run `install.bat` (it installs the binary and the Studio plugin, registers with Claude Code, writes `roblox-mcp-connector.json` for other MCP clients and can add itself to Claude Desktop). The same files are in [`packaging/windows`](packaging/windows).

**From source:**

```sh
cargo install --path .          # or: cargo build --release
                                # needs a C compiler (rbx-dom uses zstd): MSVC Build Tools,
                                # or MinGW (e.g. WinLibs) with the stable-x86_64-pc-windows-gnu toolchain.
                                # On Windows keep the target path short (CARGO_TARGET_DIR=C:\t) if the checkout is deep
rust-roblox-mcp install         # copies itself to a stable folder, installs the plugin loader,
                                # registers with Claude Code (--no-register to skip)
```

Restart Studio once so it loads the loader; after that, updating the server updates Studio without a restart (only a new loader, which is rare, needs one; `doctor` says when). If Studio asks whether the plugin may reach `localhost`, allow it. A **Rust MCP** toolbar button turns the bridge on and off.

`rust-roblox-mcp selftest` checks what this Studio lets the bridge do (Luau, undo, script editing, ReflectionService, InsertService, playtests), the official server and headless files. Run it after a Studio update.

Any other client: `{"mcpServers": {"roblox": {"command": "rust-roblox-mcp"}}}`.
Because the official tools are proxied, this entry can replace the `roblox-studio` one.

`rust-roblox-mcp doctor` checks the plugin, the port, connected Studios and the official server.

## Tools

| | |
|---|---|
| See | `tree` (indented hierarchy) `find` (class / name / tag / attribute) `get` (properties, `"*"` for all) `selection` `logs` |
| Change | `set` (properties, attributes, tags, Pivot, Scale, Source) `create` (nested, bulk) `delete` `clone` (count + offset) `undo` |
| Code | `script` (read / write / edit / list) `grep` (all scripts, plain or Lua pattern) `exec` (Luau as one transaction) |
| Assets and tests | `toolbox` (search the Creator Store without Studio) `insert` (InsertService, falls back to the official insert_asset) `play` (start play or run, stop; falls back to start_stop_play) |
| Many at once | `batch` |
| Files | `place` (open / new / save / close / status / launch / publish): headless editing without Studio; `run`: Luau on the file with [Lune](https://lune-org.github.io/docs) |
| Everything else | every official Studio MCP tool: the most used ones directly, the rest through `official` / `official_tools` (`smart`, default), or all directly (`full`) |

Values are compact JSON: `Vector3 [x,y,z]`, `Color3 "#rrggbb"`, `CFrame {pos:[...], rot:[deg...]}`, `UDim2 [xs,xo,ys,yo]`, enums and BrickColors by name, instances as dotted paths (`Workspace.Map.Door`; escape dots in names as `\.` or `["a.b"]`).

```json
{"tool": "batch", "args": {"ops": [
  {"tool": "create", "args": {"class": "Model", "name": "Tower", "children": [
    {"class": "Part", "name": "Base", "props": {"Size": [10,2,10], "Anchored": true, "Color": "#6b5b4b"}}]}},
  {"tool": "set", "args": {"path": "Workspace.Tower", "props": {"Pivot": [0,1,0], "@Level": 1, "$tags": ["Building"]}}},
  {"tool": "script", "args": {"action": "write", "path": "ServerScriptService.Tower", "class": "Script",
    "source": "print('tower ready')"}}
]}}
```

## Options

| Flag | Env | |
|---|---|---|
| `--port <n>` | `RRMCP_PORT` | Bridge port on localhost (44755). Reinstall the plugin after changing it. |
| `--official smart\|full\|lazy\|off` | `RRMCP_OFFICIAL` | How official tools are exposed (default `smart`) |
| `--official-idle <min>` | `RRMCP_OFFICIAL_IDLE` | Stop the official server after this idle time (10; 0 = never) |
| `--official-cmd <path>` | `RRMCP_OFFICIAL_CMD` | Official `StudioMCP` executable (auto-detected in Studio's Versions folders) |
| `--read-only` | `RRMCP_READ_ONLY` | Refuse anything that changes the place (official tools included) |
| `--exec on\|off` | `RRMCP_EXEC` | Allow running Luau (default on) |
| `--timeout <s>` | `RRMCP_TIMEOUT` | Default per-call timeout (30 s; `exec`, `batch`, `grep` at least 120 s) |
| `--place <file>` | `RRMCP_PLACE` | Open this `.rbxl` / `.rbxlx` headless at startup (no Studio needed) |
| `--lune <path>` | `RRMCP_LUNE` | Lune executable for `run` (default: `lune` on PATH) |
| `--opencloud-key <key>` | `RRMCP_OPENCLOUD_KEY` | Open Cloud API key with place publishing access, for `place publish` |
| `--background-studio auto\|off` | `RRMCP_BACKGROUND_STUDIO` | Start a hidden Studio when a tool needs the engine (default `auto`) |
| `--studio-idle <min>` | `RRMCP_STUDIO_IDLE` | Save and close that Studio after this idle time (10; 0 = never) |
| `--studio-window hidden\|minimized\|visible` | `RRMCP_STUDIO_WINDOW` | How it starts (default `hidden`) |
| `--studio-freeze <secs>` | `RRMCP_STUDIO_FREEZE` | Suspend that Studio this long after the last call (0.25; 0 = never) |
| `--studio-trim <secs>` | `RRMCP_STUDIO_TRIM` | Once suspended this long, also hand its memory back (20) |
| `--no-register` | | `install` only: do not register with Claude Code |

The bridge uses the first free port of 44755-44757; a port held by another program is skipped, and the loader looks on all three.

## Paths, values and calls

- Paths are dotted from `game`: `Workspace.Map.Door`. Dots in names are escaped (`\.` or `["a.b"]`). When siblings share a name, the second is `Door#2`, the third `Door#3`: every path the tools print points at exactly one instance. A name that matches only by case is accepted when it is unambiguous, and refused when several children differ only by case.
- Numbers keep 6 decimals; a colour is `#rrggbb` only when that is exact, otherwise `[r,g,b]` floats. `set` with the value a property already has writes nothing, so reading and writing back never drifts.
- `get` also reports `childClasses`, e.g. `{"Part": 4, "Script": 1}`.
- The plugin runs commands in order on a worker, while it keeps listening. When a call times out the server asks Studio to cancel it: a queued command is dropped, a running one stops at its next yield (`task.wait`, a yielding API) and its undo recording is rolled back. Code that never yields can be made cancellable with `exec` `interruptible: true`: every loop body then yields briefly now and then (experimental; code that may not yield, such as a `table.sort` comparator, errors).
- `exec` uses `loadstring`; where Studio refuses it (it does in playtests), it compiles the code as a ModuleScript instead (same results and output capture). `get` with `detail: true` adds every property, the debug id and the full name.
- Official tools get `studio_id` and `datamodel_type` (Edit) filled in when left out: with one Studio open, or with several when the bridge's place identifies one. The `official` tool lists every other official tool with its parameters, so a full schema is rarely needed. Answers that do not change in a session (best practices, skills) are cached.
- Elicitation, sampling and roots requests of the official server are passed to your MCP client (when it supports them), and its progress and log notifications reach the client too.

## Security

- The bridge listens on 127.0.0.1 only (the plugin uses `localhost`, because Studio refuses requests to literal private IP addresses).
- Every request needs a per-user secret token: created on first use in `%LOCALAPPDATA%\rust-roblox-mcp\token` (`~/.rust-roblox-mcp/token` elsewhere; `RRMCP_TOKEN` overrides), written into the plugin by `install`, compared in constant time. Other programs on the machine cannot drive Studio without it; `doctor` reports a plugin with a stale token.
- Requests also need the `X-Roblox-MCP` header, a local `Host` and no `Origin`, so web pages cannot reach the bridge even through DNS rebinding.
- `exec` runs Luau with plugin permissions: use `--exec off` or `--read-only` when you do not trust the client.

## Playtests

`play` starts a playtest from the Edit session (`mode: "play"`, server and client like F5, or `"run"`, server only like F8) and stops it. During a play test the plugin also connects from the **Server** datamodel, so every fast tool works there with `studio: "Server"` at bridge speed. Roblox does not let plugins reach the network from the **Client** datamodel, so `exec` and `logs` with `studio: "Client"` go through the official tools automatically (about 1.7 s instead of 20 ms).

## Headless extras

- `run` executes Luau on the open place file with [Lune](https://lune-org.github.io/docs) (installed separately): `game`, `workspace`, `Instance`, `Vector3`, `CFrame` ... are there as in Studio; the changed place comes back as one undo step, and a failing run leaves the place unchanged. Lune's API is not the whole engine: no physics, no running game.
- `toolbox` searches the Creator Store through Roblox's public Toolbox API, so it works headless and without Studio (Model, MeshPart, Decal, Audio, Video, Plugin, FontFamily): id, name, creator, free or price, votes, scripts, triangles. Adding a result to a place still needs Studio (`insert`): Roblox only delivers asset files to an authenticated Studio or account, and this tool never uses account cookies.
- `place publish` uploads the open place with Open Cloud (`--opencloud-key`, a key with place publishing access): `versionType` `Saved` keeps it private, `Published` makes it live. The key goes to curl through a header file, never the command line.
- `rust-roblox-mcp update-reflection` reads the classes, properties and enums of the open Studio and adds those the bundled rbx-dom data lacks, so headless knows new Roblox features before rbx-dom ships them. It is saved in rust-roblox-mcp's own folder and used by this program only: the shared `.rbxreflection` file other rbx-dom tools (Rojo, Lune) read is left alone.

## Limits that stay

These come with the design, not with missing work:

- A bridge call costs one Studio frame (about 16.7 ms at 60 fps); a slow or throttled Studio is slower. Use `batch`.
- Official tools are proxied, not reimplemented: they run at the official server's speed (screenshots, video, input, AI generation, Open Cloud calls); its process now runs only while it is used.
- Plugins cannot reach the network from a playtest's Client datamodel, so Client work goes through the official tools.
- `place publish` is implemented to Roblox's documented Open Cloud API but was not run against a real experience here (it needs your key and would change your place).
- The fast tools need the plugin; Studio loads the small loader once (one restart after the first install).
- Headless works on local files only (no published places or Team Create), runs no scripts or physics, edits terrain, unions and meshes only as opaque data, and knows the classes of its bundled reflection database (rebuild with newer rbx-dom crates for new ones). Pivots of models without a stored pivot use the parts' bounding box.
- Only Windows was tested end to end; the macOS paths follow Roblox's documented layout but are untested.

## Development

```sh
cargo test                     # unit tests (headless engine, Lua patterns, reflection merge, loop ticks) and MCP integration tests
cargo build --release --no-default-features   # without headless: no C compiler needed, ~1 MB
```

## Layout

```
src/main.rs      entry, subcommands
src/mcp.rs       MCP stdio JSON-RPC loop (each tool call on its own thread)
src/tools.rs     tool schemas and dispatch
src/bridge.rs    long-poll HTTP bridge to the plugin, relay between servers
src/official.rs  child-process proxy to the official StudioMCP
src/headless.rs  headless place files: the same ops on rbx-dom, transactions, undo
src/luapat.rs    Lua string patterns (port of lstrlib.c) for headless grep
src/auth.rs      the per-user bridge token
src/reflect.rs   update-reflection: merge Studio's class data into rbx-dom's
src/luau_tick.rs exec interruptible: adds a yield check to every loop
src/runners.rs   Lune (run), Open Cloud (place publish), Toolbox search
src/studio.rs    background Studio: process, hidden windows, clean stop
src/setup.rs     install, uninstall, doctor, bench
plugin/RustRobloxMCP.lua   the installed loader plugin (tiny; rarely changes)
plugin/core.lua            the bridge itself, served to the loader by the server
```

## License

Apache-2.0. Not affiliated with Roblox Corporation; Roblox and Roblox Studio are trademarks of Roblox Corporation.
