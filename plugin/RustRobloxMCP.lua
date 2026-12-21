--!nocheck
-- rust-roblox-mcp loader. Installed by `rust-roblox-mcp install`.
-- It stays tiny on purpose: the bridge itself (all the ops) is fetched from
-- the local server and run here, so updating the server updates the plugin
-- without restarting Studio. Only localhost is contacted.

local PORT = 44755
local TOKEN = ""
local LOADER = "2"

local HttpService = game:GetService("HttpService")
local RunService = game:GetService("RunService")

local isEdit = RunService:IsEdit()
local enabled = plugin:GetSetting("RRMCP_enabled") ~= false
local alive = true
local core = nil
local tokenWarned = false

-- the server moves to the next port when its own is taken by another program
local CANDIDATES = {}
for _, host in ipairs({ "localhost", "127.0.0.1" }) do
	for p = PORT, PORT + 2 do
		CANDIDATES[#CANDIDATES + 1] = "http://" .. host .. ":" .. p
	end
end

if isEdit then
	pcall(function()
		local tb = plugin:CreateToolbar("Rust MCP")
		local btn = tb:CreateButton("RustRobloxMCP", "Toggle the rust-roblox-mcp bridge", "", "Rust MCP")
		btn.ClickableWhenViewportHidden = true
		btn:SetActive(enabled)
		btn.Click:Connect(function()
			enabled = not enabled
			plugin:SetSetting("RRMCP_enabled", enabled)
			btn:SetActive(enabled)
			print("[Rust MCP] bridge " .. (enabled and "on" or "off"))
		end)
	end)
end

local function fetchCore()
	for _, base in ipairs(CANDIDATES) do
		local ok, res = pcall(HttpService.RequestAsync, HttpService, {
			Url = base .. "/core",
			Method = "POST",
			Headers = { ["Content-Type"] = "application/json", ["X-Roblox-MCP"] = "loader-" .. LOADER, ["X-Roblox-MCP-Token"] = TOKEN },
			Body = "{}",
		})
		if ok and res.Success then
			local okj, data = pcall(HttpService.JSONDecode, HttpService, res.Body)
			if okj and type(data) == "table" and type(data.source) == "string" then
				return base, data
			end
		elseif ok and res.StatusCode == 403 and not tokenWarned then
			tokenWarned = true
			if isEdit then warn("[Rust MCP] the server rejected this plugin's token: run `rust-roblox-mcp install` again and restart Studio") end
		end
	end
	return nil
end

-- loadstring when Studio allows it (in playtests it exists but throws);
-- otherwise a ModuleScript
local function compile(src)
	if loadstring then
		local ok, fn = pcall(loadstring, src, "=RustRobloxMCP.core")
		if ok and fn then return fn end
	end
	local m = Instance.new("ModuleScript")
	m.Name = "RustRobloxMCP.core"
	m.Source = "return function(...)\n" .. src .. "\nend"
	local ok, f = pcall(require, m)
	m:Destroy()
	if ok then return f end
	return nil, f
end

local load
load = function(carry)
	if core then
		pcall(core.stop)
		core = nil
	end
	local backoff = 0.5
	while alive do
		if enabled then
			local base, data = fetchCore()
			if base then
				local fn, err = compile(data.source)
				if fn then
					local ok, c = pcall(fn, plugin, {
						PORT = PORT, TOKEN = TOKEN, BASE = base, LOADER = LOADER,
						VERSION = data.version, hash = data.hash, carry = carry,
						isEnabled = function() return enabled end,
						reload = function(pending) task.defer(load, pending) end,
					})
					if ok and type(c) == "table" then
						core = c
						return
					end
					warn("[Rust MCP] the bridge core failed to start: " .. tostring(c))
				else
					warn("[Rust MCP] the bridge core does not compile: " .. tostring(err))
				end
			end
		end
		task.wait(backoff)
		backoff = math.min(backoff * 2, 2)
	end
end

plugin.Unloading:Connect(function()
	alive = false
	if core then pcall(core.stop) end
end)

task.spawn(load)
