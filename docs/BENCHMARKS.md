# Benchmarks

All numbers were measured on one machine during development (December 2026). They are what this machine did, not guarantees: a different CPU, GPU, place or Studio version gives different numbers. Every table says how it was measured, and [Reproduce](#reproduce) has the scripts.

**Machine:** AMD Ryzen 5 5500U (6 cores, 12 threads), Radeon integrated graphics, 15.3 GB RAM, Windows 11 IoT Enterprise, Roblox Studio 0.751. CPU percentages are **of one core** (100 % = one full core; Task Manager shows the same load as about 1/12 of that).

## 1. Speed per call

Same Studio, same place, same MCP client. Official tools were called through this server's proxy (it adds well under 1 ms).

| Operation | Official Studio MCP | rust-roblox-mcp |
|---|---|---|
| Run `return 1` | `execute_luau` 71-83 ms | `exec` 18 ms |
| Read a part | `inspect_instance` 48 ms, 600 chars | `get` 18 ms, 220 chars |
| Hierarchy of Workspace | `search_game_tree` 48-65 ms, 390 chars | `tree` 17 ms, 82 chars |
| Read a script | `script_read` 50 ms | `script` 17 ms |
| 100 operations | 100 calls | one `batch`: 18 ms |
| 100 new parts | `execute_luau` with a hand-written loop, 82 ms | `create` with items, 31 ms, one undo step |
| Tool list in context | ~150 KB | 28 KB (`smart`), 13 KB (`lazy`) |

A bridge round trip is bound by Studio's frame: about 16.7 ms at 60 fps, whatever the work. `rust-roblox-mcp bench 200`: 200 round trips at 16.66 ms each; 200 operations in one batch: 17.8 ms.

### Headless (no Studio)

On a place file, in-process (rbx-dom):

| Operation | Time |
|---|---|
| typical `get` / `set` / `script` call | 0.2-0.7 ms |
| create 5,000 parts in one call | 119 ms |
| change 1,000 parts in one call | 69 ms |
| save 5,000-part place (.rbxl) | 10 ms |
| reopen it | 39 ms |
| server start to `initialize` reply | 23 ms (`--official off`) |

## 2. CPU and RAM of Studio

Hidden background Studio on a 5000-part place (`Big.rbxl`).

### Idle

| State | CPU (of one core) | GPU | RAM in use (working set) | Private bytes |
|---|---|---|---|---|
| visible or hidden, running | 56-134 % | 7-14 % | 2,182 MB | 2,438 MB |
| suspended by rust-roblox-mcp | **0 %** | **0 %** | **35-36 MB** | ~2,4 GB (reserved, paged out) |

### Working

| Load | CPU | GPU | RAM in use |
|---|---|---|---|
| continuous calls, never trimmed | 90-110 % | 13-14 % | ~2,05 GB |
| continuous calls, after one trim | 75-100 % | ~13 % | 0.2-0.6 GB |
| one heavy Luau command | 100 % (Luau runs on one thread) while it runs | | |

### Agent-like load: one call at a time, with pauses

`bench/agent-load.py` sends get / exec / set / find in turn, one call every *gap* seconds for 55-60 s, through a second MCP process (relay), while `bench/cpu-window.ps1` samples Studio.

| One call every | no suspend | suspend after 1 s | **suspend after 0.25 s (default)** |
|---|---|---|---|
| 3 s | CPU 60 %, RAM 2,066 MB, 32 / 35 ms | CPU 28.4 %, RAM 213 MB, 32 / 130 ms | **CPU 8.9 %, RAM 509 MB, 34 / 41 ms** |
| 1 s | about 70 % | CPU 71 %, RAM 306 MB, 34 / 63 ms | CPU 31.7 %, RAM 542 MB, 33 / 38 ms |
| 0.3 s | 90-110 % | CPU 63.8 %, RAM 409 MB, 33 / 36 ms | CPU 75.4 %, RAM 594 MB, 33 / 36 ms |

Latency is median / p90 per call, measured by the client. With pauses of a few seconds (an agent thinking between calls), CPU drops by about 85 % and RAM by about 75 % with no latency cost. With no real pauses, the saving is RAM only.

Resuming after a 5-minute suspension: edits, undo, screenshots, official tools and inserting assets from Roblox all worked; calls were back at 16.6 ms.

### What was tried and rejected

| Technique | Result |
|---|---|
| Windows efficiency mode (EcoQoS) | calls 38 ms instead of 17, Luau 8 % slower, no CPU saved |
| Lower render quality / frame rate manager | less GPU, but global persisted Studio settings that also change your own Studio and screenshots |
| `RunService:Set3dRenderingEnabled(false)` | not allowed for plugins |
| Camera pointed at empty space | 100 % -> 85 % CPU only, one call stalled 13.7 s, camera is saved in the place |
| Trim memory on every call | refaults cost up to 1 s |
| Minimized instead of hidden | 25.7 ms per call instead of 16.7 |

## Reproduce

Requirements: Windows, Roblox Studio signed in, Python 3, the plugin installed (`rust-roblox-mcp install`).

```powershell
# speed of the bridge (Studio open with the plugin)
rust-roblox-mcp bench 200

# a hidden background Studio on your place, kept running
rust-roblox-mcp --studio-idle 0          # then call: studio {"action":"start","path":"C:/path/Big.rbxl"}

# agent-like load through a second server process: gap 3 s for 55 s
python bench/agent-load.py rust-roblox-mcp.exe 3 55

# meanwhile, sample Studio for 55 s (find its PID in Task Manager or with `studio status`)
powershell -ExecutionPolicy Bypass -File bench/cpu-window.ps1 -ProcId <studio pid> -Seconds 55

# a quick snapshot: CPU, working set, private bytes and GPU over 10 s
powershell -ExecutionPolicy Bypass -File bench/measure-process.ps1 -ProcId <studio pid> -Seconds 10
```

Compare `--studio-freeze 0` (never suspend) with the default `0.25`.
