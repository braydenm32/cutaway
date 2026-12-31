-- A stand-in for DaVinci Resolve's scripting API, for Cutaway's tests: runs
-- the "Build project from a recording" script against it and prints every call
-- that shapes the project, one per line.
--
--   luajit resolve_script_harness.lua <script> <config dir> <picker folder or -> <inclusive|exclusive|broken> [<open project or -> <answer>]
--
-- <config dir> is where Cutaway's notes are (resolve-build.txt,
-- last-take.txt). The folder picker answers <picker folder> ("-": cancel).
-- endFrame is counted inclusive (as Resolve documents it), exclusive, or
-- AppendToTimeline fails ("broken": the script falls back to the .fcpxml).
-- With CUTAWAY_TEST_WINDOWS set, files behave as on Windows: names with \\, an
-- io.open that finds no name with an accent, and Windows' own file calls
-- (LuaJIT only).

local script, config_dir, picker, mode = arg[1], arg[2], arg[3], arg[4] or "inclusive"
-- The project open in Resolve ("-": none) and what to answer when asked.
local open_project, answer = arg[5] or "-", arg[6] or "New project"
local real_print = print
local function out(...)
  local parts = {}
  for i = 1, select("#", ...) do
    parts[i] = tostring((select(i, ...)))
  end
  real_print(table.concat(parts, "\t"))
end

-- bmd.readdir: a real directory listing, with "*" patterns.
local function glob_to_pattern(g)
  return "^" .. g:gsub("[%^%$%(%)%%%.%[%]%+%-%?]", "%%%0"):gsub("%*", ".*") .. "$"
end
bmd = {
  readdir = function(path)
    local dir, pattern = path:match("^(.*)[/\\]([^/\\]*)$")
    local p = io.popen('ls -1 "' .. dir .. '" 2>/dev/null')
    local entries = {}
    for name in p:lines() do
      if name:match(glob_to_pattern(pattern)) then
        table.insert(entries, { Name = name, IsDir = false })
      end
    end
    p:close()
    return entries
  end,
}

local function item(path)
  local it = { path = path }
  function it:GetClipProperty(key)
    if key == "File Path" then
      return self.path
    end
  end
  function it:LinkProxyMedia(p)
    out("PROXY", self.path, p)
    return true
  end
  return it
end

local function timeline_item(info, length)
  local ti = { info = info }
  function ti:GetDuration()
    return length
  end
  function ti:SetClipEnabled(on)
    out("CLIPENABLED", tostring(on))
    return true
  end
  return ti
end

