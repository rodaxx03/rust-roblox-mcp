# Security

rust-roblox-mcp runs a local HTTP bridge to Roblox Studio and can run Luau with plugin permissions, so security reports matter.

## Reporting

Please report vulnerabilities privately through **GitHub's private vulnerability reporting** (Security tab > Report a vulnerability) rather than in a public issue. Include what an attacker needs, what they can do, and steps to reproduce.

## What is in scope

- The bridge: it must only accept local, non-browser requests carrying the per-user token (`X-Roblox-MCP-Token`, `Host`, `Origin` checks).
- Running Luau (`exec`, `run`) when the server runs with `--read-only` or `--exec off`.
- Files the server writes or reads: place files, the token, the reflection database, Claude Desktop's config written by `install.bat`.
- The background Studio: only the process this server started may ever be hidden, suspended or closed.

## Out of scope

- What an MCP client asks the server to do with full permissions: Luau runs with plugin rights by design.
- Vulnerabilities in Roblox Studio or the official Studio MCP: report those to Roblox.
