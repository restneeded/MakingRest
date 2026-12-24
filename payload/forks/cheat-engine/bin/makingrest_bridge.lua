-- MakingRest's newline-delimited JSON bridge for the pinned Cheat Engine 7.5 fork.
-- Loaded from main.lua. In --bridge mode cheatengine.lpr hides the UI and skips the
-- unrelated upstream autorun directory before this script starts the pipe server.

local json = dofile(getCheatEngineDir() .. 'lua/json.lua')
local pipeName = os.getenv('MAKINGREST_CE_PIPE') or 'makingrest-ce-bridge'
local maxRequestBytes = 16 * 1024 * 1024
local attachedPid = nil

local function fail(code, message, fix)
  return {
    ok = false,
    code = code or 'CeError',
    message = tostring(message),
    fix = fix or 'check the target process and the MakingRest CE bridge request',
  }
end

local function address(value)
  if type(value) == 'number' then return value end
  if type(value) ~= 'string' then return nil end
  local text = value:gsub('%s+', '')
  local hex = text:match('^0[xX]([0-9a-fA-F]+)$')
  if hex then return tonumber(hex, 16) end
  return tonumber(text)
end

local function pid(value)
  local result = tonumber(value)
  if not result or result < 0 or result % 1 ~= 0 then return nil end
  return result
end

local function attach(value)
  local target = pid(value)
  if not target then return nil, fail('CeBadRequest', 'pid must be a non-negative integer') end
  if attachedPid ~= target then
    openProcess(target)
    attachedPid = target
  end
  return target
end

local function bytesToHex(bytes)
  local out = {}
  for i = 1, #bytes do out[i] = string.format('%02x', bytes[i]) end
  return table.concat(out)
end

local function hexToBytes(hex)
  if type(hex) ~= 'string' then return nil end
  local text = hex:gsub('%s+', '')
  if #text % 2 ~= 0 or text:match('[^0-9a-fA-F]') then return nil end
  local out = {}
  for i = 1, #text, 2 do out[#out + 1] = tonumber(text:sub(i, i + 1), 16) end
  return out
end

local function protection(value)
  local p = tonumber(value) or 0
  local names = {
    [0x01] = 'noaccess', [0x02] = 'readonly', [0x04] = 'readwrite',
    [0x08] = 'writecopy', [0x10] = 'execute', [0x20] = 'execute_read',
    [0x40] = 'execute_readwrite', [0x80] = 'execute_writecopy',
  }
  return names[p] or string.format('0x%x', p)
end

local function regionKind(value)
  local t = tonumber(value) or 0
  if t == 0x1000000 then return 'image' end
  if t == 0x40000 then return 'mapped' end
  if t == 0x20000 then return 'private' end
  return ''
end

local function script(lua)
  if type(lua) ~= 'string' then return fail('CeBadRequest', 'lua must be a string') end
  local chunk, err = loadstring(lua)
  if not chunk then return fail('CeScriptError', err) end
  local results = { pcall(chunk) }
  if not results[1] then return fail('CeScriptError', results[2]) end
  return { ok = true, result = results[2] }
end

local function dispatch(request)
  local op = request.op
  if op == 'ping' then return { ok = true, version = '7.5-mr.1' } end
  if op == 'stop' then return { ok = true, stopping = true } end
  if op == 'script' then return script(request.lua) end

  local target, attachError = attach(request.pid)
  if not target then return attachError end
  if op == 'attach' then return { ok = true } end

  if op == 'read' then
    local addr = address(request.addr)
    local len = tonumber(request.len)
    if not addr or not len or len < 0 or len % 1 ~= 0 then
      return fail('CeBadRequest', 'read needs a numeric addr and non-negative integer len')
    end
    if len > maxRequestBytes then return fail('CeBadRequest', 'read is too large') end
    if len == 0 then return { ok = true, bytes = '' } end
    local bytes = readBytes(addr, len, true)
    if not bytes then return fail('CeReadFailed', string.format('could not read %d bytes at 0x%x', len, addr)) end
    return { ok = true, bytes = bytesToHex(bytes) }
  end

  if op == 'write' then
    local addr = address(request.addr)
    local bytes = hexToBytes(request.bytes)
    if not addr or not bytes then return fail('CeBadRequest', 'write needs addr and an even-length hex bytes string') end
    if #bytes == 0 then return { ok = true } end
    local written = writeBytes(addr, bytes)
    if written ~= #bytes then return fail('CeWriteFailed', string.format('could not write %d bytes at 0x%x', #bytes, addr)) end
    return { ok = true }
  end

  if op == 'regions' then
    local rows = enumMemoryRegions()
    local regions = {}
    for _, row in ipairs(rows or {}) do
      regions[#regions + 1] = {
        base = row.BaseAddress,
        size = row.RegionSize,
        protection = protection(row.Protect),
        state = tonumber(row.State) == 0x1000 and 'commit' or 'free',
        kind = regionKind(row.Type),
      }
    end
    setmetatable(regions, { isArray = true })
    return { ok = true, regions = regions }
  end

  if op == 'modules' then
    local rows = enumModules(target)
    local modules = {}
    for _, row in ipairs(rows or {}) do
      local size = nil
      pcall(function() size = getModuleSize(row.Name) end)
      modules[#modules + 1] = {
        name = row.Name,
        base = row.Address,
        size = size or 0,
        path = row.PathToFile or '',
      }
    end
    setmetatable(modules, { isArray = true })
    return { ok = true, modules = modules }
  end

  if op == 'trace' then
    return fail(
      'TraceUnavailable',
      'the CE Lua bridge could not acquire a hardware write watchpoint',
      'use static xrefs to find likely writers, or allow CE debugger attachment'
    )
  end

  return fail('CeBadRequest', 'unknown bridge op: ' .. tostring(op))
end

local function synchronizedDispatch(request)
  local packed = synchronize(function()
    local ok, result = pcall(dispatch, request)
    if ok then return { ok = true, data = result } end
    return { ok = false, err = tostring(result) }
  end)
  if packed and packed.ok then return packed.data end
  return fail('CeError', packed and packed.err or 'CE main-thread dispatch failed')
end

local function readLine(pipe)
  local parts = {}
  local length = 0
  while true do
    local byte = pipe.readByte()
    if byte == nil then return nil end
    if byte == 10 then return table.concat(parts) end
    if byte ~= 13 then
      length = length + 1
      if length > maxRequestBytes then return nil end
      parts[#parts + 1] = string.char(byte)
    end
  end
end

local server = {}
server.thread = createThread(function(thread)
  while not thread.Terminated do
    local pipe = createPipe(pipeName, 65536, 65536)
    if pipe and pipe.valid then
      pipe.acceptConnection()
      local line = readLine(pipe)
      local request = nil
      local response = nil
      if line then
        local ok, decoded = pcall(json.decode, line)
        if ok and type(decoded) == 'table' then request = decoded end
      end
      if request then
        response = synchronizedDispatch(request)
      else
        response = fail('CeBadRequest', 'expected one newline-delimited JSON object')
      end
      pipe.writeString(json.encode(response) .. '\n', false)
      local stopping = request and request.op == 'stop'
      pipe.destroy()
      if stopping then
        synchronize(function()
          MainForm.hide()
          getApplication().terminate()
        end)
        break
      end
    else
      sleep(100)
    end
  end
end)