local function timeline(name)
  local tl = { name = name, video = 1, markers = {} }
  function tl:GetStartFrame()
    return 108000
  end
  function tl:GetTrackCount(kind)
    return kind == "video" and self.video or 1
  end
  function tl:AddTrack(kind)
    if kind == "video" then
      self.video = self.video + 1
    end
    return true
  end
  function tl:SetTrackName(kind, i, n)
    out("TRACKNAME", kind, i, n)
    return true
  end
  function tl:SetTrackEnable(kind, i, on)
    out("TRACKENABLE", kind, i, tostring(on))
    return true
  end
  function tl:DeleteClips(list)
    out("DELETECLIPS", #list)
    return true
  end
  function tl:GetMarkers()
    return self.markers
  end
  function tl:AddMarker(frame, color, n, note, dur)
    self.markers[frame] = n
    out("MARKER", frame, n)
    return true
  end
  return tl
end

local function base_name(p)
  return (p:match("[^/\\]+$"))
end

local pool = {}
function pool:GetRootFolder()
  return { name = "Master" }
end
function pool:AddSubFolder(_, n)
  out("BIN", n)
  return { name = n }
end
function pool:SetCurrentFolder(_)
  return true
end
function pool:ImportMedia(files)
  local items = {}
  for _, f in ipairs(files) do
    out("IMPORT", base_name(f))
    table.insert(items, item(f))
  end
  return items
end
function pool:CreateEmptyTimeline(n)
  out("TIMELINE", n)
  return timeline(n)
end
function pool:AppendToTimeline(list)
  if mode == "broken" then
    return nil
  end
  local got = {}
  for _, c in ipairs(list) do
    local length = c.endFrame - c.startFrame + (mode == "inclusive" and 1 or 0)
    out("APPEND", base_name(c.mediaPoolItem.path), "from=" .. c.startFrame, "end=" .. c.endFrame, "record=" .. c.recordFrame, "track=" .. c.trackIndex, "media=" .. tostring(c.mediaType))
    table.insert(got, timeline_item(c, length))
  end
  return got
end
function pool:DeleteTimelines(list)
  out("DELETETIMELINES", #list)
  return true
end
function pool:ImportTimelineFromFile(path, opts)
  out("IMPORTTIMELINE", base_name(path))
  return timeline(opts.timelineName)
end

local project = {}
function project:SetSetting(k, v)
  out("SETTING", k, v)
  return true
end
function project:GetMediaPool()
  return pool
end
function project:SetCurrentTimeline(tl)
  out("CURRENT", tl.name)
  return true
end

function project:GetName()
  return open_project
end

local pm = {}
function pm:GetCurrentProject()
  if open_project == "-" then
    return nil
  end
  return project
end
function pm:CreateProject(n)
  out("PROJECT", n)
  return project
end
function pm:SaveProject()
  out("SAVE")
  return true
end

resolve = {}
function resolve:GetProjectManager()
  return pm
end
fu = {
  RequestDir = function(_, start)
    out("PICKER", start)
    if picker == "-" then
      return nil
    end
    return picker
  end,
}
if os.getenv("CUTAWAY_TEST_WINDOWS") then
  local function local_path(p)
    return (p:gsub("\\", "/"))
  end
  package.config = "\\" .. package.config:sub(2)
  local open, remove, readdir = io.open, os.remove, bmd.readdir
  io.open = function(p, how)
    if p:find("[\128-\255]") then
      return nil
    end
    return open(local_path(p), how)
  end
  os.remove = function(p)
    return remove(local_path(p))
  end
  bmd.readdir = function(p)
    return readdir(local_path(p))
  end
  local ffi = require("ffi")
  local files = {}
  local function wide(p)
    local out, i = {}, 1
    while i <= #p do
      local b = p:byte(i)
      if b < 128 then
        table.insert(out, b)
        i = i + 1
      else -- (Two bytes is all the test uses.)
        table.insert(out, (b - 192) * 64 + p:byte(i + 1) - 128)
        i = i + 2
      end
    end
    table.insert(out, 0)
    return out
  end
  local C = {}
  function C.MultiByteToWideChar(page, _, from, length, to, size)
    assert(page == 65001 and length == -1)
    local w = wide(from)
    if to ~= nil then
      assert(size == #w)
      for i, c in ipairs(w) do
        to[i - 1] = c
      end
    end
    return #w
  end
  function C.CreateFileW(name)
    local p, i = {}, 0
    while name[i] ~= 0 do
      local c = tonumber(name[i])
      table.insert(p, c < 128 and string.char(c) or string.char(192 + math.floor(c / 64), 128 + c % 64))
      i = i + 1
    end
    local f = open(local_path(table.concat(p)), "rb")
    if not f then
      return ffi.cast("void *", ffi.cast("intptr_t", -1))
    end
    table.insert(files, f)
    out("WINDOWSOPEN", base_name(local_path(table.concat(p))))
    return ffi.cast("void *", #files)
  end
  function C.ReadFile(file, to, size, got)
    -- (A little at a time, as Windows may.)
    local text = files[tonumber(ffi.cast("intptr_t", file))]:read(math.min(size, 100)) or ""
    ffi.copy(to, text, #text)
    got[0] = #text
    return 1
  end
  function C.CloseHandle(file)
    files[tonumber(ffi.cast("intptr_t", file))]:close()
    return 1
  end
  package.loaded.ffi = setmetatable({ C = C }, { __index = ffi })
end

cutaway_test_dirs = { config_dir }
cutaway_test_choose = function(text, first, second)
  out("ASK", text, first, second)
  return answer
end

print = function(s)
  real_print("SAY\t" .. tostring(s))
end
dofile(script)
