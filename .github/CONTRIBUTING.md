# Contributing

Thanks for helping. rust-roblox-mcp is small on purpose: a thin Luau bridge in Studio, everything else in Rust.

## Before you start

- Open an issue first for anything bigger than a fix, so we agree on the shape before you write it.
- Speed and footprint are the point of this project. A change that makes calls slower, or Studio heavier, needs numbers that say why it is worth it ([docs/BENCHMARKS.md](../docs/BENCHMARKS.md) shows how to measure).
- Never add anything that patches or injects into Roblox Studio, changes Studio's global settings behind the user's back, or uses account cookies or sessions. These are hard limits.

## Building and testing

```sh
cargo build --release
cargo test --locked
cargo build --release --locked --no-default-features   # without headless
```

Changes to the plugin (`plugin/core.lua`) are served to Studio by the server: build, run the new binary, and the open Studio picks the new code up at its next poll. `rust-roblox-mcp selftest` checks a live Studio.

## Pull requests

- One change per pull request, with a test when it can be tested without Studio (headless and MCP-level tests live in `src/headless.rs` and `tests/mcp.rs`).
- Add a line under a new top section of [CHANGELOG.md](../CHANGELOG.md).
- Say how you tested it, including what you ran in Studio.

By contributing you agree that your work is licensed under Apache-2.0.
