<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/wordmark.svg">
    <source media="(prefers-color-scheme: light)" srcset="docs/wordmark-light.svg">
    <img src="docs/wordmark.svg" alt="rust-roblox-mcp" width="560">
  </picture>
</p>

<p align="center"><b>Roblox Studio MCP, in Rust. Up to 4x faster calls, 100 operations in one frame, and a background Studio that uses 0 % CPU while your agent thinks.</b></p>

<p align="center">
  <a href="https://github.com/rodaxx03/rust-roblox-mcp/actions/workflows/ci.yml"><img src="https://github.com/rodaxx03/rust-roblox-mcp/actions/workflows/ci.yml/badge.svg" alt="ci"></a>
  <a href="https://github.com/rodaxx03/rust-roblox-mcp/releases"><img src="https://img.shields.io/badge/release-v0.2.0-ce412b" alt="release v0.2.0"></a>
  <img src="https://img.shields.io/badge/Roblox%20Studio-0.751-00a2ff" alt="Roblox Studio 0.751">
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078d4" alt="Windows 10 | 11">
  <img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="Apache-2.0">
</p>

- **21 fast tools** for the hierarchy, properties, scripts, Luau, assets, playtests and place files, so the agent rarely has to write Luau. `batch` runs up to 500 of them in one round trip and one undo step, all or nothing.
- **Every change is a transaction**: one undo step, rolled back if it fails, `exec` included; a timed-out call is cancelled.
- **Nothing from the official MCP is lost**: all ~50 official Studio MCP tools (screenshots, play, input, assets, AI generation, Open Cloud...) are proxied unchanged, the most used listed directly, `studio_id` filled in for you. 28 KB of tool list instead of ~150 KB.
- **Headless**: edit `.rbxl` / `.rbxlx` files without Studio, in under a millisecond per call; search the Toolbox; run Luau on the file with Lune.
- **You never open Studio**: when a tool needs the engine, a hidden Studio starts on your file, is **suspended 0.25 s after each call** (0 % CPU, 0 % GPU, 36 MB RAM) and resumed in milliseconds, then saved and closed when idle.
- **Safe by default**: localhost bridge with a per-user token, `--read-only`, `--exec off`. Updating the server updates the Studio plugin without a restart.
- Windows 10 and 11, Roblox Studio signed in. Headless works anywhere Rust builds.

## Speed

<p align="center"><img src="docs/speed.svg" width="760" alt="Run Luau 18 ms against 71-83 ms, read a part 18 ms against 48 ms, hierarchy 17 ms against 48-65 ms, read a script 17 ms against 50 ms, create 100 parts 31 ms against 82 ms"></p>

<p align="center"><img src="docs/efficiency.svg" width="760" alt="Idle background Studio: CPU 56-134 % to 0 %, RAM 2,182 MB to 36 MB. One call every 3 s: CPU 60 % to 8.9 %, RAM 2,066 MB to 509 MB, latency 32 to 34 ms"></p>

Measured against the official Studio MCP on the same Studio (Ryzen 5 5500U, Windows 11, Studio 0.751). Everything, including headless timings and how to reproduce it with the scripts in [`bench/`](bench), is in [docs/BENCHMARKS.md](docs/BENCHMARKS.md). A call to Studio costs one frame (16.7 ms); `batch` puts 200 operations in that frame.

## Install

**Windows, ready to use:** download `rust-roblox-mcp-0.2.0-windows.zip` from [Releases](https://github.com/rodaxx03/rust-roblox-mcp/releases), extract it and run `install.bat`. It installs the binary and the Studio plugin, registers with Claude Code, writes `roblox-mcp-connector.json` for any other MCP client (Cursor, VS Code, Windsurf...) and can add itself to Claude Desktop, keeping a backup of its config.

**From source:**

```sh
cargo build --release              # needs a C compiler for the headless feature (MSVC, or MinGW with the GNU toolchain)
target/release/rust-roblox-mcp install
```

Restart Roblox Studio once so it loads the plugin. Any MCP client: `{"mcpServers": {"roblox": {"command": "rust-roblox-mcp"}}}`. It can replace the `roblox-studio` entry, since it proxies it.

`rust-roblox-mcp doctor` checks the chain, `rust-roblox-mcp selftest` checks what your Studio lets the bridge do.

## Tools

| | |
|---|---|
| See | `tree` `find` `get` (`"*"` or `detail` for every property) `selection` `logs` `status` |
| Change | `set` (properties, attributes, tags, Pivot, Scale, Source) `create` (nested, bulk) `delete` `clone` `undo` |
| Code | `script` (read, write, edit, list) `grep` (plain or Lua patterns) `exec` (Luau as one transaction, `interruptible` loops) |
| Assets and tests | `toolbox` (Creator Store search, no Studio needed) `insert` `play` (play or run, stop) |
| Files | `place` (open, new, save, close, launch, publish) `run` (Luau on the file with Lune) `studio` (background Studio: start, stop, show, hide) |
| Many at once | `batch` |
| Everything else | every official Studio MCP tool, directly or through `official` / `official_tools` |

Values are compact JSON: `Vector3 [x,y,z]`, `Color3 "#rrggbb"`, `CFrame {pos, rot}`, `UDim2 [xs,xo,ys,yo]`, enums by name, instances as dotted paths (`Workspace.Map.Door`, a second `Door` is `Door#2`).

## Options

| Flag | Env | |
|---|---|---|
| `--official smart\|full\|lazy\|off` | `RRMCP_OFFICIAL` | How official tools are listed (default `smart`) |
| `--read-only` | `RRMCP_READ_ONLY` | Refuse anything that changes the place |
| `--exec on\|off` | `RRMCP_EXEC` | Allow running Luau (default on) |
| `--place <file>` | `RRMCP_PLACE` | Open a place file headless at startup |
| `--background-studio auto\|off` | `RRMCP_BACKGROUND_STUDIO` | Start a hidden Studio when a tool needs the engine |
| `--studio-freeze <secs>` | `RRMCP_STUDIO_FREEZE` | Suspend it this long after the last call (0.25; 0 = never) |
| `--studio-idle <min>` | `RRMCP_STUDIO_IDLE` | Save and close it after this idle time (10) |
| `--opencloud-key <key>` | `RRMCP_OPENCLOUD_KEY` | For `place publish` |

All options, and how every part works, are in the [guide](docs/GUIDE.md).

## Build

```sh
cargo build --release
cargo test                                   # 16 tests: headless engine, Lua patterns, reflection merge, MCP over stdio
cargo build --release --no-default-features  # without headless: no C compiler needed
```

[CHANGELOG](CHANGELOG.md) · [Contributing](.github/CONTRIBUTING.md) · [Security](SECURITY.md)

## License

Apache-2.0. Inspired by [rust-blender-mcp](https://github.com/EL4CTEO/rust-blender-mcp). Not affiliated with Roblox Corporation; Roblox and Roblox Studio are trademarks of Roblox Corporation.
