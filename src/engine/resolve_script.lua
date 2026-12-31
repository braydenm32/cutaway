-- Cutaway - Build project from a recording
--
-- In DaVinci Resolve: Workspace > Scripts > Cutaway - Build project from a recording.
-- After Open in Resolve in Cutaway it builds that take straight away;
-- otherwise pick a take folder recorded by Cutaway (it starts at the latest take).
-- You get a new project named after the take, at the take's frame rate and size
-- (or, when a project from the same show and day is open, the choice to add the
-- take to it, in a bin of its own),
-- with bins for the cameras, the program and the audio, proxies linked,
-- and the live edit as a timeline: your cuts on V1, every camera (and the
-- program) full length on its own track above, switched off, all in sync,
-- the sound below, and the markers.
--
-- Installed (and kept up to date) by Cutaway's Open in Resolve, or from
-- Record & stream > Quality and files > Editing. Works in the free Resolve.

local resolve = resolve or (Resolve and Resolve()) or bmd.scriptapp("Resolve")
if not resolve then
  print("Cutaway: run this from DaVinci Resolve (Workspace > Scripts).")
  return
end
local fusion = fu or resolve:Fusion()
local sep = package.config:sub(1, 1)

-- A box in Resolve with the message (Resolve's Console is out of sight, so
-- what happened, and above all what went wrong, would go unseen).
local function popup(text)
  local ui = fusion.UIManager
  local disp = bmd.UIDispatcher(ui)
  local win = disp:AddWindow({ ID = "CutawayMessage", WindowTitle = "Cutaway", Geometry = { 300, 300, 520, 150 } }, ui:VGroup({
    ui:Label({ ID = "Text", Text = text, WordWrap = true }),
    ui:HGroup({ Weight = 0, ui:HGap(0, 1), ui:Button({ ID = "OK", Text = "OK" }) }),
  }))
  win.On.OK.Clicked = function() disp:ExitLoop() end
  win.On.CutawayMessage.Close = function() disp:ExitLoop() end
  win:Show()
  disp:RunLoop()
  win:Hide()
end

-- `show`: also in a box (the outcome; progress notes only go to the Console).
local function say(text, show)
  print("Cutaway: " .. text)
  if show then
    local text_shown = text:sub(1, 1):upper() .. text:sub(2)
    pcall(popup, text_shown)
  end
end

-- Where Cutaway keeps its notes (next to its settings).
local function cutaway_dirs()
  local test = rawget(_G, "cutaway_test_dirs")
  if test then
    return test
  end
  local dirs = {}
  local home = os.getenv("HOME")
  local appdata = os.getenv("APPDATA")
  local xdg = os.getenv("XDG_CONFIG_HOME")
  if home then
    table.insert(dirs, home .. "/Library/Application Support/Cutaway")
  end
  if xdg and xdg ~= "" then
    table.insert(dirs, xdg .. "/cutaway")
  end
  if home then
    table.insert(dirs, home .. "/.config/cutaway")
  end
  if appdata then
    table.insert(dirs, appdata .. "\\Cutaway")
  end
  return dirs
end

