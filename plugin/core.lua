--!nocheck
-- rust-roblox-mcp bridge core. Served by the server and run by the small
-- loader plugin, so updating the server updates this code without
-- restarting Studio. One long-poll HTTP loop to localhost: each poll carries
-- the results of the previous commands and returns the next ones.

local plugin, CFG = ...
local PORT = CFG.PORT
local TOKEN = CFG.TOKEN
local VERSION = CFG.VERSION or "?"
local running = true -- false once this core is stopped or replaced

local HttpService = game:GetService("HttpService")
local RunService = game:GetService("RunService")
local CHS = game:GetService("ChangeHistoryService")
local LogService = game:GetService("LogService")
local CollectionService = game:GetService("CollectionService")
local Selection = game:GetService("Selection")
local SES = game:GetService("ScriptEditorService")

local BASE = CFG.BASE
local SID = string.lower(string.sub(HttpService:GenerateGUID(false), 1, 8))

local function dmKind()
	if RunService:IsEdit() then return "Edit" end
	if RunService:IsClient() and not RunService:IsServer() then return "Client" end
	return "Server"
end
local DM = dmKind()

----------------------------------------------------------------------------
-- Output log ring buffer
----------------------------------------------------------------------------
local LOG, LOG_SEQ, LOG_MAX = {}, 0, 2000
local LEVEL = {
	[Enum.MessageType.MessageOutput] = "I",
	[Enum.MessageType.MessageInfo] = "I",
	[Enum.MessageType.MessageWarning] = "W",
	[Enum.MessageType.MessageError] = "E",
}
local function pushLog(msg, mt)
	LOG_SEQ += 1
	LOG[#LOG + 1] = { s = LOG_SEQ, l = LEVEL[mt] or "I", m = msg }
	if #LOG > LOG_MAX + 256 then
		LOG = table.move(LOG, 257, #LOG, 1, table.create(LOG_MAX))
	end
end
pcall(function()
	for _, e in ipairs(LogService:GetLogHistory()) do pushLog(e.message, e.messageType) end
end)
local logConn = LogService.MessageOut:Connect(pushLog)

----------------------------------------------------------------------------
-- Paths
----------------------------------------------------------------------------
local function esc(name)
	return (string.gsub(name, "%.", "\\."))
end

local function pathOf(inst)
	if inst == nil then return nil end
	if inst == game then return "game" end
	local parts, cur = {}, inst
	while cur and cur ~= game do
		local seg = esc(cur.Name)
		local parent = cur.Parent
		-- a later sibling with the same name gets #k, so every path is unique
		if parent and parent:FindFirstChild(cur.Name) ~= cur then
			local k = 0
			for _, c in ipairs(parent:GetChildren()) do
				if c.Name == cur.Name then
					k += 1
					if c == cur then break end
				end
			end
			seg ..= "#" .. k
		end
		parts[#parts + 1] = seg
		cur = parent
	end
	if cur == nil then parts[#parts + 1] = "<nil>" end
	local n = #parts
	for i = 1, math.floor(n / 2) do parts[i], parts[n - i + 1] = parts[n - i + 1], parts[i] end
	return table.concat(parts, ".")
end

-- "A.B.C", "A.B\.dotted", 'A["x.y"].C'
local function splitPath(p)
	local segs, buf, i, n = {}, {}, 1, #p
	while i <= n do
		local c = string.sub(p, i, i)
		local handled = false
		if c == "\\" and i < n then
			buf[#buf + 1] = string.sub(p, i + 1, i + 1)
			i += 2
			handled = true
		elseif c == "." then
			if #buf > 0 then segs[#segs + 1] = table.concat(buf) end
			buf = {}
			i += 1
			handled = true
		elseif c == "[" then
			local q = string.sub(p, i + 1, i + 1)
			if q == '"' or q == "'" then
				local close = string.find(p, q .. "]", i + 2, true)
				if close then
					if #buf > 0 then segs[#segs + 1] = table.concat(buf) end
					buf = {}
					segs[#segs + 1] = string.sub(p, i + 2, close - 1)
					i = close + 2
					handled = true
				end
			end
		end
		if not handled then
			buf[#buf + 1] = c
			i += 1
		end
	end
	if #buf > 0 then segs[#segs + 1] = table.concat(buf) end
	return segs
end

local function childOf(cur, s)
	local c = cur:FindFirstChild(s)
	if c then return c end
	if cur == game then
		local ok, svc = pcall(game.FindService, game, s)
		if ok and svc then return svc end
	end
	-- Name#k: the k-th child called Name
	local base, k = string.match(s, "^(.*)#(%d+)$")
	if base then
		k = tonumber(k)
		local n = 0
		for _, ch in ipairs(cur:GetChildren()) do
			if ch.Name == base then
				n += 1
				if n == k then return ch end
			end
		end
	end
	-- case-insensitive, only when it is unambiguous
	local ls, found, count = string.lower(s), nil, 0
	for _, ch in ipairs(cur:GetChildren()) do
		if string.lower(ch.Name) == ls then
			count += 1
			found = found or ch
		end
	end
	if count == 1 then return found end
	if count > 1 then return nil, string.format("'%s' matches %d children of %s by case only; write the exact name", s, count, pathOf(cur)) end
	return nil
end

local function resolve(p)
	if typeof(p) == "Instance" then return p end
	if p == nil or p == "" or p == "game" then return game end
	local segs = splitPath(p)
	local cur, start = game, 1
	if segs[1] and string.lower(segs[1]) == "game" then start = 2 end
	for i = start, #segs do
		local nx, why = childOf(cur, segs[i])
		if not nx then
			return nil, why or string.format("'%s' not found under %s", segs[i], pathOf(cur))
		end
		cur = nx
	end
	return cur
end

local function need(p)
	local inst, err = resolve(p)
	if not inst then error(err, 0) end
	return inst
end

local function needList(a)
	local list = {}
	if a.path then list[1] = need(a.path) end
	for _, p in ipairs(a.paths or {}) do list[#list + 1] = need(p) end
	if #list == 0 then error("give path or paths", 0) end
	return list
end

-- Engine/Studio internals that are not part of the place. Scans from game skip
-- them; give one as an explicit root to look inside it.
local INTERNAL = {
	CoreGui = true, CorePackages = true, RobloxPluginGuiService = true, PluginGuiService = true,
	Stats = true, PluginDebugService = true, RobloxReplicatedStorage = true, AnimationClipProvider = true,
	StudioService = true, PluginManagementService = true, MemStorageService = true,
	VisualizationModeService = true,
}
local function isInternal(svc)
	return svc.Parent == game and INTERNAL[svc.ClassName] == true
end

-- Descendants of root; for game, skips internals and services that refuse to be read.
local function descendants(root)
	if root ~= game then return root:GetDescendants() end
	local out = {}
	for _, svc in ipairs(game:GetChildren()) do
		local ok, d = false, nil
		if not isInternal(svc) then ok, d = pcall(svc.GetDescendants, svc) end
		if ok then
			out[#out + 1] = svc
			table.move(d, 1, #d, #out + 1, out)
		end
	end
	return out
end

----------------------------------------------------------------------------
-- Values: Roblox <-> JSON
----------------------------------------------------------------------------
local function rn(n)
	if n ~= n or n == math.huge or n == -math.huge then return tostring(n) end
	if n == math.floor(n) then return n == 0 and 0 or n end
	local r = math.floor(n * 1e6 + 0.5) / 1e6
	return r == 0 and 0 or r
end

local function exact8(x)
	return math.abs(x * 255 - math.floor(x * 255 + 0.5)) < 1e-3
end
local function hex(c)
	-- hex only when it is exact; otherwise floats, so a read-then-write keeps the value
	if c.R > 1 or c.G > 1 or c.B > 1 or not (exact8(c.R) and exact8(c.G) and exact8(c.B)) then
		return { rn(c.R), rn(c.G), rn(c.B) }
	end
	return string.format("#%02x%02x%02x",
		math.clamp(math.floor(c.R * 255 + 0.5), 0, 255),
		math.clamp(math.floor(c.G * 255 + 0.5), 0, 255),
		math.clamp(math.floor(c.B * 255 + 0.5), 0, 255))
end

local enc
enc = function(v, depth)
	depth = depth or 0
	local t = typeof(v)
	if t == "nil" then return nil
	elseif t == "number" then return rn(v)
	elseif t == "string" or t == "boolean" then return v
	elseif t == "Vector3" then return { rn(v.X), rn(v.Y), rn(v.Z) }
	elseif t == "Vector2" then return { rn(v.X), rn(v.Y) }
	elseif t == "Vector3int16" or t == "Vector2int16" then return enc(Vector3.new(v.X, v.Y, t == "Vector3int16" and v.Z or 0), depth)
	elseif t == "Color3" then return hex(v)
	elseif t == "CFrame" then
		local rx, ry, rz = v:ToOrientation()
		return { pos = { rn(v.X), rn(v.Y), rn(v.Z) }, rot = { rn(math.deg(rx)), rn(math.deg(ry)), rn(math.deg(rz)) } }
	elseif t == "UDim2" then return { rn(v.X.Scale), v.X.Offset, rn(v.Y.Scale), v.Y.Offset }
	elseif t == "UDim" then return { rn(v.Scale), v.Offset }
	elseif t == "EnumItem" then return v.Name
	elseif t == "BrickColor" then return v.Name
	elseif t == "Instance" then return pathOf(v)
	elseif t == "NumberRange" then return { rn(v.Min), rn(v.Max) }
	elseif t == "Rect" then return { rn(v.Min.X), rn(v.Min.Y), rn(v.Max.X), rn(v.Max.Y) }
	elseif t == "NumberSequence" then
		local o = {}
		for i, k in ipairs(v.Keypoints) do o[i] = { rn(k.Time), rn(k.Value) } end
		return o
	elseif t == "ColorSequence" then
		local o = {}
		for i, k in ipairs(v.Keypoints) do o[i] = { rn(k.Time), hex(k.Value) } end
		return o
	elseif t == "Font" then
		return { family = v.Family, weight = v.Weight.Name, style = v.Style.Name }
	elseif t == "table" then
		if depth > 6 then return "<table>" end
		local o, n = {}, 0
		if #v > 0 then
			for i, x in ipairs(v) do
				o[i] = enc(x, depth + 1)
				if i >= 500 then break end
			end
		else
			for k, x in pairs(v) do
				n += 1
				if n > 500 then break end
				o[tostring(k)] = enc(x, depth + 1)
			end
		end
		return o
	end
	return tostring(v)
end

local function num(x) return tonumber(x) or 0 end

local function toV3(v)
	if typeof(v) == "Vector3" then return v end
	if type(v) == "number" then return Vector3.new(v, v, v) end
	if type(v) == "string" then
		local a, b, c = string.match(v, "([^,%s]+)[,%s]+([^,%s]+)[,%s]+([^,%s]+)")
		return Vector3.new(num(a), num(b), num(c))
	end
	return Vector3.new(num(v[1] or v.x or v.X), num(v[2] or v.y or v.Y), num(v[3] or v.z or v.Z))
end

local function toV2(v)
	if type(v) == "number" then return Vector2.new(v, v) end
	return Vector2.new(num(v[1] or v.x or v.X), num(v[2] or v.y or v.Y))
end

local function toColor(v)
	if typeof(v) == "Color3" then return v end
	if type(v) == "string" then
		if string.sub(v, 1, 1) == "#" then return Color3.fromHex(v) end
		local a, b, c = string.match(v, "([%d%.]+)[,%s]+([%d%.]+)[,%s]+([%d%.]+)")
		if a then v = { tonumber(a), tonumber(b), tonumber(c) }
		else return BrickColor.new(v).Color end
	end
	local r, g, b = num(v[1] or v.r or v.R), num(v[2] or v.g or v.G), num(v[3] or v.b or v.B)
	if r > 1 or g > 1 or b > 1 then return Color3.fromRGB(r, g, b) end
	return Color3.new(r, g, b)
end

local function toCF(v, cur)
	if typeof(v) == "CFrame" then return v end
	local curCF = typeof(cur) == "CFrame" and cur or nil
	if type(v) == "table" and #v == 12 then return CFrame.new(table.unpack(v)) end
	if type(v) == "table" and #v == 3 then
		local p = toV3(v)
		return curCF and (curCF.Rotation + p) or CFrame.new(p)
	end
	local pos = (v.pos and toV3(v.pos)) or (curCF and curCF.Position) or Vector3.zero
	if v.lookAt then return CFrame.lookAt(pos, toV3(v.lookAt)) end
	if v.rot then
		local r = v.rot
		return CFrame.new(pos) * CFrame.fromOrientation(math.rad(num(r[1])), math.rad(num(r[2])), math.rad(num(r[3])))
	end
	return curCF and (curCF.Rotation + pos) or CFrame.new(pos)
end

local function toUDim2(v)
	if type(v) == "table" then
		if #v == 2 then return UDim2.fromScale(num(v[1]), num(v[2])) end
		return UDim2.new(num(v[1]), num(v[2]), num(v[3]), num(v[4]))
	end
	return v
end

local function toEnum(v, enumType)
	local items = enumType:GetEnumItems()
	if type(v) == "number" then
		for _, it in ipairs(items) do if it.Value == v then return it end end
	elseif type(v) == "string" then
		local name = string.lower(string.match(v, "([^%.]+)$") or v)
		for _, it in ipairs(items) do if string.lower(it.Name) == name then return it end end
	end
	local names = {}
	for i, it in ipairs(items) do names[i] = it.Name; if i >= 40 then break end end
	error(string.format("bad %s value %s (valid: %s)", tostring(enumType), tostring(v), table.concat(names, ", ")), 0)
end

local function toNumSeq(v)
	if type(v) == "number" then return NumberSequence.new(v) end
	if type(v[1]) == "number" and #v == 2 then return NumberSequence.new(v[1], v[2]) end
	local kps = {}
	for i, k in ipairs(v) do kps[i] = NumberSequenceKeypoint.new(num(k[1]), num(k[2]), num(k[3])) end
	return NumberSequence.new(kps)
end

local function toColSeq(v)
	if type(v) == "string" or typeof(v) == "Color3" then return ColorSequence.new(toColor(v)) end
	if type(v[1]) == "table" and #v[1] == 2 then
		local kps = {}
		for i, k in ipairs(v) do kps[i] = ColorSequenceKeypoint.new(num(k[1]), toColor(k[2])) end
		return ColorSequence.new(kps)
	end
	if #v == 2 then return ColorSequence.new(toColor(v[1]), toColor(v[2])) end
	return ColorSequence.new(toColor(v))
end

local function toFont(v)
	if type(v) == "string" then
		if string.find(v, "^rbxasset") then return Font.new(v) end
		local ok, f = pcall(Font.fromName, v)
		if ok then return f end
		return Font.fromEnum(Enum.Font[v])
	end
	local f = v.family or v.Family
	if not string.find(f, "^rbxasset") then f = Font.fromName(f).Family end
	return Font.new(f,
		v.weight and toEnum(v.weight, Enum.FontWeight) or Enum.FontWeight.Regular,
		v.style and toEnum(v.style, Enum.FontStyle) or Enum.FontStyle.Normal)
end

local TYPED = {
	Vector3 = toV3, Vector2 = toV2, Color3 = toColor,
	CFrame = function(v) return toCF(v, nil) end,
	UDim2 = toUDim2,
	UDim = function(v) return UDim.new(num(v[1]), num(v[2])) end,
	BrickColor = function(v) return BrickColor.new(v) end,
	NumberRange = function(v) return type(v) == "number" and NumberRange.new(v) or NumberRange.new(num(v[1]), num(v[2] or v[1])) end,
	NumberSequence = toNumSeq, ColorSequence = toColSeq, Font = toFont,
	Instance = function(v) return need(v) end,
	Enum = function(v)
		local e, it = string.match(v, "^Enum%.(%w+)%.(%w+)$")
		if not e then e, it = string.match(v, "^(%w+)%.(%w+)$") end
		return toEnum(it, Enum[e])
	end,
}

local function decTyped(v)
	local f = TYPED[v["$type"]]
	if not f then error("unknown $type " .. tostring(v["$type"]), 0) end
	local val = v.value
	if val == nil then val = v end
	return f(val)
end

local function dec(v, cur)
	if v == "$nil" then return nil end
	if type(v) == "table" and v["$type"] then return decTyped(v) end
	local ct = typeof(cur)
	if ct == "Vector3" then return toV3(v)
	elseif ct == "Vector2" then return toV2(v)
	elseif ct == "Color3" then return toColor(v)
	elseif ct == "CFrame" then return toCF(v, cur)
	elseif ct == "UDim2" then return toUDim2(v)
	elseif ct == "UDim" then return type(v) == "table" and UDim.new(num(v[1]), num(v[2])) or v
	elseif ct == "EnumItem" then return toEnum(v, cur.EnumType)
	elseif ct == "BrickColor" then
		if type(v) == "table" then return BrickColor.new(toColor(v)) end
		return BrickColor.new(v)
	elseif ct == "NumberRange" then return TYPED.NumberRange(v)
	elseif ct == "NumberSequence" then return toNumSeq(v)
	elseif ct == "ColorSequence" then return toColSeq(v)
	elseif ct == "Rect" then return Rect.new(num(v[1]), num(v[2]), num(v[3]), num(v[4]))
	elseif ct == "Font" then return toFont(v)
	elseif ct == "number" then return tonumber(v)
	elseif ct == "string" then return type(v) == "string" and v or tostring(v)
	elseif ct == "Instance" or (cur == nil and type(v) == "string") then
		if type(v) == "string" then
			local inst = resolve(v)
			if inst then return inst end
			if ct == "Instance" then error("instance not found: " .. v, 0) end
		end
		return v
	end
	return v
end

local same
same = function(a, b)
	if type(a) ~= type(b) then return false end
	if type(a) ~= "table" then return a == b end
	for k, x in pairs(a) do if not same(x, b[k]) then return false end end
	for k in pairs(b) do if a[k] == nil then return false end end
	return true
end

local function decAttr(v)
	if v == "$nil" then return nil end
	if type(v) == "table" then
		if v["$type"] then return decTyped(v) end
		if #v == 3 and type(v[1]) == "number" then return toV3(v) end
		if #v == 2 and type(v[1]) == "number" then return toV2(v) end
	end
	return v
end

----------------------------------------------------------------------------
-- Scripts
----------------------------------------------------------------------------
local function readSource(scr)
	local ok, s = pcall(SES.GetEditorSource, SES, scr)
	if ok and type(s) == "string" then return s end
	return scr.Source
end

local function writeSource(scr, src)
	local ok = pcall(function()
		SES:UpdateSourceAsync(scr, function() return src end)
	end)
	if not ok then scr.Source = src end
end

local function isScript(inst)
	return inst:IsA("LuaSourceContainer")
end

local function lineCount(s)
	local _, n = string.gsub(s, "\n", "")
	return n + 1
end

----------------------------------------------------------------------------
-- Properties
----------------------------------------------------------------------------
local function setProp(inst, key, v)
	local c1 = string.sub(key, 1, 1)
	if c1 == "@" then
		inst:SetAttribute(string.sub(key, 2), decAttr(v))
		return
	end
	if key == "$tags" then
		for _, t in ipairs(CollectionService:GetTags(inst)) do inst:RemoveTag(t) end
		for _, t in ipairs(v) do inst:AddTag(t) end
		return
	elseif key == "$addTags" then
		for _, t in ipairs(v) do inst:AddTag(t) end
		return
	elseif key == "$removeTags" then
		for _, t in ipairs(v) do inst:RemoveTag(t) end
		return
	end
	if key == "Source" and isScript(inst) then writeSource(inst, v) return end
	if key == "Pivot" and inst:IsA("PVInstance") then inst:PivotTo(toCF(v, inst:GetPivot())) return end
	if key == "Scale" and inst:IsA("Model") then inst:ScaleTo(num(v)) return end
	local ok, cur = pcall(function() return inst[key] end)
	if not ok then error(string.format("%s has no property '%s'", inst.ClassName, key), 0) end
	local val = dec(v, cur)
	if typeof(val) == typeof(cur) and (val == cur or same(enc(val), enc(cur))) then return end -- unchanged: no write, no drift
	local ok2, err = pcall(function() inst[key] = val end)
	if not ok2 then error(string.format("set %s.%s: %s", pathOf(inst), key, tostring(err)), 0) end
end

local COMMON_BY_CLASS = {
	{ "BasePart", { "Position", "Size", "Orientation", "Color", "Material", "Transparency", "Anchored", "CanCollide", "Shape" } },
	{ "Model", { "PrimaryPart", "WorldPivot" } },
	{ "GuiObject", { "Position", "Size", "AnchorPoint", "Visible", "BackgroundColor3", "BackgroundTransparency", "ZIndex", "LayoutOrder", "Text", "TextColor3", "TextSize", "Image" } },
	{ "LayerCollector", { "Enabled", "ResetOnSpawn", "ZIndexBehavior" } },
	{ "LuaSourceContainer", { "Enabled", "Disabled", "RunContext" } },
	{ "Light", { "Brightness", "Color", "Range", "Enabled" } },
	{ "Sound", { "SoundId", "Volume", "Looped", "Playing", "PlaybackSpeed" } },
	{ "Humanoid", { "Health", "MaxHealth", "WalkSpeed", "JumpPower", "RigType", "DisplayName" } },
	{ "ValueBase", { "Value" } },
	{ "Decal", { "Texture", "Transparency", "Face", "Color3" } },
	{ "MeshPart", { "MeshId", "TextureID" } },
	{ "Attachment", { "Position", "WorldPosition", "Orientation" } },
	{ "Constraint", { "Attachment0", "Attachment1", "Enabled" } },
	{ "JointInstance", { "Part0", "Part1", "C0", "C1" } },
	{ "ParticleEmitter", { "Texture", "Rate", "Lifetime", "Speed", "Color", "Size", "Transparency", "Enabled" } },
	{ "Camera", { "CFrame", "FieldOfView", "CameraType" } },
	{ "Lighting", { "ClockTime", "Brightness", "Ambient", "OutdoorAmbient", "Technology", "FogEnd" } },
}

local function defaultProps(inst)
	local names = {}
	for _, pair in ipairs(COMMON_BY_CLASS) do
		if inst:IsA(pair[1]) then
			for _, n in ipairs(pair[2]) do names[#names + 1] = n end
		end
	end
	return names
end

local reflectCache = {}
local function allProps(inst)
	local cls = inst.ClassName
	if reflectCache[cls] then return reflectCache[cls] end
	local names = nil
	local ok, RS = pcall(game.GetService, game, "ReflectionService")
	if ok and RS then
		local ok2, list = pcall(RS.GetPropertiesOfClass, RS, cls)
		if ok2 and type(list) == "table" then
			names = {}
			for _, p in ipairs(list) do
				local n = type(p) == "table" and (p.Name or p.name) or (type(p) == "string" and p) or nil
				-- skip deprecated lowercase aliases (size, archivable, ...)
				if n and string.match(n, "^%u") then names[#names + 1] = n end
			end
			if #names == 0 then names = nil end
		end
	end
	names = names or defaultProps(inst)
	reflectCache[cls] = names
	return names
end

local function describe(inst, props, detail)
	local rec = { path = pathOf(inst), class = inst.ClassName }
	if detail then
		props = "*"
		local ok, id = pcall(inst.GetDebugId, inst)
		if ok then rec.debugId = id end
		rec.fullName = inst:GetFullName()
	end
	local names = props == "*" and allProps(inst) or (type(props) == "table" and props) or defaultProps(inst)
	local out = {}
	for _, n in ipairs(names) do
		if n ~= "Parent" and n ~= "ClassName" and n ~= "Name" then
			local ok, v = pcall(function() return inst[n] end)
			if ok and typeof(v) ~= "RBXScriptSignal" and typeof(v) ~= "function" then
				local e = enc(v)
				if e ~= nil then out[n] = e end
			end
		end
	end
	if next(out) then rec.props = out end
	local attrs = inst:GetAttributes()
	if next(attrs) then rec.attrs = enc(attrs) end
	local tags = CollectionService:GetTags(inst)
	if #tags > 0 then rec.tags = tags end
	local kids = inst:GetChildren()
	if #kids > 0 then
		rec.children = #kids
		local byClass, n = {}, 0
		for _, k in ipairs(kids) do
			if not byClass[k.ClassName] then n += 1 end
			byClass[k.ClassName] = (byClass[k.ClassName] or 0) + 1
		end
		if n <= 12 or detail then rec.childClasses = byClass end
	end
	if isScript(inst) then
		local ok, s = pcall(readSource, inst)
		if ok then rec.lines = lineCount(s) end
	end
	return rec
end

----------------------------------------------------------------------------
-- Transactions: one undo step per call, rolled back on error
----------------------------------------------------------------------------
local inTxn = false
local openRecording = nil -- so a cancelled command can still close (and roll back) its recording
local function txn(name, fn)
	if inTxn then return fn(), false end
	local id = CHS:TryBeginRecording(name)
	inTxn = true
	openRecording = id
	local ok, res = pcall(fn)
	inTxn = false
	openRecording = nil
	if id then
		CHS:FinishRecording(id, ok and Enum.FinishRecordingOperation.Commit or Enum.FinishRecordingOperation.Cancel)
	end
	if not ok then
		if type(res) == "table" then res.rolledBack = id ~= nil end
		error(res, 0)
	end
	return res, id ~= nil
end

----------------------------------------------------------------------------
-- Ops
----------------------------------------------------------------------------
local OPS = {}

function OPS.ping() return { pong = true, dm = DM } end

function OPS.info()
	local cam = workspace.CurrentCamera
	return {
		session = SID, dm = DM, version = VERSION, loader = CFG.LOADER, core = CFG.hash,
		place = game.Name, placeId = game.PlaceId, gameId = game.GameId,
		running = RunService:IsRunning(),
		selection = #Selection:Get(),
		camera = cam and enc(cam.CFrame) or nil,
	}
end

function OPS.tree(a)
	local root = need(a.path or "game")
	local depth = a.depth or 2
	local limit = a.limit or 300
	local cls, name = a.class, a.name and string.lower(a.name)
	local lines, count, trunc = {}, 0, false
	if cls or name then
		for _, d in ipairs(descendants(root)) do
			if (not cls or d:IsA(cls)) and (not name or string.find(string.lower(d.Name), name, 1, true)) then
				count += 1
				if count > limit then trunc = true break end
				lines[#lines + 1] = pathOf(d) .. " [" .. d.ClassName .. "]"
			end
		end
		return { root = pathOf(root), matches = lines, truncated = trunc or nil }
	end
	local function walk(inst, lvl)
		local ok, kids = pcall(inst.GetChildren, inst)
		if not ok then return end
		local seen = {}
		for _, c in ipairs(kids) do
			seen[c.Name] = (seen[c.Name] or 0) + 1
			if inst == game and isInternal(c) then continue end
			local okc, sub = pcall(c.GetChildren, c)
			local n = okc and #sub or 0
			if inst == game and n == 0 then continue end -- empty services are noise
			if count >= limit then trunc = true return end
			count += 1
			local line = string.rep("  ", lvl) .. esc(c.Name) .. (seen[c.Name] > 1 and ("#" .. seen[c.Name]) or "") .. " [" .. c.ClassName .. "]"
			if n > 0 and lvl + 1 >= depth then line ..= " +" .. n end
			lines[#lines + 1] = line
			if n > 0 and lvl + 1 < depth then walk(c, lvl + 1) end
		end
	end
	walk(root, 0)
	return { root = pathOf(root), tree = table.concat(lines, "\n"), truncated = trunc or nil }
end

function OPS.find(a)
	local root = need(a.root or a.path or "game")
	local limit = a.limit or 200
	local cls, name, attr = a.class, a.name and string.lower(a.name), a.attribute
	local pool
	if a.tag then
		pool = {}
		for _, t in ipairs(CollectionService:GetTagged(a.tag)) do
			if root == game or root:IsAncestorOf(t) then pool[#pool + 1] = t end
		end
	else
		pool = descendants(root)
	end
	local out, trunc = {}, false
	for _, d in ipairs(pool) do
		if (not cls or d:IsA(cls))
			and (not name or string.find(string.lower(d.Name), name, 1, true))
			and (not attr or d:GetAttribute(attr) ~= nil) then
			if #out >= limit then trunc = true break end
			out[#out + 1] = a.props and describe(d, a.props) or (pathOf(d) .. " [" .. d.ClassName .. "]")
		end
	end
	return { count = #out, results = out, truncated = trunc or nil }
end

function OPS.get(a)
	if a.path and not a.paths then return describe(need(a.path), a.props, a.detail) end
	local out = {}
	for i, inst in ipairs(needList(a)) do out[i] = describe(inst, a.props, a.detail) end
	return out
end

function OPS.set(a)
	local list = needList(a)
	local props = a.props or error("props required", 0)
	local res, rec = txn("MCP set", function()
		local changed = {}
		for _, inst in ipairs(list) do
			-- Parent last, so pivots and sizes apply first
			for k, v in pairs(props) do if k ~= "Parent" then setProp(inst, k, v) end end
			if props.Parent ~= nil then setProp(inst, "Parent", props.Parent) end
			changed[#changed + 1] = pathOf(inst)
		end
		return changed
	end)
	return { changed = res, undo = rec }
end

local function build(spec, parent)
	local cls = spec.class or spec.className or error("class required", 0)
	local inst = Instance.new(cls)
	if spec.name then inst.Name = spec.name end
	for _, ch in ipairs(spec.children or {}) do build(ch, inst) end
	for k, v in pairs(spec.props or {}) do
		if k ~= "Parent" then setProp(inst, k, v) end
	end
	inst.Parent = parent
	return inst
end

function OPS.create(a)
	local items = a.items or { a }
	local res, rec = txn("MCP create", function()
		local created = {}
		for i, it in ipairs(items) do
			local parent = need(it.parent or a.parent or "Workspace")
			created[#created + 1] = pathOf(build(it, parent))
			if i % 500 == 0 then task.wait() end
		end
		return created
	end)
	return { created = res, undo = rec }
end

function OPS.delete(a)
	local list = needList(a)
	local res, rec = txn("MCP delete", function()
		local removed = {}
		for i, inst in ipairs(list) do removed[i] = pathOf(inst) end -- before any is gone
		for _, inst in ipairs(list) do inst.Parent = nil end
		return removed
	end)
	return { removed = res, undo = rec }
end

function OPS.clone(a)
	local src = need(a.path)
	local parent = a.parent and need(a.parent) or src.Parent
	local count = a.count or 1
	local offset = a.offset and toV3(a.offset)
	local res, rec = txn("MCP clone", function()
		local created = {}
		local base = src:IsA("PVInstance") and src:GetPivot() or nil
		for i = 1, count do
			local c = src:Clone()
			if not c then error(pathOf(src) .. " is not Archivable", 0) end
			local nm = a.name or src.Name
			c.Name = count > 1 and (nm .. i) or nm
			if offset and base then c:PivotTo(base + offset * i) end
			c.Parent = parent
			created[#created + 1] = pathOf(c)
			if i % 500 == 0 then task.wait() end
		end
		return created
	end)
	return { created = res, undo = rec }
end

local function scriptAt(path, class)
	local inst = resolve(path)
	if inst then
		if not isScript(inst) then error(pathOf(inst) .. " is a " .. inst.ClassName .. ", not a script", 0) end
		return inst, false
	end
	if not class then error("script not found: " .. path .. " (give class to create it)", 0) end
	local segs = splitPath(path)
	local name = table.remove(segs)
	if segs[1] and string.lower(segs[1]) == "game" then table.remove(segs, 1) end
	-- create missing folders on the way, like mkdir -p
	local parent = game
	for _, seg in ipairs(segs) do
		local nx = childOf(parent, seg)
		if not nx then
			if parent == game then error("no service '" .. seg .. "'", 0) end
			nx = Instance.new("Folder")
			nx.Name = seg
			nx.Parent = parent
		end
		parent = nx
	end
	local s = Instance.new(class)
	s.Name = name
	s.Parent = parent
	return s, true
end

function OPS.script_read(a)
	local s = need(a.path)
	if not isScript(s) then error(pathOf(s) .. " is not a script", 0) end
	local src = readSource(s)
	local lines = string.split(src, "\n")
	local from = math.max(1, a.from or 1)
	local to = math.min(#lines, a.to or (from + 1999))
	local out = table.create(to - from + 1)
	for i = from, to do out[#out + 1] = i .. "\t" .. lines[i] end
	return { path = pathOf(s), class = s.ClassName, lines = #lines, from = from, to = to, text = table.concat(out, "\n") }
end

function OPS.script_write(a)
	if type(a.source) ~= "string" then error("source required", 0) end
	local res, rec = txn("MCP script write", function()
		local s, created = scriptAt(a.path, a.class)
		writeSource(s, a.source)
		return { path = pathOf(s), created = created, lines = lineCount(a.source) }
	end)
	res.undo = rec
	return res
end

local function countPlain(s, old)
	local n, i = 0, 1
	while true do
		local x, y = string.find(s, old, i, true)
		if not x then return n end
		n += 1
		i = y + 1
	end
end

local function replacePlain(s, old, new, all)
	local out, i = {}, 1
	while true do
		local x, y = string.find(s, old, i, true)
		if not x then break end
		out[#out + 1] = string.sub(s, i, x - 1)
		out[#out + 1] = new
		i = y + 1
		if not all then break end
	end
	out[#out + 1] = string.sub(s, i)
	return table.concat(out)
end

function OPS.script_edit(a)
	local edits = a.edits or error("edits required", 0)
	local res, rec = txn("MCP script edit", function()
		local s, created = scriptAt(a.path, a.class)
		local src = created and "" or readSource(s)
		for i, e in ipairs(edits) do
			local old, new = e.old or e.old_string or "", e.new or e.new_string or ""
			if old == "" then
				if src ~= "" then error(string.format("edit %d: empty old only allowed on an empty script", i), 0) end
				src = new
			else
				local n = countPlain(src, old)
				if n == 0 then error(string.format("edit %d: old text not found", i), 0) end
				local all = e.all or e.replace_all
				if n > 1 and not all then
					error(string.format("edit %d: old text matches %d times; add context or set all", i, n), 0)
				end
				src = replacePlain(src, old, new, all)
			end
		end
		writeSource(s, src)
		return { path = pathOf(s), created = created, edits = #edits, lines = lineCount(src) }
	end)
	res.undo = rec
	return res
end

function OPS.script_list(a)
	local root = need(a.root or a.path or "game")
	local out = {}
	for _, d in ipairs(descendants(root)) do
		if isScript(d) then
			local ok, s = pcall(readSource, d)
			out[#out + 1] = pathOf(d) .. " [" .. d.ClassName .. "] " .. (ok and lineCount(s) or "?") .. "L"
			if #out >= (a.limit or 1000) then break end
		end
	end
	return out
end

function OPS.grep(a)
	local q = a.query or a.pattern or error("query required", 0)
	local regex, icase = a.regex, a.ignoreCase or a.case == false
	if icase and regex then
		-- lower the literal characters only, so %S, %A ... keep their meaning
		q = string.gsub(q, "(%%?)(.)", function(e, c) return e == "" and string.lower(c) or e .. c end)
	elseif icase then
		q = string.lower(q)
	end
	local limit, ctx = a.limit or 200, a.context or 0
	local root = need(a.root or "game")
	local out, scanned, total = {}, 0, 0
	for _, d in ipairs(descendants(root)) do
		if isScript(d) then
			scanned += 1
			local ok, src = pcall(readSource, d)
			if ok and src ~= "" then
				local hay = icase and string.lower(src) or src
				if string.find(hay, q, 1, not regex) then
					local lines = string.split(src, "\n")
					local p = pathOf(d)
					for i, line in ipairs(lines) do
						local h = icase and string.lower(line) or line
						if string.find(h, q, 1, not regex) then
							total += 1
							if #out < limit then
								if ctx > 0 then
									local blk = {}
									for j = math.max(1, i - ctx), math.min(#lines, i + ctx) do
										blk[#blk + 1] = string.format("%s:%d%s %s", p, j, j == i and ":" or "-", string.sub(lines[j], 1, 240))
									end
									out[#out + 1] = table.concat(blk, "\n")
								else
									out[#out + 1] = string.format("%s:%d: %s", p, i, string.sub(line, 1, 240))
								end
							end
						end
					end
				end
			end
		end
	end
	return { matches = out, total = total, scanned = scanned, truncated = total > #out or nil }
end

local API = {
	resolve = resolve, need = need, pathOf = pathOf, enc = enc, dec = dec, setProp = setProp,
	describe = describe,
}

-- loadstring when Studio allows it; otherwise a ModuleScript compiled by require
local function compile(code, forceModule)
	if loadstring and not forceModule then
		local ok, fn, err = pcall(loadstring, code, "=mcp")
		if ok then return fn, err, true end -- in playtests loadstring throws: use a module
	end
	local m = Instance.new("ModuleScript")
	m.Name = "mcp"
	m.Source = "return function(print, warn, mcp, plugin, __mcp_tick)\n" .. code .. "\nend"
	local ok, f = pcall(require, m)
	m:Destroy()
	if not ok then return nil, f, false end
	return f, nil, false
end

function OPS.exec(a)
	local fn, cerr, native = compile(a.code or "", a.viaModule)
	if not fn then error("compile error: " .. tostring(cerr), 0) end
	local out = {}
	local function cap(prefix)
		return function(...)
			local t = table.pack(...)
			local s = table.create(t.n)
			for i = 1, t.n do s[i] = tostring(t[i]) end
			out[#out + 1] = prefix .. table.concat(s, " ")
		end
	end
	local pr, wa = cap(""), cap("[W] ")
	-- called at the top of every loop by `interruptible` code: yields now and
	-- then so Studio stays responsive and a timed-out call can be cancelled
	local ticks, lastYield = 0, os.clock()
	local function tick()
		ticks += 1
		if ticks % 256 == 0 and os.clock() - lastYield > 0.05 then
			task.wait()
			lastYield = os.clock()
		end
	end
	if native then
		setfenv(fn, setmetatable({ print = pr, warn = wa, plugin = plugin, mcp = API, __mcp_tick = tick }, { __index = getfenv(1) }))
	end
	local function run()
		local r = table.pack(xpcall(fn, function(e)
			-- keep the user's frames, drop the plugin's own
			local tb = {}
			for _, l in ipairs(string.split(debug.traceback(tostring(e), 2), "\n")) do
				if not string.find(l, "RustRobloxMCP", 1, true) and l ~= "" then tb[#tb + 1] = l end
			end
			return table.concat(tb, "\n")
		end, pr, wa, API, plugin, tick))
		if not r[1] then error(r[2], 0) end
		return r
	end
	local ok, r, rec = pcall(function()
		if a.undo == false then return run(), false end
		return txn("MCP exec", run)
	end)
	local output = #out > 0 and table.concat(out, "\n") or nil
	if not ok then
		error((output and (output .. "\n") or "") .. tostring(r) .. (rec == nil and "\n(changes rolled back)" or ""), 0)
	end
	local vals = {}
	for i = 2, r.n do vals[#vals + 1] = enc(r[i]) end
	local result = nil
	if #vals == 1 then result = vals[1] elseif #vals > 1 then result = vals end
	return { result = result, output = output, undo = rec }
end

function OPS.logs(a)
	local since, limit = a.since or 0, a.limit or 100
	local lvl = a.level
	local out = {}
	for i = #LOG, 1, -1 do
		local e = LOG[i]
		if e.s <= since then break end
		if not lvl or (lvl == "E" and e.l == "E") or (lvl == "W" and e.l ~= "I") then
			out[#out + 1] = e
			if #out >= limit then break end
		end
	end
	local lines = {}
	for i = #out, 1, -1 do
		local e = out[i]
		lines[#lines + 1] = (e.l == "I" and "" or ("[" .. e.l .. "] ")) .. e.m
	end
	if a.clear then LOG = {} end
	return { next = LOG_SEQ, lines = lines }
end

function OPS.undo(a)
	local steps = a.steps or 1
	for _ = 1, steps do
		if a.redo then CHS:Redo() else CHS:Undo() end
	end
	return { done = steps, redo = a.redo or false }
end

function OPS.selection(a)
	if a.set then
		local list = {}
		for _, p in ipairs(a.set) do list[#list + 1] = need(p) end
		Selection:Set(list)
	end
	local out = {}
	for _, s in ipairs(Selection:Get()) do out[#out + 1] = pathOf(s) end
	return out
end

-- What this Studio lets the bridge do (rust-roblox-mcp selftest).
function OPS.selftest()
	local r = { dm = DM, base = BASE, loader = CFG.LOADER, core = CFG.hash, studio = version() }
	r.loadstring = type(loadstring) == "function"
	local fn = compile("return 6 * 7", true)
	r.moduleFallback = fn ~= nil and select(2, pcall(fn)) == 42
	local okR, list = pcall(function() return game:GetService("ReflectionService"):GetPropertiesOfClass("Part") end)
	r.reflection = okR and type(list) == "table" and #list > 0
	local okC = pcall(function()
		local id = CHS:TryBeginRecording("rust-roblox-mcp selftest")
		if id then CHS:FinishRecording(id, Enum.FinishRecordingOperation.Cancel) end
		assert(id, "no recording")
	end)
	r.changeHistory = okC or DM ~= "Edit"
	local okS = pcall(function()
		local sc = Instance.new("ModuleScript")
		sc.Source = "return 1"
		writeSource(sc, "return 2")
		assert(readSource(sc) == "return 2")
		sc:Destroy()
	end)
	r.scriptSource = okS
	r.insertService = pcall(function() return game:GetService("InsertService").LoadAsset end)
	r.studioTestService = pcall(function() return game:GetService("StudioTestService").ExecutePlayModeAsync end)
	return r
end

-- Classes, properties and enums of this Studio (rust-roblox-mcp update-reflection).
function OPS.reflection_dump()
	local RS = game:GetService("ReflectionService")
	local classes = {}
	for i, c in ipairs(RS:GetClasses()) do
		local props = {}
		local ok, list = pcall(RS.GetPropertiesOfClass, RS, c.Name)
		if ok then
			for _, p in ipairs(list) do
				if p.Owner == c.Name then
					local t = p.Type or {}
					props[#props + 1] = { n = p.Name, t = t.EngineType, e = t.EnumType, s = p.Serialized == true }
				end
			end
		end
		classes[#classes + 1] = { n = c.Name, s = c.Superclass, p = props }
		if i % 100 == 0 then task.wait() end
	end
	local enums = {}
	for _, e in ipairs(Enum:GetEnums()) do
		local items = {}
		for _, it in ipairs(e:GetEnumItems()) do items[it.Name] = it.Value end
		enums[tostring(e)] = items
	end
	return { studio = version(), classes = classes, enums = enums }
end

-- Insert a Roblox asset (model, mesh, decal...) with InsertService.
function OPS.insert(a)
	local id = tonumber(a.assetId) or error("assetId required", 0)
	local parent = need(a.parent or "Workspace")
	local res, rec = txn("MCP insert", function()
		local container = game:GetService("InsertService"):LoadAsset(id)
		local created = {}
		local kids = container:GetChildren()
		for _, c in ipairs(kids) do
			c.Parent = parent
			if a.name and #kids == 1 then c.Name = a.name end
			if a.pivot and c:IsA("PVInstance") then c:PivotTo(toCF(a.pivot, c:GetPivot())) end
			created[#created + 1] = pathOf(c)
		end
		container:Destroy()
		return created
	end)
	return { created = res, undo = rec }
end

-- Playtests: play (server + client) or run (server only), and stop.
local playThread = nil
function OPS.play(a)
	local action = a.action or "start"
	local STS = game:GetService("StudioTestService")
	if action == "stop" then
		if DM == "Edit" then
			if RunService:IsRunning() then RunService:Stop() return { stopped = "run" } end
			error("stop is sent to the playtest's Server session; no playtest is running here", 0)
		end
		STS:EndTest({ stoppedBy = "rust-roblox-mcp" })
		return { stopped = "play" }
	end
	if DM ~= "Edit" then error("start a playtest from the Edit session", 0) end
	if RunService:IsRunning() then error("a playtest is already running", 0) end
	if (a.mode or "play") == "run" then
		RunService:Run()
		return { started = "run" }
	end
	playThread = task.spawn(function()
		pcall(STS.ExecutePlayModeAsync, STS, a.args or {})
		playThread = nil
	end)
	return { started = "play", note = "the Server and Client sessions connect in a few seconds; status lists them" }
end

function OPS.batch(a)
	local ops = a.ops or {}
	local atomic = a.atomic ~= false
	local results = {}
	local ok, err = pcall(function()
		return txn("MCP batch", function()
			for i, o in ipairs(ops) do
				local h = OPS[o.op]
				if not h or o.op == "batch" then error({ i = i, e = "unknown op " .. tostring(o.op) }) end
				local okOp, r = pcall(h, o.args or {})
				if okOp then
					results[i] = r
				elseif atomic then
					error({ i = i, e = type(r) == "table" and (r.e or "error") or tostring(r) })
				else
					results[i] = { error = tostring(r) }
				end
				if i % 200 == 0 then task.wait() end
			end
		end)
	end)
	if ok then return { ok = true, results = results } end
	if type(err) == "table" then
		return { ok = false, failed = err.i, error = err.e, rolledBack = err.rolledBack, completed = (err.i or 1) - 1 }
	end
	return { ok = false, error = tostring(err) }
end

----------------------------------------------------------------------------
-- Transport
----------------------------------------------------------------------------
local function runCommand(cmd)
	local h = OPS[cmd.op]
	if not h then return { id = cmd.id, ok = false, error = "unknown op " .. tostring(cmd.op) } end
	local ok, v = pcall(h, cmd.args or {})
	if ok then return { id = cmd.id, ok = true, value = v } end
	return { id = cmd.id, ok = false, error = type(v) == "table" and HttpService:JSONEncode(v) or tostring(v) }
end

local function encodeBody(results, wait)
	local ok, body = pcall(HttpService.JSONEncode, HttpService, { session = SID, info = OPS.info(), results = results, wait = wait })
	if ok then return body end
	-- One result is not encodable (binary text?): replace it with an error.
	for i, r in ipairs(results) do
		if not pcall(HttpService.JSONEncode, HttpService, r) then
			results[i] = { id = r.id, ok = false, error = "result could not be encoded as JSON" }
		end
	end
	return HttpService:JSONEncode({ session = SID, info = OPS.info(), results = results, wait = wait })
end

local function post(results, wait)
	return pcall(HttpService.RequestAsync, HttpService, {
		Url = BASE .. "/poll",
		Method = "POST",
		Headers = { ["Content-Type"] = "application/json", ["X-Roblox-MCP"] = VERSION, ["X-Roblox-MCP-Token"] = TOKEN },
		Body = encodeBody(results, wait),
	})
end

----------------------------------------------------------------------------
-- Worker: runs commands in order on its own thread, so the poll loop keeps
-- listening (for cancel) while a long command runs.
----------------------------------------------------------------------------
local queue = {}      -- commands waiting to run
local outbox = CFG.carry or {} -- results not yet delivered (carried over on reload)
local current = nil   -- command running now
local idle = true
local worker
local enqueue

local function flush()
	if #outbox == 0 then return end
	local batch = outbox
	outbox = {}
	local ok, res = post(batch, false)
	if ok and res.Success then
		local okj, data = pcall(HttpService.JSONDecode, HttpService, res.Body)
		if okj and type(data) == "table" then enqueue(data.commands) end
	else
		for _, r in ipairs(batch) do outbox[#outbox + 1] = r end -- the poll loop retries
	end
end

local function workerLoop()
	while true do
		local cmd = running and table.remove(queue, 1) or nil
		if not cmd then
			idle = true
			coroutine.yield()
			idle = false
		else
			current = cmd
			local r = runCommand(cmd)
			current = nil
			outbox[#outbox + 1] = r
			if #queue == 0 then flush() end
		end
	end
end
worker = coroutine.create(workerLoop)

local function cancel(target)
	for i, q in ipairs(queue) do
		if q.id == target then
			table.remove(queue, i)
			outbox[#outbox + 1] = { id = target, ok = false, error = "cancelled before it ran" }
			return
		end
	end
	if current and current.id == target and coroutine.status(worker) == "suspended" and not idle then
		pcall(task.cancel, worker)
		if openRecording then
			pcall(CHS.FinishRecording, CHS, openRecording, Enum.FinishRecordingOperation.Cancel)
			openRecording = nil
		end
		inTxn = false
		current = nil
		outbox[#outbox + 1] = { id = target, ok = false, error = "cancelled after the timeout; its changes were rolled back" }
		worker = coroutine.create(workerLoop)
		idle = true
		task.spawn(worker)
	end
end

enqueue = function(cmds)
	for _, cmd in ipairs(cmds or {}) do
		if cmd.op == "cancel" then
			cancel(cmd.args and cmd.args.id)
		else
			queue[#queue + 1] = cmd
		end
	end
	if #queue > 0 and idle and coroutine.status(worker) == "suspended" then
		task.spawn(worker)
	end
end
task.spawn(worker) -- start it; it parks itself until there is work

local connected = false
local tokenWarned = false

task.spawn(function()
	local backoff = 0.5
	while running do
		if not CFG.isEnabled() then
			task.wait(1)
			continue
		end
		local sent = outbox
		outbox = {}
		local ok, res = post(sent, true)
		if not running then break end
		if ok and res.Success then
			backoff = 0.5
			if not connected then
				connected = true
				if DM == "Edit" then print("[Rust MCP] connected to " .. BASE .. " (core " .. CFG.hash .. ")") end
			end
			local okj, data = pcall(HttpService.JSONDecode, HttpService, res.Body)
			if okj and type(data) == "table" then
				if data.core and data.core ~= CFG.hash then
					-- the server was updated: hand over to the new core
					running = false
					for _, r in ipairs(sent) do outbox[#outbox + 1] = r end
					CFG.reload(outbox)
					break
				end
				enqueue(data.commands)
			end
		else
			for _, r in ipairs(sent) do outbox[#outbox + 1] = r end
			if ok and res.StatusCode == 403 and not tokenWarned then
				tokenWarned = true
				if DM == "Edit" then warn("[Rust MCP] the server rejected this plugin's token: run `rust-roblox-mcp install` again and restart Studio") end
			end
			if connected then
				connected = false
				if DM == "Edit" then warn("[Rust MCP] disconnected, retrying") end
			end
			task.wait(backoff)
			backoff = math.min(backoff * 2, 1)
		end
	end
end)

return {
	hash = CFG.hash,
	stop = function()
		running = false
		pcall(function() logConn:Disconnect() end)
	end,
}
