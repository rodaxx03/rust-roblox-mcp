@echo off
setlocal EnableExtensions
title rust-roblox-mcp installer
cd /d "%~dp0"

echo.
echo  rust-roblox-mcp installer
echo  ==========================
echo.

if not exist "rust-roblox-mcp.exe" (
  echo  [!!] rust-roblox-mcp.exe was not found next to this file.
  echo       Extract the whole ZIP first, then run install.bat again.
  pause
  exit /b 1
)

rem 1. Binary, Studio plugin, Claude Code registration (if Claude Code is installed).
rem    Pass --no-register to skip Claude Code: install.bat --no-register
"%~dp0rust-roblox-mcp.exe" install %*
if errorlevel 1 (
  echo.
  echo  [!!] Install failed. See the messages above.
  pause
  exit /b 1
)

set "EXE=%LOCALAPPDATA%\rust-roblox-mcp\bin\rust-roblox-mcp.exe"

rem 2. Connector file with this computer's path, for any MCP client.
powershell -NoProfile -ExecutionPolicy Bypass -Command ^
  "$exe = $env:EXE;" ^
  "$cfg = [ordered]@{ mcpServers = [ordered]@{ roblox = [ordered]@{ command = $exe; args = @() } } };" ^
  "[IO.File]::WriteAllText((Join-Path '%~dp0' 'roblox-mcp-connector.json'), ($cfg | ConvertTo-Json -Depth 5), (New-Object Text.UTF8Encoding $false))"
echo  [ok] connector: %~dp0roblox-mcp-connector.json

rem 3. Optional: add it to Claude Desktop (a backup of the old config is kept).
set "DESKTOP=%APPDATA%\Claude\claude_desktop_config.json"
echo.
choice /C YN /N /M "  Add the connector to Claude Desktop too? [Y/N] "
if errorlevel 2 goto :skipdesktop
powershell -NoProfile -ExecutionPolicy Bypass -Command ^
  "$p = $env:DESKTOP; $exe = $env:EXE;" ^
  "New-Item -ItemType Directory -Force -Path (Split-Path $p) | Out-Null;" ^
  "if (Test-Path $p) { Copy-Item $p ($p + '.bak') -Force; $j = [IO.File]::ReadAllText($p) | ConvertFrom-Json } else { $j = [pscustomobject]@{} };" ^
  "if (-not $j.PSObject.Properties['mcpServers']) { $j | Add-Member -NotePropertyName mcpServers -NotePropertyValue ([pscustomobject]@{}) };" ^
  "$entry = [pscustomobject]@{ command = $exe; args = @() };" ^
  "if ($j.mcpServers.PSObject.Properties['roblox']) { $j.mcpServers.roblox = $entry } else { $j.mcpServers | Add-Member -NotePropertyName roblox -NotePropertyValue $entry };" ^
  "[IO.File]::WriteAllText($p, ($j | ConvertTo-Json -Depth 10), (New-Object Text.UTF8Encoding $false))"
if errorlevel 1 (
  echo  [!!] Could not update Claude Desktop's config.
) else (
  echo  [ok] Claude Desktop: added "roblox" ^(backup: claude_desktop_config.json.bak^). Restart Claude Desktop.
)
:skipdesktop

echo.
echo  Next:
echo   1. Restart Roblox Studio once, so it loads the plugin. If it asks to allow
echo      localhost, allow it. Later updates reach Studio without a restart.
echo   2. Other AI apps (Cursor, VS Code, Windsurf, ...): use roblox-mcp-connector.json.
echo   3. Check everything:  "%EXE%" doctor
echo.
pause