-- A file read the way Windows' own programs read it. Lua's io.open takes a
-- name in the PC's regional alphabet there, and Cutaway's names are UTF-8, so
-- a folder such as "Café" isn't found by it.
local function read_windows(path)
  local ffi = require("ffi")
  ffi.cdef([[
    int __stdcall MultiByteToWideChar(uint32_t page, uint32_t flags, const char *from, int length, wchar_t *to, int size);
    void * __stdcall CreateFileW(const wchar_t *name, uint32_t access, uint32_t share, void *security, uint32_t how, uint32_t flags, void *template);
    int __stdcall ReadFile(void *file, void *to, uint32_t size, uint32_t *got, void *overlapped);
    int __stdcall CloseHandle(void *file);
  ]])
  local C = ffi.C
  -- (65001: UTF-8; 8: a name that isn't UTF-8 is refused, not guessed at.)
  local size = C.MultiByteToWideChar(65001, 8, path, -1, nil, 0)
  if size <= 0 then
    return nil
  end
  local name = ffi.new("wchar_t[?]", size)
  C.MultiByteToWideChar(65001, 8, path, -1, name, size)
  -- (To read, whoever else has it open; it must be there already.)
  local file = C.CreateFileW(name, 0x80000000, 7, nil, 3, 0x80, nil)
  if file == nil or file == ffi.cast("void *", ffi.cast("intptr_t", -1)) then
    return nil
  end
  local buffer, got, parts = ffi.new("char[?]", 65536), ffi.new("uint32_t[1]"), {}
  while C.ReadFile(file, buffer, 65536, got, nil) ~= 0 and got[0] > 0 do
    table.insert(parts, ffi.string(buffer, got[0]))
  end
  C.CloseHandle(file)
  return table.concat(parts)
end

-- All of a file, or nil.
local function read_file(path)
  local f = io.open(path, "rb")
  if f then
    local text = f:read("*a")
    f:close()
    return text
  end
  if sep == "\\" then
    local ok, text = pcall(read_windows, path)
    return ok and text or nil
  end
  return nil
end

local function first_lines(path)
  local text = read_file(path)
  if not text then
    return nil
  end
  local lines = {}
  for line in text:gmatch("([^\n]*)\n?") do
    table.insert(lines, (line:gsub("\r$", "")))
    if #lines == 2 then
      break
    end
  end
  return lines[1], lines[2]
end

-- Open in Resolve leaves a note: build this take now. Fresh (under 15
-- minutes) it's used, without asking; either way it's used up.
local function take_to_build()
  for _, dir in ipairs(cutaway_dirs()) do
    local path = dir .. sep .. "resolve-build.txt"
    local folder, when = first_lines(path)
    if folder then
      os.remove(path)
      local age = os.time() - (tonumber(when) or 0)
      if folder ~= "" and age >= -60 and age < 15 * 60 then
        return folder
      end
    end
  end
  return nil
end

-- Cutaway notes the latest take here.
local function latest_take()
  for _, dir in ipairs(cutaway_dirs()) do
    local folder = first_lines(dir .. sep .. "last-take.txt")
    if folder and folder ~= "" then
      return folder
    end
  end
  return nil
end

local function list(folder, pattern)
  local out = {}
  for _, entry in ipairs(bmd.readdir(folder .. sep .. pattern) or {}) do
    if not entry.IsDir then
      table.insert(out, folder .. sep .. entry.Name)
    end
  end
  table.sort(out)
  return out
end

local function take_file(folder)
  return list(folder, "*(Resolve).lua")[1]
end

local function file_name(path)
  return (tostring(path):match("[^/\\]+$")) or tostring(path)
end

-- Rescued after a crash (its Take.txt says so).
local function rescued_take(dir)
  local first = first_lines(dir .. sep .. "Take.txt")
  return first ~= nil and first:find("(recovered)", 1, true) ~= nil
end

-- A take without Cutaway's take file: its videos, sound and .fcpxml.
local function take_from_folder(folder)
  local t = { name = file_name(folder), folder = folder, cameras = {}, audio = {}, proxies = {}, markers = {} }
  local seen = {}
  for _, pattern in ipairs({ "*.mp4", "*.mov", "*.MP4", "*.MOV" }) do
    for _, p in ipairs(list(folder, pattern)) do
      if not seen[p] then
        seen[p] = true
        table.insert(t.cameras, p)
      end
    end
  end
  if #t.cameras == 0 then
    return nil
  end
  -- The program first.
  table.sort(t.cameras, function(a, b)
    local pa, pb = file_name(a):find("^Program") ~= nil, file_name(b):find("^Program") ~= nil
    if pa ~= pb then
      return pa
    end
    return a < b
  end)
  for _, pattern in ipairs({ "*.wav", "*.WAV" }) do
    for _, p in ipairs(list(folder, pattern)) do
      if not seen[p] then
        seen[p] = true
        table.insert(t.audio, p)
      end
    end
  end
  t.timeline = list(folder, "*.fcpxml")[1]
  return t
end

-- The take file is only a table of names and numbers, so it's read with
-- nothing else to reach: a take folder someone sends can't run anything on
-- this computer through it (no files, no programs, no Resolve).
local function read_take(file)
  local text = read_file(file)
  if not text then return nil end
  if text:sub(1, 1) == "\27" then return nil end -- compiled Lua, not text
  local env = {}
  local chunk
  if setfenv then
    chunk = loadstring(text, "=take")
    if chunk then setfenv(chunk, env) end
  else
    chunk = load(text, "=take", "t", env)
  end
  if not chunk then return nil end
  return chunk()
end

local folder = take_to_build()
if not folder then
  folder = fusion:RequestDir(latest_take() or "")
end
if not folder or folder == "" then
  say("no folder chosen.")
  return
end
folder = folder:gsub("[/\\]+$", "")
local take
local file = take_file(folder)
if file then
  local ok, t = pcall(read_take, file)
  if not ok or type(t) ~= "table" then
    say("couldn't read " .. file, true)
    return
  end
  take = t
else
  take = take_from_folder(folder)
  if not take then
    say("that folder isn't a Cutaway recording (there are no videos in it). Pick the recording's own folder, the one with Program.mp4 in it.", true)
    return
  end
end

-- The take may have moved (copied to another drive): its files are in the
-- folder picked, wherever they were recorded.
local function here(path)
  if type(path) ~= "string" or type(take.folder) ~= "string" then
    return path
  end
  local was = take.folder
  local head = path:sub(1, #was)
  local same = head == was
  if not same and sep == "\\" then
    same = head:gsub("/", "\\"):lower() == was:gsub("/", "\\"):lower()
  end
  if not same then
    return path
  end
  local rest = path:sub(#was + 1):gsub("[/\\]", sep)
  return folder .. rest
end
local function all_here(paths)
  local out = {}
  for i, p in ipairs(paths or {}) do
    out[i] = here(p)
  end
  return out
end
take.cameras = all_here(take.cameras)
take.audio = all_here(take.audio)
take.timeline = here(take.timeline)
take.sound = here(take.sound)
for _, s in ipairs(take.sounds or {}) do
  s.file = here(s.file)
end
for _, c in ipairs(take.edit or {}) do
  c.file = here(c.file)
end
for _, a in ipairs(take.angles or {}) do
  a.file = here(a.file)
end
local proxies = {}
for k, v in pairs(take.proxies or {}) do
  proxies[here(k)] = here(v)
end
take.proxies = proxies

local pm = resolve:GetProjectManager()

-- "My_Show_2026-11-01_20-04-12" -> "My_Show", "2026-11-01": the show and the day.
local function show_and_day(n)
  if type(n) ~= "string" then
    return nil
  end
  local show, day = n:match("^(.-)_(%d%d%d%d%-%d%d%-%d%d)_%d%d%-%d%d%-%d%d")
  return show, day
end

-- A question with two answers, in a box in Resolve. nil when there's no box.
local function ask(text, first, second)
  local test = rawget(_G, "cutaway_test_choose")
  if test then
    return test(text, first, second)
  end
  local ui = fusion.UIManager
  local disp = bmd.UIDispatcher(ui)
  local answer = nil
  local win = disp:AddWindow({ ID = "CutawayAsk", WindowTitle = "Cutaway", Geometry = { 300, 300, 520, 160 } }, ui:VGroup({
    ui:Label({ ID = "Text", Text = text, WordWrap = true }),
    ui:HGroup({ Weight = 0, ui:HGap(0, 1), ui:Button({ ID = "Second", Text = second }), ui:Button({ ID = "First", Text = first }) }),
  }))
  win.On.First.Clicked = function()
    answer = first
    disp:ExitLoop()
  end
  win.On.Second.Clicked = function()
    answer = second
    disp:ExitLoop()
  end
  win.On.CutawayAsk.Close = function() disp:ExitLoop() end
  win:Show()
  disp:RunLoop()
  win:Hide()
  return answer
end

-- A project Cutaway made for the same show on the same day is open (an
-- earlier take, before a break): offer to add this take to it.
local project = nil
local adding = false
local open = pm.GetCurrentProject and pm:GetCurrentProject() or nil
local open_name = open and open.GetName and open:GetName() or nil
local show, day = show_and_day(take.name)
local open_show, open_day = show_and_day(open_name)
if show and open_show == show and open_day == day and open_name ~= take.name then
  local ok, answer = pcall(ask, "The project \"" .. open_name .. "\" (the same show, the same day) is open. Add this recording to it, or make a new project?", "Add to this project", "New project")
  if ok and answer == "Add to this project" then
    project = open
    adding = true
  end
end
local name = take.name
if adding then
  name = open_name
else
  project = pm:CreateProject(name)
  if not project then
    name = take.name .. " " .. os.date("%H%M%S")
    project = pm:CreateProject(name)
  end
end
if not project then
  say("Resolve couldn't make a project called " .. name, true)
  return
end
-- The take's frame rate and picture size, before any media or timeline
-- (a project being added to keeps its own).
if take.fps and not adding then
  local fps = tostring(take.fps)
  project:SetSetting("timelineFrameRate", fps)
  project:SetSetting("timelinePlaybackFrameRate", fps)
end
if take.width and take.height and not adding then
  project:SetSetting("timelineResolutionWidth", tostring(take.width))
  project:SetSetting("timelineResolutionHeight", tostring(take.height))
end

local pool = project:GetMediaPool()
local root = pool:GetRootFolder()
if adding then
  -- This take's own bin, with its cameras, audio and live edit inside.
  root = pool:AddSubFolder(root, take.name) or root
end
local function bin(title, files)
  if #files == 0 then
    return nil, {}
  end
  local b = pool:AddSubFolder(root, title)
  pool:SetCurrentFolder(b)
  local items = pool:ImportMedia(files) or {}
  return b, items
end

local cameras_bin, cameras = bin("Cameras", take.cameras or {})
local _, sounds = bin("Audio", take.audio or {})

-- Proxies (small copies) for smooth editing.
local linked = 0
for _, item in ipairs(cameras) do
  local path = item:GetClipProperty("File Path")
  local proxy = take.proxies and take.proxies[path]
  if proxy and item:LinkProxyMedia(proxy) then
    linked = linked + 1
  end
end

-- The media pool's clips by file (and by name, should Resolve spell the
-- path its own way).
local function norm(p)
  p = tostring(p or ""):gsub("\\", "/")
  if sep == "\\" then
    p = p:lower()
  end
  return p
end
local by_path, by_name = {}, {}
for _, group in ipairs({ cameras, sounds }) do
  for _, item in ipairs(group) do
    local p = item:GetClipProperty("File Path")
    if type(p) == "string" and p ~= "" then
      by_path[norm(p)] = item
      by_name[norm(file_name(p))] = item
    end
  end
end
local function item_for(path)
  if not path then
    return nil
  end
  return by_path[norm(path)] or by_name[norm(file_name(path))]
end

local timeline_name = take.name .. " (live edit)"
local how = nil -- how the live edit was made
local partial = nil -- the timeline being built, until it's done
local switched_off = true

-- The live edit, laid down clip by clip through Resolve's own scripting:
-- V1 the cuts, then every angle on its own track, the sound on A1.
local function build_live_edit()
  if type(take.edit) ~= "table" or #take.edit == 0 then
    return nil, "this recording has no cut list"
  end
  for _, c in ipairs(take.edit) do
    if not item_for(c.file) then
      return nil, "couldn't find " .. file_name(c.file) .. " in the media pool"
    end
  end
  pool:SetCurrentFolder(root)
  local tl = pool:CreateEmptyTimeline(timeline_name)
  if not tl then
    return nil, "Resolve couldn't make an empty timeline"
  end
  partial = tl
  project:SetCurrentTimeline(tl)
  local base = tl:GetStartFrame() or 0
  local function fail(why)
    return nil, why
  end
  -- endFrame is the last frame used (inclusive); checked on the first
  -- shot, and the other way round if this Resolve counts it differently.
  local inclusive = true
  local function place(item, from, to, at, track, media)
    local info = {
      mediaPoolItem = item,
      startFrame = from,
      endFrame = inclusive and (to - 1) or to,
      recordFrame = base + at,
      trackIndex = track,
      mediaType = media,
    }
    local got = pool:AppendToTimeline({ info })
    return got and got[1]
  end
  -- A close-up Cutaway saved as a crop of the wide camera: that camera's
  -- clip, zoomed and moved (and trimmed) to frame the same shot.
  local function frame(placed, c)
    if not placed or not c.zoom or not placed.SetProperty then
      return
    end
    pcall(function()
      placed:SetProperty("ZoomGang", true)
      placed:SetProperty("ZoomX", c.zoom)
      placed:SetProperty("ZoomY", c.zoom)
      placed:SetProperty("Pan", c.pan or 0)
      placed:SetProperty("Tilt", c.tilt or 0)
      if c.crop then
        placed:SetProperty("CropLeft", c.crop.left)
        placed:SetProperty("CropRight", c.crop.right)
        placed:SetProperty("CropTop", c.crop.top)
        placed:SetProperty("CropBottom", c.crop.bottom)
      end
    end)
  end
  for i, c in ipairs(take.edit) do
    local item = item_for(c.file)
    local placed = place(item, c.from, c.to, c.at, 1, 1)
    if not placed then
      return fail("Resolve didn't take shot " .. i .. " (" .. tostring(c.scene) .. ")")
    end
    if i == 1 and c.to - c.from == c.length and placed.GetDuration then
      local d = placed:GetDuration()
      if d and d == c.length - 1 then
        inclusive = false
        tl:DeleteClips({ placed })
        placed = place(item, c.from, c.to, c.at, 1, 1)
        if not placed then
          return fail("Resolve didn't take the first shot")
        end
      end
    end
    frame(placed, c)
  end
  pcall(function()
    tl:SetTrackName("video", 1, "Live edit")
  end)
  -- Every angle, full length, from where it starts (the start, unless its
  -- camera joined during the take): in parallel, in sync.
  for k, a in ipairs(take.angles or {}) do
    local item = item_for(a.file)
    if item and a.frames and a.frames > 0 then
      local track = k + 1
      while (tl:GetTrackCount("video") or 0) < track do
        if not tl:AddTrack("video") then
          break
        end
      end
      if (tl:GetTrackCount("video") or 0) >= track then
        -- (A crop starts part way into its wide camera's file when its
        -- close-up joined later.)
        local from = a.from or 0
        local placed = place(item, from, from + a.frames, a.at or 0, track, 1)
        frame(placed, a)
        if placed then
          pcall(function()
            tl:SetTrackName("video", track, a.name)
          end)
          -- Switched off, so the live edit below is what plays.
          local off = pcall(function()
            assert(tl:SetTrackEnable("video", track, false))
          end)
          if not off then
            off = pcall(function()
              assert(placed:SetClipEnabled(false))
            end)
          end
          if not off then
            switched_off = false
          end
        end
      end
    end
  end
  -- The sound under it all.
  local sound = item_for(take.sound)
  if sound then
    pcall(function()
      tl:SetTrackName("audio", 1, "Mix")
    end)
    if take.sounds then
      -- The program's own, in more than one file.
      for _, s in ipairs(take.sounds) do
        local part = item_for(s.file)
        if part then
          place(part, 0, s.frames, s.at, 1, 2)
        end
      end
    else
      local last = take.edit[#take.edit]
      place(sound, 0, take.frames or (last.at + last.length), 0, 1, 2)
    end
  end
  partial = nil
  return tl
end

local timeline = nil
local why_failed = nil
local ok, built, why = pcall(build_live_edit)
if ok and built then
  timeline = built
  how = "api"
else
  if not ok then
    why = tostring(built)
  end
  -- Half a timeline is no use: away with it, before the .fcpxml comes in.
  if partial then
    pcall(function()
      pool:DeleteTimelines({ partial })
    end)
    partial = nil
  end
  if take.edit then
    say("building the live edit clip by clip didn't work (" .. tostring(why) .. "); importing the .fcpxml instead.")
  end
  why_failed = why
end

-- Otherwise: the .fcpxml (Resolve brings in the live edit and every angle).
if not timeline and take.timeline then
  pool:SetCurrentFolder(root)
  timeline = pool:ImportTimelineFromFile(take.timeline, {
    timelineName = timeline_name,
    importSourceClips = false,
    sourceClipsFolders = { cameras_bin },
  })
  if not timeline then
    -- Some versions want to bring the clips in themselves.
    timeline = pool:ImportTimelineFromFile(take.timeline, { timelineName = timeline_name })
  end
  if timeline then
    how = "fcpxml"
  end
end
if timeline then
  project:SetCurrentTimeline(timeline)
  local have = timeline:GetMarkers() or {}
  local count = 0
  for _ in pairs(have) do
    count = count + 1
  end
  if count == 0 then
    for _, m in ipairs(take.markers or {}) do
      timeline:AddMarker(m.frame, "Blue", m.name, "", 1)
    end
  end
end

pm:SaveProject()
local parts = { #cameras .. " video files", #(take.audio or {}) .. " audio files" }
if linked > 0 then
  table.insert(parts, linked .. " proxies")
end
if how == "api" then
  local note = "the live edit on V1 with every camera on its own track above"
  if switched_off then
    note = note .. " (switched off: turn one on to use it)"
  else
    note = note .. " (switch tracks V2 and up off to see the live edit)"
  end
  table.insert(parts, note)
elseif how == "fcpxml" then
  table.insert(parts, "the live edit")
end
local done
if adding then
  done = "added " .. take.name .. " to the project \"" .. name .. "\" (in its own bin) with " .. table.concat(parts, ", ") .. "."
else
  done = "made the project \"" .. name .. "\" with " .. table.concat(parts, ", ") .. "."
end
say(done)
if not timeline then
  local why
  if take.edit or take.timeline then
    why = "Resolve couldn't build the live edit" .. (why_failed and (" (" .. tostring(why_failed) .. ")") or "") .. ". The cameras, program and sound are all in the project's bins"
    if take.timeline then
      why = why .. "; you can try File > Import > Timeline with " .. file_name(take.timeline)
    end
    why = why .. "."
  elseif rescued_take(folder) then
    why = "this recording was rescued after Cutaway stopped while recording, and its switches weren't saved (it was recorded with an older Cutaway), so there's no live edit to build. The cameras, program and sound are all in the project's bins."
  else
    why = "there's no live edit for this recording (Cutaway saves it when Record & stream > Quality and files > Editing > Editor timelines is on). The cameras, program and sound are all in the project's bins."
  end
  say(why)
  done = done .. "\n\n" .. why:sub(1, 1):upper() .. why:sub(2)
end
pcall(popup, done:sub(1, 1):upper() .. done:sub(2))
