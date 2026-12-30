[← The manual](README.md)

# What Cutaway does

Everything Cutaway can do, area by area. For the steps of a first show, see [Getting started](getting-started.md).

## What it does

### Sources

- **Any source, many at once.** Webcams, USB/Thunderbolt capture cards and
  cameras over HDMI capture (if QuickTime Player can see it, Cutaway can), the
  screen, or test pictures. There is no fixed limit; 4K sources are supported.
- **Screen capture: a screen, a window or an app.** In **Sources › All sources**,
  **＋ Add → Screen, window or app**, then pick it like sharing your screen
  in a video call: your displays drawn as they're arranged, or cards
  with a picture of each open window and app. A window keeps its shape (black
  around it), is found again by its title after a restart, and comes back by
  itself if it's closed and reopened. (An app on Windows is its biggest
  window; on a Mac, every window it has on that screen.)
- **Change the line-up mid-show.** Add, remove or change sources and audio
  inputs while recording or live: only what changed opens or closes, and the
  rest never blinks. Removing one while recording or streaming asks first (and, if it's on air,
  says what the program will show without it); its
  own file in that recording ends there (timelines know). One added mid-recording, or
  one that restarts (a camera plugged back in or set to another
  size), is in the program at once and gets a file of its own straight away,
  named for when it starts (`ISO_04_Cam_2 (from 00-20-14).mp4`) and placed
  right there in the timelines and the Resolve project. A camera you change
  while it's on air keeps its last picture on the program until its first new
  one arrives (for up to ten seconds). (Those files have no
  sound of their own; the mix is in the program and Mix.wav.) A few things
  still need recording and streaming stopped: the program's size, frame rate
  and background, and how sharp the monitors in Cutaway's window are. The
  codec and the encoder wait for the end of the recording: change one while
  you record and it goes back to what it was, and a message says why.
  A new name (in **Sources › People & names**, between recordings) doesn't
  restart a camera, a screen or a close-up at all: it keeps running, and
  close-ups cut from it stay where they are aimed. A player, a network or
  NDI source, a guest or a phone still restarts for a moment.
- **Network sources.** Take a feed from another computer, a phone app or an
  encoder over the network:
  - **RTMP in:** Cutaway runs its own RTMP server (`rtmp-in:1935/key`); point
    OBS, Larix, a hardware encoder or another Cutaway at it.
  - **SRT:** listen for a sender (`srt-in:9000`) or call one
    (`srt://host:port`), with an optional passphrase so only senders who
    know it get in and the feed is encrypted on the way.
  - **NDI:** any NDI source on the network (`ndi:Name`), once the free NDI
    runtime is installed (see [NDI](install.md#ndi)).
  - Each network source has a fixed latency buffer so its picture and sound
    stay in step with your cameras.
- **Remote guests by link.** Send a guest a link; they open it in their
  browser (computer, tablet or phone), allow the camera and mic, and join:
  no app, no account. Each guest spot is a source and an audio input. They
  hear the show without their own voice (mix-minus). They can hear your
  talkback and watch the program too, once you turn each of those on.
  A guest can share their screen too (the whole screen,
  one window or a browser tab), arriving as a source of its own while their
  camera stays on. Their page shows a red **ON AIR** light while they're in
  the program, and you can write them a note that pops up on it ("On in 2
  minutes"). Signal bars warn you when a guest's connection is
  struggling, before their picture freezes. If it drops, their page gets
  them back into the same spot by itself. They can change camera or mic while
  they're on, and someone without a webcam can join by voice. Cutaway reaches them through a
  free Cloudflare tunnel, so there's no router setup, or through Tailscale
  Funnel for links that stay the same from one show to the next (see
  [Remote guests](guests.md#remote-guests)). The guest page tells guests
  before they join that the show may be recorded or streamed.
- **Media player.** A source that plays a playlist of video files and still
  images, with sound: intros, stings, holding slides, B-roll. Play, pause,
  next and restart from its tile, the remote or MIDI; optionally restart when
  it goes on air. A file that can't be played is skipped, and the Log names it. Rename it in **Sources › People & names**, between
  recordings: keys, macros, MIDI pads and cues that use its name follow.
- **Devices that come back.** A camera, capture card or interface that's
  unplugged is marked offline and reopened automatically when it returns,
  without touching anything else. Its tile says what's happening: "Connecting"
  while a camera starts, "Reconnecting" for the first 20 seconds after its
  picture stops, and "NO SIGNAL" only once it really isn't there.
- **Several of the same camera.** Cameras that share a name are listed as
  "CamStream 4K", "CamStream 4K (2)", "CamStream 4K (3)", and each source
  remembers the exact camera you picked, so every one shows its own picture.
  They're numbered by the USB port they're plugged into: keep each camera in
  the same port and it keeps its number. If one is unplugged, its source
  waits for that camera (it never shows another source's camera) and goes
  back to it when it's plugged in again. Plug one into another port and its
  source finds it by name, or takes the one camera of that kind no other
  source uses, so check the pictures once before the show.
- **Check cameras:** in **Sources › All sources** (and under the status light's
  **Checks**, beside the Pre-show check), **Check cameras…** reads each
  camera's picture, and a sheet of white paper you hold in front of it, and
  says in plain words what to change on each camera so they all match:
  colour, brightness, flicker under room lights, black level, focus and
  grain. It only gives advice and nothing leaves your computer. See
  [Checking your cameras match](sources.md#checking-your-cameras-match).
- **Close-ups that follow people:** a close-up of part of one wide (ideally
  4K) camera that follows the people in it (everyone, the closest person, or
  whoever is on the left, in the middle or on the right) and glides to a
  new shot like a camera operator. Once it has been on air while you record
  or stream it stays with its
  person, even when two people cross, and leaves their name off if it isn't
  sure who's in it. It's a source like any other: switch
  it, record it, key it. Its tile says **FOLLOWING** and who (on a small
  tile just **FOLLOWING**); **AUTO** only ever means auto-switching.
- **Background removal without a green screen:** cut the people out of any
  source and put them over slides, a background image or another camera.
- **Frame fixes per source:** crop, mirror, brightness, contrast, saturation,
  warmth and tint,
  a **colour LUT** (`.cube`, e.g. a camera's log to Rec.709, with a strength),
  and a **green-screen key** with spill suppression.
- **Phone cameras:** scan a QR code with a phone and it becomes a camera:
  up to 1080p, straight over your Wi-Fi, screen kept on, reconnecting by
  itself (Safari on iPhone, Chrome on Android). See
  [Phone cameras](sources.md#phone-cameras).
- **PTZ cameras:** pan, tilt, zoom and presets for cameras that speak VISCA
  (over IP, TCP or UDP) or NDI, from a joystick in the **Close-ups & PTZ** panel on the Show screen, the
  phone remote, the Stream Deck, MIDI and OSC. In the panel, **Save here ▾**
  keeps the current shot as a preset, and **⌂ Home** sits on its own row,
  away from Zoom out: while that camera is on air it takes a one-second
  hold, and a close-up's **↶ Undo Home** glides back to the shot it had.
  A preset keeps its number when you remove another one, and a camera that
  hung up is connected to again at the next press.
  "PTZ" always means a real, motorised camera; the picture taken from part
  of a wider camera is always a "close-up".
- **Close-ups you aim:** a camera operator inside one wide (ideally 4K) camera:
  pan, tilt and zoom around its picture, with presets it glides to. Aim
  the presets in Sources › Close-ups & PTZ by dragging boxes on the wide picture; it starts
  on the first preset in its list.
- **Which one do I want?** The top of **Sources › Close-ups & PTZ** says it
  in four lines, each with the button that starts it: **Split into
  close-ups…** (two or three people share one camera), **＋ Close-up you
  aim**, **＋ Close-up that follows people**, and **A real PTZ camera ›**
  (a motorised camera on your network). **✕** closes the card for good;
  **Which one?** on the box below brings it back.
- **Split a camera into close-ups:** **Sources › Close-ups & PTZ** walks you
  through it: pick the camera and **＋ 2 close-ups** or **＋ 3 close-ups**, drag
  each box onto a person, then **Apply** on the bar at the
  bottom. (**⋯** on a camera's tile, right-click
  it, or **Split into close-ups…** under the list in Sources › All sources do the same.) Each
  person gets a close-up you aim of their own ("Cam 1 left", "Cam 1
  right"…), with a box on the wide picture to drag onto them and a name
  title to fill in. Each records to its own file, ready for the edit, or,
  lighter, as a crop of the wide camera's file in the editor timelines
  (its **Record** row: as a crop of Cam 1), to reframe there. Each
  close-up is sized to the part of the picture it shows (half a 4K camera
  is 1080p), so it stays sharp and is cheap to cut out. Applying also adds
  a scene "Cam 1: both" (or "all three") with the close-ups side by side,
  unless a scene of that name is already there. Split a camera that has
  close-ups already and the button says **Replace the close-ups with 2**
  (or 3), on its tile's **⋯** too: the new
  ones take their place (and their names), rather than adding "Cam 1 left
  2". A close-up set far bigger than the picture it really holds (a 4K file
  of a part of a 1080p camera) gets a ⚠ in Sources, and a note when you
  start recording.
- **Lists work the same everywhere:** video sources, audio inputs, graphics,
  stream destinations, rundown segments and macros all have the same buttons
  under the list: **＋ Add**, **Duplicate**, **Remove**, **↑** and **↓**
  (then any of their own, like **Split into close-ups…**). In Sources › All sources, **＋ Add**
  is a menu of every kind of source: **Camera or capture card** (the next
  one not in use yet), **Screen, window or app**, **Phone camera**, a single
  **Close-up you aim** or **Close-up that follows people**, **Network feed
  (SRT or RTMP)**, **NDI**, **Media player** and **Test picture** (and
  **Remote guest ›**, which takes you to Sources › Other ▾ › Guests, where guests are
  added with their sound). The other tabs' add buttons add just their own
  kind, and have **Duplicate** and **Remove** too; **↑** and **↓** are on
  All sources, where the order of the number keys shows.
- **See it as you change it:** in **Sources** each source shows its picture
  above its settings (the multiview's own, so nothing is opened twice). Crop,
  mirror and colour show as you change them; a source you've only just added,
  or changed in a way that restarts it, shows once you press **Apply**
  on the bar at the bottom (**Apply (restarts cameras)** when a source that's
  already running has to restart).
- **The Sources area** has tabs: **All sources** (every source, with **If it drops
  while on air** first), **Close-ups & PTZ** (close-ups you aim, close-ups that
  follow people and PTZ cameras), **People & names**, and under **Other ▾**
  **Guests**, **Network & phone feeds** (SRT, RTMP, NDI, phone cameras) and
  **Media & playlists** (media players, with ⏮ ⏯ ⏭ ⇤ for the one picked). It
  remembers the source you had picked, by name, on this computer. A source's
  page leaves out what can't apply to it: no **PTZ camera control** on a
  screen, a test picture, a media player, a phone or a guest, and no **If it
  drops while on air** on a test picture (one that was set before still
  shows, so you can undo it).

### Recording

- **One file per source (ISO recording)** plus a `Program` file with the
  switched show. Every file starts at the same instant, has a constant frame
  rate, and carries the program audio, so multicam sync in an editor is
  instant. A camera that has nothing to show yet when you press Record (it's
  off, or unplugged) gets its file when its first picture comes, named for
  when that is (`ISO_02_Host (from 00-04-10).mp4`) and placed right there in
  the timelines. One you restart while recording carries on at once in a new
  file, which shows its last picture until it's back.
- **If an encoder stops mid-recording** (the graphics card's encoder reports
  an error, say, or gives nothing back for 10 seconds), recording carries on by itself: that file ends there and plays up to that
  moment, and the rest goes into a new one named for when it starts
  (`Program (from 00-12-03).mp4`). Usually nothing is missing between them. A
  message says so once, `Take.txt` lists the files and any gap, and the
  timelines, the Resolve and REAPER projects, the backup copy and uploads all
  use every part. On **Automatic**, the encoder that stopped is tried again
  first, for about three seconds, and only then the next one on the list. If
  that's the processor's, a message says so, as it's slower. If nothing will
  start, a message says that picture isn't being recorded while Cutaway keeps
  trying. One that starts and fails over and over is given up after 8 short
  files in a row (or 100 files in all), and a message says so: stop, and
  record again. The sound's encoder starts again the same way, in the same
  files, and the status light says while there's no sound in them.
- **If the whole graphics driver restarts** (the screen goes black for a
  moment, on Windows), Cutaway can't draw the program any more until you quit
  and open it again: a message says so. What's recorded so far is safe: stop
  the recording first, then restart Cutaway.
- **Codecs:** H.264 or H.265 in MP4/MOV, or **Apple ProRes** 422 Proxy, LT,
  422 or HQ (in MOV) on Macs whose media engine encodes it.
- **Proxies:** optional small H.264 copies of every video file in a `Proxies`
  folder, for smooth editing on a laptop.
- **Backup drive:** optionally write a second copy of every file to another
  drive as it records. If the backup drive fails, the main recording carries
  on. A slow backup drive (a USB stick, an SD card) never holds up the main
  recording: if it falls too far behind, that file's backup stops and the
  Log says so. If the **main** drive fails, is unplugged or is about to fill,
  recording carries on to the backup drive by itself, with nothing missing
  from the files there. A message says so at once, and the status light
  stays amber until you stop. From then on the backup's copy is the
  recording: the timelines, the podcast copy, uploads and **Record & stream ›
  Recordings** all use it. A note in its folder (`USE THIS COPY.txt`) says so,
  and the main folder gets `MAIN COPY INCOMPLETE.txt` if its drive can still
  be written to. If a file's backup had stopped earlier, the message and the
  note say **most of the recording** instead of all of it, and name the files
  that go further on the main drive. Clips and guests' own recordings from
  before the main drive stopped are only there: they have no backup copy.
  Whatever a guest on a slow connection hadn't yet sent when the main drive
  stopped is missing from that guest's own recording. A
  file that has left the main drive doesn't go back to it during that
  recording, even if you plug it in again. A file on a full drive that can't
  be repaired yet is kept, and repaired when you next open Cutaway with some
  space there. If the backup drive stopped answering too, Cutaway looks at its
  copy when you next open it with that drive connected, and uses it if it's
  the longer one. Starting a recording still needs the main drive to be there.
  And a main drive that hangs without ever giving an error can't be told from a
  slow one, so saving, and quitting, can go on waiting for it.
- **A file that can't be saved on either drive** stops on its own while the
  others carry on. A message says which, and the status light stays amber
  and names it until you stop, or until it's recorded again in a new file (after
  you restart that camera, say). If nothing is being saved any more, the
  recording stops and says so.
- **Timecode:** every file is stamped with time-of-day timecode (and the WAVs
  with Broadcast WAV timestamps), so editors line them up automatically.
- **Markers:** press `M` (or the Marker button, the remote, MIDI) to mark a
  moment. Markers become chapters in the files, markers on the exported
  timelines, and a ready-to-paste YouTube chapter list.
- **Every input on its own track:** optionally, the Program file carries
  each audio input as its own (disabled) track after the mix, so an editor
  can re-balance the show without the WAVs.
- **No sleeping mid-show:** while recording or live, the computer and its
  screens stay awake, even when you only switch from a Stream Deck or the
  phone remote and nobody touches the laptop. The same goes, recording or
  not, while the program, the multiview or the teleprompter shows on a second
  screen or the virtual camera is on. After Stop, the computer (not
  the screens) stays awake until the recording is saved, its podcast made and
  its uploads sent.
- **Crash rescue:** the video files are written so that if Cutaway closes
  mid-recording everything up to about the last second is still there, and
  every file is put on the disk every few seconds as it records, so a power
  cut loses only the last few seconds; next
  time Cutaway opens it repairs the recording (the proxies too, and the files
  keep their timecode). Cutaway also keeps a small note in the recording folder
  as you record (`.take-journal.jsonl`, hidden): the switches, the markers
  and the files. So a rescued recording gets back what a normal Stop saves: the
  switch log, the editor timelines with your live edit, the file for
  Resolve, the markers and the chapters. Its Take.txt says it was rescued,
  with its date and length. After a normal Stop the note is removed. A
  file that hit a problem while recording (a drive hiccup, the disk
  filling at the very end) is repaired when the recording stops, so it still
  plays; the recording card says which file and why. If the drive is too full
  to repair it or to write the notes, free up some space and open Cutaway
  again with the same recording folder: it finishes the job then. The rescue
  message also says that Cutaway isn't recording (or live) any more, until
  you press Record or Go live again.
- **FAT32 drives:** starting a recording on a drive formatted as FAT32 (common on
  older USB sticks and SD cards) warns straight away, and so does the Pre-show check:
  no file there can be bigger than 4 GB, so a long recording would stop. The
  backup drive is checked too (its files would stop at 4 GB). Use exFAT,
  APFS or NTFS.
- **No accidental quits:** closing the window (or Cmd+Q, Quit in the Dock,
  Alt+F4) while recording or live, or while a recording is still saving, the
  podcast copy is being made or an upload is running, asks first, even with
  the window minimised (it comes back up to ask). Quitting anyway ends the
  broadcast, then finishes and saves the recording (and a clip that's still being
  saved) before anything else. A podcast copy being made
  stops and isn't saved (Mix.wav is kept). On a slow drive this takes a while: don't
  unplug the drive or switch off until Cutaway has gone from the Dock or the
  taskbar. With a scheduled YouTube event to end, the window stays and says
  what it's doing: **Saving your recording…** (or **Ending your live stream…**
  if you weren't recording), then the event (see
  [Scheduling a stream](running-a-show.md#scheduling-a-stream)). Cameras, sound
  devices and controllers are closed last, so one that has locked up costs ten
  seconds at most, never the recording. **Restart to update** waits
  for all of these too. Logging out or shutting down the Mac doesn't wait
  for an answer: Cutaway finishes and saves the recording and ends the
  broadcast, then quits. Shutting down, restarting or signing out of
  Windows does the same: Windows waits while Cutaway saves (after a few
  seconds it shows "Saving your recording" on its own screen), then carries
  on. Don't press **Shut down anyway** there. A podcast copy isn't made then;
  Mix.wav is kept.
- **Minimised:** a scheduled start, a macro's waits, saving your changes,
  uploads waiting while you're live, and keeping the computer awake all
  carry on while the window is minimised.
- **Desk changes are kept:** fader levels, inputs on or off, the
  transition, the right-hand column and your scene edits are saved a few
  seconds after you make them, so a crash doesn't lose them. If a saved show
  can't be written (another program has its file open, say), Cutaway says which
  one, and tries again when you quit.
- **Instant clips:** press **✂ Clip** (or `K`, a Stream Deck key, the
  remote) to save the last 30 seconds (your choice) of the program as its
  own file in the recording's `Clips` folder, while the recording carries on,
  for social media, a highlight or a blooper reel.
- **Audio sessions:** every recording also comes with a **REAPER** session and a
  **DAWproject** (opens in **Fender Studio Pro**/Studio One, Bitwig and
  Cubase) with every WAV on its own track, lined up, with the markers.
- **DaVinci Resolve project in two clicks:** press **Open in Resolve** on a
  recording, then in Resolve **Workspace → Scripts → Cutaway - Build project from
  a recording**: a new project at the recording's frame rate and size, with bins for
  the cameras and the audio, proxies linked, and a timeline with your live
  edit on V1, every camera (and the program) full length on its own track
  above it, in sync, and the mix underneath. When it's done (or if Resolve
  couldn't do something) a small Cutaway box in Resolve says what happened.
  Recorded the show in two parts (a break in the middle)? With the first
  recording's project still open in Resolve, the script asks **Add to this
  project** or **New project**: adding puts the second recording in a bin of its
  own in the same project, with its own live-edit timeline. It asks only
  when the open project is the same show on the same day.
- **Saving files** after you stop shows what it's finishing (each video, the
  sound, the timeline) and how far along it is, on the Record button. Press
  Record while it's saving and the next recording starts as soon as that's
  done (the button says **then records**); press it again to call that off.
  Switching to another show calls it off too, and says so. If a slow drive has
  the only copy (the other one stopped), saving waits for it, and the top bar
  says how many megabytes are still to go (hover the Record button for the whole
  line if the window is narrow). A drive that does nothing at all
  for 5 minutes isn't waited for any longer: connect it and open Cutaway
  again, and it finishes the recording.
- **Recording saved:** once it's done, a card under the Record button says how
  long the recording is, how big (the files it recorded), how many markers it has
  (click them to see them in **Record & stream › Recordings**), and either ✓ All files
  saved or ⚠ what went wrong (dropped or repeated frames, a file that failed,
  a backup copy that didn't finish, a drive that couldn't keep up, sound
  that didn't reach a WAV in time). Its buttons: **Open in Resolve** (see
  [Editing your recordings](after-the-show.md#editing-your-recordings)), **Show in Finder** (Explorer on
  Windows) and **Upload** (when uploads are set up). When all went well the
  card goes by itself after 20 seconds (hovering over it keeps it; after
  **Open in Resolve** it stays 90 seconds, so the one step left in Resolve is still there), so it
  doesn't sit over the panels between recordings; one with a ⚠ stays until you
  close it. ✕ hides it any time (the recording stays first in Record & stream › Recordings),
  and the next recording hides it too.
  The time left on the drive stays in view at the top right.
- **Record & stream › Recordings:** the last ten recordings, newest first, from the recording
  folder and the folders you recorded to before (and the backup drive), so
  last week's recordings stay when you record somewhere else; a recording from
  another folder says which. For each: date, length, size and file count
  (the same figures as the card), how many markers, and ⚠ whatever Take.txt notes went wrong. Each recording's
  markers are listed under it (the newest recording's open), so they're still
  there after you stop. A recording rescued after a crash is listed too, marked
  **Recovered**. Each has the card's buttons: Open in Resolve, Finder/Explorer
  and Upload.
- **The REC clock** counts from the recording's first frame, the same moment the
  files, the markers and the recording's length count from.

A recording looks like this:

```
Take_2026-10-16_19-30-02/
  Program.mp4                        the switched show (+ program audio)
  Program_Clean.mp4                  the show without graphics (if turned on)
  Program_Vertical.mp4               the 9:16 version (if turned on)
  ISO_01_Wide.mp4                    each recorded source, full quality (+ program audio),
  ISO_02_Host.mp4                      numbered 01, 02, 03… with no gaps
  ISO_03_Guest.mp4
  Audio_01_DAW.wav                   every channel captured from the interface
  Mix.wav                            the recording mix (if turned on, or for the podcast)
  Take_… (Podcast).m4a               the levelled episode with chapters (if turned on)
  Transcript.txt, Captions.srt/.vtt  what was said (with captions on)
  Proxies/                           small copies (if turned on)
  Clips/Clip 01 (12m30s).mp4         instant clips
  Guests/Guest_1_backup.webm         a guest's own recording (if turned on)
  Take_2026-10-16_19-30-02.fcpxml    the live edit for Final Cut Pro / Resolve
  Take_2026-10-16_19-30-02.rpp       REAPER session (every WAV on a track)
  Take_2026-10-16_19-30-02.dawproject  Fender Studio Pro, Bitwig, Cubase
  Take_… (Resolve).lua               what the Resolve script builds the project from (its cut list)
  Take_2026-10-16_19-30-02 (Premiere).xml
  Chapters.txt                       markers as a YouTube chapter list
  Switches.csv                       timecode, scene, transition for every switch
  Graphics on air.csv                each graphic shown: how often, how long, when
  Take.txt                           devices, encoders, settings, markers, files
```

Recordings start with the **Recording name** from Record & stream › Quality and files. Leave it as
"Take" and, once you've chosen a show, recordings are named after the show instead
(`My_Show_2026-10-16_19-30-02`), and so is the Resolve project the script makes.

### Switching and graphics

- **Scenes.** A scene is what you switch to. A new show starts with a set
  made from the ready-made layouts, and you add your own: drag and resize
  frames live, and every change is saved as you make it. Start a new scene
  blank or from a layout
  (**＋ New scene** in Show › Edit layout or Scenes › Scenes), and put the
  scene buttons in the order you want (drag them in Edit layout, or ↑ ↓ in
  Scenes › Scenes): keys 1–9 take the first nine, and 0 the tenth. Both
  places offer the same things in the same words: new, duplicate, remove,
  rename, reorder, the layouts, and a scene's **Audio** and **Also run…**.
  **Also run… → Hide graphics** is for a scene that should be clean, such
  as a full-screen video or a shared screen: while it's on air, titles,
  logos, tickers, clocks, web pages and comments fade out with the scene
  change, and they come back by themselves when you leave it (they stay
  switched on, and captions stay). The Graphics panel says "Hidden while
  … is on air" meanwhile.
  Both save as you go, with Undo. A source you add (or a close-up you split off) gets a
  full-screen scene of its own at the end of the bank, so the other scene
  buttons keep their numbers; a scene you removed stays removed. Removing a
  scene or a source asks first only when something uses it (a macro, a key,
  the rundown or automatic switching for a scene; a scene or a close-up for a
  source) and says what; otherwise it goes at once, and Undo puts it back.
- **Layouts.** A layout is a ready-made arrangement of frames to make a
  scene from. A new show starts with each source full screen, then
  a scene from the layout for each number of cameras it has enough of:
  - **2 cameras:** side by side, half the picture each.
  - **3 cameras:** three across, each as tall as the picture.
  - **4 cameras:** a 2 × 2 grid.
  - **5 cameras:** all the same size, two stacked on the left, two on the
    right and the first camera in the centre, halfway down.
  - **Screen and cameras:** your screen capture large at the top and the
    cameras (up to eight) in a row along the bottom.
  - **Picture in picture:** one camera full screen with another small in the
    corner.

  The cameras go in in the order of your sources. A wide camera that you cut
  close-ups from is left out, because its close-ups take its place. Screen
  captures go in the screen's place. Pictures are cropped to fill their
  frames, with a 20-pixel gap between them and gently rounded corners (a new
  show starts at 16 px: **Scenes › Other ▾ › Program picture › Rounded corners**).
  Change any frame in Edit layout.
  A scene made from a layout remembers it: **Reset scene to layout** (in
  Show › Edit layout, or under the scene in Scenes › Scenes) puts its frames
  back, keeping its name, sound and cues. **Add missing layouts** (under the
  list in Scenes › Scenes, and at the end of **＋ New scene** in Edit layout)
  adds a scene for each layout your show has none for, at the
  end, and leaves your other scenes as they are.
- **Lining frames up.** In Edit layout, a frame snaps to the edges and centres
  of the picture and of the other frames as you move or resize it, with a line
  showing what it's lined up with (only on your monitor; hold ⌘, or Ctrl on
  Windows, to not snap). Or type its exact place and size in pixels: **X**,
  **Y**, **W** and **H**.
- **Fine moves and swapping sources.** In Edit layout, Tab picks the next
  frame, the arrow keys move the picked one a pixel at a time (Shift: ten),
  ⌘ + arrows (Ctrl on Windows) make it bigger or smaller, and with **✥ Move
  picture** on or Option/Alt held the arrows move its picture inside it.
  Backspace or Delete takes the picked frame out of the scene. Drag
  a source from the multiview onto a frame, right-click it, or use **Swap for
  ▾**, to show another source in the same place and size, such as
  Cam 3 left where Cam 2 left was; one already in the scene trades places.
- **Fill, crop and zoom per scene.** Each frame in a scene can show the whole
  picture (fit) or fill the frame, cropped to its shape, so a camera in a tall
  half-screen box has no black bars. Zoom in (scroll over the frame, up to
  4×) and move the picture inside its frame (**✥ Move picture**, or
  Option/Alt-drag, or the arrow keys), so the same
  camera can be a close-up in one scene and wide in another. Or have it framed
  the same everywhere: **Use this framing in every scene** (right-click the
  frame) copies its zoom and framing to the other scenes that show it. Mixes glide the
  crop along with the frame.
- **Transitions:** Cut, Mix (shared frames glide to their new places while
  others fade), Wipe, Push and Dip to a colour, with a direction and length.
  Taking another scene before one has finished carries on from the picture on
  screen at that moment, with no jump.
  CUT / MIX / ⋯ beside the scenes and **Scenes › Switching** are the same
  setting: change either and the other shows it at once. That one page
  also holds the stinger, Fade to black and instant replay, each in a part
  that folds away.
- **Stinger transitions:** a short video (a logo sweep, a burst of colour)
  plays over the program and the scenes change underneath at its cut point,
  with its sound. Use a stinger with a track matte (most stinger packs
  include one; it works with any H.264 file), one where black is
  see-through, or a solid one.
- **Preview/program:** optionally pick the next scene in a preview monitor
  first, then **Take** (Space) or **Cut** (Enter), like a hardware switcher.
  **Edit layout** then changes the scene in preview, never the one on air,
  so moving a picture-in-picture doesn't show in the recording. With Preview
  off, Edit layout shows a red **ON AIR** label, because every change is
  seen at once, and an **Edit in preview** button.
- **Automatic switching:** follows whoever is talking, from each person's mic
  channel, with a minimum shot length, a wide shot for crosstalk or long
  shots, and a pause after you switch by hand.
- **Frame styling:** rounded corners, borders and drop shadows on framed
  sources (they disappear smoothly as a frame grows to full screen). A border
  is as thick in every layout, and sizes are in pixels of a 1080p picture, so
  a 4K show looks the same as a 1080p one. They're
  in Scenes › Other ▾ › Program picture and apply as you change them; the
  program's size, frame rate and background there wait for **Apply
  (restarts cameras)**. How sharp the program monitor and the multiview are
  drawn in Cutaway's own window (**Program monitor quality** and **Multiview
  quality**, which don't change recordings) is in More › App › General.
- **Graphics:** logos/watermarks (PNG with transparency) and name titles
  (lower thirds) above every scene, each with its own button. Each comes on
  its own way: a fade, a slide in from the nearer side, a wipe from left to
  right, a gentle rise, or a pop (**Comes on** in its settings, with how long
  it takes), and leaves the same way back. Title text can be changed live
  between guests.
- **Ready-made looks for titles:** pick a title's **Look** from four small
  samples: **Box**, **Accent bar** (a solid bar of colour down its left
  edge), **Two-tone** (the name on one colour, the second line on another
  under it) or **Bold banner** (large text on a band right across the
  picture). They work for name titles too, with one line or two and with
  any way of coming on, and a long name gets a wider box, not smaller words.
- **Names in any language:** titles, comments and tickers can be in Chinese,
  Japanese, Korean, Arabic, Hebrew, Hindi, Thai, Greek, Russian and more, and
  can have emoji.
- **Show colours, set once:** a show has three colours of its own (text,
  background and accent) at the top of **Graphics › All graphics**. Every
  title, ticker and clock set to **Show colours** changes with them at once,
  on air too, and one Undo puts them all back; any of them can have **Its own
  colours** instead. New graphics start on the show's colours; graphics from
  before there were any keep the colours they had.
- **Names that follow people:** give each source the name and role of
  whoever is in it (**Sources › People & names**, the one place names are
  changed, which also offers **＋ Make a name title** when there's none; a guest spot
  uses the name the guest types), and make a name title: **＋ Make a name
  title** on **Graphics › All graphics** (the first thing it offers
  while a show has no graphics yet, with one line saying how your name
  titles stand once it has one), or **＋ Name title** there, or the same
  button in the Graphics panel on the Show screen (the panel is always there;
  **Fixed title** is for typed text). It names whoever fills the program, changing at each
  cut (halfway through a mix or wipe), and can come on by itself for a few seconds when someone new is on
  air (not again for the same person for 10 minutes, or as you set). Its
  button keeps it on for as long as you like, and says whose name it shows:
  amber while it's on screen, an amber edge while it's switched on but
  nobody with a name is on air. For two people on one camera,
  make a close-up of each (a close-up that follows the person on
  the left or right, or one you aim) and name each close-up. When two or
  three frames on air are about the same size (the two close-ups side by side),
  the title names them all, left to right: **Maya Chen & Sam Lee**, with
  their roles the same way (or the one role they share). With more people
  than that it names nobody rather than guess.
- **Rotating graphics (graphics taking turns):** a group of graphics (sponsors, your social
  handles, a "subscribe" reminder) where every few minutes the next one
  comes on for as long as you set, then goes off. It starts and stops by
  itself when you go live (or record), or from its **⟳** button, a key, the
  remote, the Stream Deck or MIDI (`rotation:Sponsors`). Set it up in
  **Graphics › Other ▾ › Rotating graphics**, where **Start now** / **Stop**
  start or stop it straight away.
- **Time on screen:** hover a graphic's button to see how many times and how
  long it's been on since you went live, and every recording's folder gets
  **Graphics on air.csv** (each graphic, how often, for how long, and when),
  handy for sponsor reports.
- **Web page overlays:** any web page or HTML file over the picture, see-through
  wherever the page has no background, like a browser source in OBS:
  StreamElements or Streamlabs alerts and chat boxes, scoreboards, animated
  graphics made for the web.
- **Clocks and countdowns:** clock graphics show the time of day, a
  countdown to a time ("Starting in 4:59"), a countdown or stopwatch you
  start from a button, key or cue, or the time left in the rundown segment
  (red when it runs over). They're in **Graphics › Other ▾ › Clocks &
  timers**, where each timer has **▶ Start** and **⇤** too. A countdown to a
  time that has gone by counts to the same time the next day, so one to
  00:30 set at 23:50 shows 40:00 (for an hour after its time it rests at
  0:00). The second screen can also show the time and the segment clock
  just for the presenters. A new clock goes in a corner where no other
  graphic is.
- **One clock format:** 24-hour or 12-hour is one setting for the whole
  show: the top bar's clock, clock graphics, the second screen and
  scheduled times all follow it. Choose at the top
  of **Graphics › Other ▾ › Clocks & timers** or in **More › App › General**. (A show from before this keeps the format its on-air clock
  had.)
- **Appearance:** three looks for Cutaway's own window, in **More › App ›
  General**. **Dark** is the one it has always had, **Light** is pale grey
  and white for bright rooms and daytime, and **Charcoal grey** is dark
  without the blue tint, like an editing suite. **Match my computer**
  follows your computer's own light or dark mode (Light when it's light,
  Dark when it's dark) and changes with it. The look changes as you
  click, and nothing on air is touched: your graphics, the recording and
  the stream look the same in all of them. In every look red is on air
  and recording, green is preview and amber means check. Errors have a red
  of their own, nearer orange, so a failure never looks like being on air.
  The camera pictures and sound meters stay on black so you judge them the same way.

  <img src="../look-light.png" alt="The Show screen in Light" width="49%"> <img src="../look-charcoal.png" alt="The Show screen in Charcoal grey" width="49%">

  *The same show in Light and in Charcoal grey.*
- **The Graphics area:** **All graphics** lists every graphic in the
  order of their Alt (⌥) keys, with a preview of the one you pick beside
  **Show** / **Take off**, and adds every kind (**＋ More kinds…** has each
  clock and timer, the ticker and the web page); **Other ▾** has **Clocks &
  timers**, **Captions**, **Rotating graphics** and **Tickers & web
  overlays**. Changes save as you make
  them, with Undo, and the graphic you picked is still picked when you come
  back.
- **Rundown:** the show's running order: each segment with a planned
  length, a scene and cues (graphics, pads, Syrinscape moods, timers). You
  step through it with **Next** (`N`), the Stream Deck or the remote. It
  shows the time left in each segment, what's next, and how far over or
  under the show is running, and marks each segment in the recording as a
  chapter.
- **Fade to black:** hold **Fade to black** for a second and it fades the
  picture and the sound out (a click brings them back in) over a time you
  choose; the recording and stream carry on.
- **Instant replay:** **Replay** (beside the scenes while recording) plays the last few seconds of the program
  again over it, in slow motion if you like, with a "REPLAY" label, then
  fades back to live (while recording). It can show the moment from any
  camera instead, or up to four cameras at once.
- **Macros:** a button that runs several commands in order, with waits
  between (e.g. take a scene, start a pad, show a title, wait 5 seconds,
  hide it).
- **Scrolling ticker:** a news-style strip of text along the bottom, with a
  label, at the speed you set; change its text live.
- **Viewer comments:** read your Twitch and/or YouTube live chat in Cutaway
  and put a comment on screen with one click (or the next one with a key).
- **Teleprompter:** your script (or the rundown's notes) on a second screen
  or any tablet's browser, mirrored for a glass if needed, rolled and paused
  from Cutaway, the Stream Deck, the remote or a keyboard on the tablet.
- **Tally:** red for on air, green for preview, in the multiview, on the
  phone remote and on MIDI pads. In the multiview, on the scene buttons and
  on the Stream Deck's scene and source keys with live pictures a filled dot
  goes with the red and a hollow ring with the green, for anyone who can't
  tell the two colours apart. (A Stream Deck key without a live picture has
  only its red or green edge.) On the Show screen, red means on air or recording: the
  Record button and the Record area on the left are grey until you record, then
  the button is solid red with a pulsing dot and the time. LIVE is pink, and TAKE (blue) and Fade to black
  (amber while the program is black) aren't red, so you can tell them apart
  at a glance in a dim room. On the phone and the Stream Deck, the record
  button is dark with a pulsing red dot instead.

### Audio

- **DAW audio.** Each audio input is recorded to WAV (multichannel, or one mono
  file per channel). You pick which two channels feed the mix. Interfaces with
  their own clock are kept locked to the video for hours (drift correction).
- **Several of the same input.** Sound inputs that share a name (each
  identical capture card's sound, say) are numbered like cameras:
  "CamStream 4K", "CamStream 4K (2)", "CamStream 4K (3)". Each input
  remembers the exact one you picked, so every card's sound comes from that
  card. If the one you picked is unplugged, the input waits for it rather
  than taking another card's sound.
- **Sound › Mixer** lists every input with its meter, its fader (−60 to
  +12 dB, the same range as the Show screen, MIDI and the `gain` command) and ON,
  above the limiter, stream loudness, automatic mic mixing and ducking.
  **Set up ›** on a row opens that input in **Sound › Inputs**, where the
  **Fader** row is the same fader (and **Level** is the same meter). A sound
  pad's own loudness is its **Volume** (Sound › Pads).
- **One meter per input:** the level an input shows is the same everywhere:
  its strip on the Show screen, Sound › Mixer and Sound › Inputs, the phone, OSC
  `/cutaway/level`, the pre-show check and the first-show guide all read the
  meter after voice processing and before the fader.
- **Sound › Inputs:** each input has a live level bar (in the list and
  beside its name), so you can see a mic is alive without leaving the page;
  an input not applied yet says "Apply (below) to hear it". Its level, ON,
  where it's heard, ducking, auto-mix, recording and voice processing save
  as you change them; a new input, a new device, channels, name or delay
  (which restart the input) wait for **Apply** on the bar at the bottom
  (**Apply (restarts inputs)** when one that's already running restarts). The rows most inputs never need (**Channels to capture**,
  **Program left / right**, **Duck under voices**, **Auto-mix**, **One file
  per channel**) are under an **Advanced** fold, which opens by itself for
  an input that has one of them changed; **Delay** stays in view.
  The page comes back to the input you had picked. **↑ / ↓**
  move an input (the order of the strips in the mixer;
  scenes, auto-mix, ducking and talkback follow an input by name, so they
  carry on; anything that says "input 2" by number, like a remote or MIDI
  button, now means whichever is second) and **Duplicate** copies one under a
  new name.
- **Voice processing** per input: high-pass filter, **noise reduction**
  (RNNoise: fans, hum and room noise turned down, voices kept), noise gate,
  three-band EQ, compressor and de-esser, with a gain-reduction meter on the
  strip.
- **Two mixes:** the recording mix and the stream mix. Each input can go to
  both or just one (e.g. music that's streamed but left out of the recording, to add in the edit).
- **Loudness:** LUFS meters (momentary, short-term and integrated) for both
  mixes (integrated, "I", counts from the start of each recording, or from going
  live for the stream, and shows — until then), a safety limiter, and optional **stream levelling** that slowly
  brings the stream to −14 LUFS without pumping.
- **Scene audio:** scenes can turn inputs on or off when they're taken (a
  break scene that mutes the mics and brings up the music), in sync with the
  picture (Edit layout → Audio).
- **Headphones:** listen to either mix, or solo any input, on any output
  device, in sync with the program picture, however long the show. Choose them
  by name if there are mics in the room: if they're then unplugged or switched
  off, the status light says so, and the sound comes back by itself when they
  do. (Headphones in the computer's own socket can share one name with its
  speakers. Then Cutaway can't tell when they're unplugged.) **System output**
  follows the computer instead, so unplugging headphones can move the sound to
  the computer's speakers, where the mics hear it. The status light says when it
  has moved.
- **More outputs and mix-minus:** feed presenters' headphones, or a caller
  on a phone hybrid or video call a mix with their own voice left out, on
  any output channels. They come back by themselves too, and are best chosen
  by name for the same reason.
- **Talkback:** hold **TALK** (or `B`, or a Stream Deck key) and your mic
  goes to the presenters' headphones, and to remote guests if you tick that
  (it's off to start with), while the rest is dipped. Use a mic of its own for
  this: the talkback mic is left out of the recording's and the stream's sound
  (and what guests hear) all the time, not just while you talk. Cutaway warns
  you if you pick one that's on in the show, and its strip says **TB**. What
  you say is still saved if that mic records its own WAV file, or has its own
  track (before the fader) in the program video. Headphones, talkback and
  more outputs are set in **Sound › Other ▾ › Headphones & talkback**, which
  shows the talkback key as it's set now.
- **Automatic mic mixing:** for panels and round tables. The mics you tick
  share one level, the way broadcast automixers do: whoever is talking is
  up and the others drop away (up to 30 dB), so room noise, echo and
  breathing don't pile up, and two people talking at once share it. Nothing
  is ever switched off, so the start of a word is never lost. Each mic's own
  WAV stays untouched. **Sound › Mixer → Automatic mic
  mixing**; the strip shows **↓12** while a mic is turned down.
- **Auto-ducking:** music, pads and ambience marked to duck dip smoothly
  under the voices and come back up after a pause (off until you turn it on
  in Sound › Mixer).
- **Sound pads:** jingles, stings, applause and music beds on buttons,
  F1–F12, the Stream Deck, MIDI pads and the remote: play once, loop, or
  play while held, each with its level and fade. A pad plays the first 10
  minutes of its file. They play through their
  own input strip, so they're recorded and can duck.
- **One-ear mics noticed:** one mic in a two-input interface is heard only in
  one ear (the left, for the first input). After half a minute or so of talking
  Cutaway asks, once for each input, whether to put it in the middle: that side
  is then heard in both ears, and the silent side is left out of the mixes. If
  a second person is coming on that side, press **Leave it**. It never asks
  while you're recording or live: the status light has a line about it, and the
  question waits until you stop. It stays until you answer, and Undo takes the
  change back, even during a recording. Music, sound pads, apps, guests and two
  mics on two sides are left alone.
- **Syrinscape:** start your Syrinscape Online moods and sounds from
  Cutaway's sound panel, scenes, the rundown, the Stream Deck and MIDI, or
  with ▶ beside each button in **Sound › Other ▾ › Syrinscape**, which also
  has Syrinscape's volume. Its
  sound comes in through a virtual cable or Cutaway's **Sound from an app**
  input (captures one app's audio, on Mac and Windows).
- **Automatic lip sync:** clap once where every camera can see it; Cutaway
  finds the clap in every picture and every input and sets each delay (or
  set the delays by hand).

### Outputs

- **Live streaming to many places at once:** YouTube, Twitch, Facebook, Kick,
  any RTMP/RTMPS server, or SRT. The program is encoded once and sent to every
  destination. A destination that drops reconnects on its own; the others and
  your recordings carry on untouched.
- **Adaptive bitrate:** when a connection can't keep up, the stream's
  bitrate eases off until it can, and comes back once it's clear (SRT
  streams too).
- **Scheduled streams:** set the next show up ahead (title, description,
  picture, start time) as a YouTube event you can share before you go live,
  and Cutaway can go live by itself at the start time. A dropped connection
  doesn't end the event: Cutaway ends it when you stop. See
  [Scheduling a stream](running-a-show.md#scheduling-a-stream).
- **One YouTube and Google sign-in:** uploads, scheduled streams and YouTube
  chat are all set up in one card, at the top of **Record & stream › Other ▾ ›
  Upload**; the pages that use it say whether it's ready and link there. See
  [YouTube and Google sign-in](after-the-show.md#youtube-and-google-sign-in).
- **Vertical streams:** send the 9:16 version to YouTube Shorts, TikTok or
  anywhere else, while the other destinations get the program.
- **NDI output:** the program (with its sound), and optionally every source,
  as NDI on your network for other computers, OBS, vMix or recorders.
- **Second screen:** the program, the multiview or the teleprompter, full
  screen on a projector, TV or confidence monitor. Pick the screen from a
  picture of your displays (or leave it on Automatic: any screen but
  Cutaway's). It never fills the screen Cutaway is on by itself, and Esc
  always gets you out: once to leave full screen, twice to close it.
  **Record & stream › Other ▾ › Screens & virtual camera** says what it's showing, with **Full screen**
  and **Close** buttons (and **Show the program there** while it's off).
- **Live captions:** speech recognised on your computer (nothing leaves it),
  shown on the stream (and optionally burned into the recording), from the
  mix or any one input.
- **Virtual camera:** the program as a "Cutaway" camera in Zoom, Teams, Meet
  and others. Turn it on and off with **⋯** beside CUT / MIX › **Virtual
  camera**, a key of your own, a Stream Deck key, the phone remote or the
  `vcam` command. On Windows 11, and on a Mac (see
  [Virtual camera](install.md#virtual-camera)).

### Control

- **Keyboard** shortcuts for everything you do during a show. Move any of
  them to another key or turn one off, and add your own keys for any
  command (a scene, a graphic, a pad, a macro, a camera move) in
  **More › Remote control › Shortcuts**: choose it from the list, or pick
  **Type a command…** and type [any command](control.md#every-command). A key you pick wins over a built-in
  one (the built-in's row then shows its key struck through, "taken by your
  own shortcut"), mistakes like a key given two jobs are flagged on the row
  they belong to as you go. On a Mac, Control isn't used for shortcuts (⌘, ⇧ and ⌥ are),
  and a typed Ctrl+ key means ⌘;
  **Print a cheat sheet** opens a page of every key to keep by the keyboard.
- **Undo and redo** (Cmd/Ctrl+Z, Cmd/Ctrl+Shift+Z, or the buttons in Edit
  layout; on Windows, Ctrl+Y redoes too) for what you build: moving, resizing, filling and zooming frames,
  adding, renaming, duplicating and deleting scenes, a title's text, and
  changes made on the settings pages or by switching shows. The show itself (taking
  scenes, recording, going live) is never undone. While recording or live,
  an undo that would take out or restart sources, or switch shows, says so
  and waits until you've stopped. Undoing a switch of show (or an import, a
  reset, or saving as another show) also waits while changes on a page are
  still waiting for Apply, or YouTube is still being asked about the show's
  scheduled stream.
- **Phone and tablet remote:** a web page served by Cutaway, on any device on
  the same network, with a PIN, laid out for one hand: **Scenes | Sound |
  Titles | More** tabs at the bottom, record and live at the top. Program
  picture, scenes, take/cut, record, live (with each destination's state),
  markers, clips, replay, fade to black, graphics, macros, PTZ presets and
  moves, the teleprompter, viewer comments (read them before one goes on
  air), timers, the rundown, sound pads, mics with faders and the media
  player, plus **tally pages** for phones mounted on cameras and a **prompter
  page** for a tablet. **More › Remote control**
  shows a QR code for the remote's address with the PIN in it: scan it with
  the phone's camera and the remote opens already signed in.
- **Stream Deck plugin:** keys with live pictures of every scene and source,
  red and green tally, take/cut, transitions, record and go live (hold to
  confirm), markers, graphics, audio inputs with level meters (and Stream
  Deck+ dials for levels), auto-switching, captions, media players, sound
  pads (with their progress), Syrinscape, talkback, instant clips, timers,
  the rundown (with the time left), remote guests, fade to black, instant
  replay, macros, PTZ presets and moves, the teleprompter and viewer
  comments. As on the Show screen, fading to black and turning a mic off while
  you're recording or live take a one-second hold.
- **Show-control software:** OSC from QLab, Bitfocus Companion, TouchOSC or
  a lighting desk, with state sent back (from this computer only, unless you
  allow other devices); a WebSocket API that pushes every change; and every
  action is also a plain web address.
- **MIDI controllers:** map pads, keys and faders with Learn; pads light up to
  show what's on air.
- **Show profiles:** save complete setups (sources, scenes, audio, graphics,
  streaming) per production and switch between them from the show's name at
  the top of the rail. If
  the setup you're on isn't a show yet, switching saves it as "My setup"
  first, so nothing is lost. Rename a show in place, and deleting or
  replacing one asks first. Recordings are named after the show you're on (unless
  you've given them a Recording name of your own). Deleting the show you
  have open really deletes it: you carry on with the same settings, as
  "No show". Stream keys and passwords that only a deleted show used are
  removed from the Keychain or Credential Manager too. ↶ Undo goes back to a
  show under the name it has now. If you've deleted it since, its settings
  open as "No show", and the show itself stays deleted. If what you had open
  wasn't a show, Undo first saves it as "My setup", as switching does.
- **This computer's own settings** stay as they are when you switch shows,
  import settings or start over: the interface size, the appearance, the
  update choices, the phone remote (on or off, its port and PIN), the MIDI
  controller and the headphones. So a phone or Stream Deck that's connected
  stays connected when you open another show, a show never turns the remote
  on or off, and headphones you've chosen play in every show. The recordings
  folder goes with the show.
- **Shows saved by an older Cutaway** can have a remote and devices of their
  own in them. If this computer has never had the remote on, the first of
  those shows you open that had it on brings it, with its port and PIN. The
  MIDI controller and the headphones come the same way, each from the first
  show that has one. After that they're this computer's, in every show: if an
  old show brings headphones, you hear them in your other shows too, also in
  ones where they were off. Turn them off (or pick others) in **Sound ›
  Other ▾ › Headphones & talkback**, and that holds for every show as well.
- **Import settings** (More › Shows) opens a settings file as a new show,
  named after the file (with a number after it if you have a show called that).
  The show you have open isn't changed, and ↶ Undo goes back to it. It lists what
  the file would do before you say yes: where it streams, the web pages it
  shows, where it records, and whether it turns on guests or OSC from
  other devices. Stream destinations come in switched off, and no keys or
  passwords come with the file, so a settings file someone sends you can't
  quietly stream your show somewhere else. Network inputs that had a
  passphrase or stream key stay closed until you type it in again.
- **Reset to defaults** (More › Shows) puts every setting back to how it was
  the first time and carries on as "No show". The show you had open isn't
  changed, and ↶ Undo puts everything back. Its frame rate is the one a new
  show starts at: 25 where mains power is 50 Hz, 30 elsewhere.
- **Your data:** stream keys and passwords live in the Keychain (Mac) or
  Credential Manager (Windows), not the settings file, and nothing about you
  or your shows is sent anywhere you didn't set up. **More › App ›
  Diagnostics → Remove my settings and keys…** removes everything Cutaway
  keeps on the computer (recordings stay). See [Privacy](privacy.md).
- **Help after a crash:** in a version with a support email address, Cutaway
  notices that it closed unexpectedly and offers, once, to start an email with
  a problem report for you to attach. It never sends anything itself. See
  [Getting help](first-hour.md#getting-help).
- **Pre-show check:** one button checks every source for a picture, every
  input for sound, the disk, and that every stream server answers. (Sound pads
  and another app's music are silent until you play them, so they're listed as
  ready, without a warning; a silent mic gets one.) It lists
  a graphic whose picture is missing, a web page that isn't loading and
  captions that aren't working. (A broken graphic that no scene, macro, key,
  rundown or rotation puts on is listed without a warning. Check it if you put
  it on from a Stream Deck or another remote.) That one, and anything that hasn't been
  checked (the cameras' match, if you've never run **Check cameras…**), has a grey
  dash in place of a tick. It says
  which mic is your talkback mic, as nobody hears that one in the show. It also
  starts every video the show needs at the same time (program, each
  recorded source, the stream), so a graphics card that can't make them all
  shows up here, not as an empty file after the show. It warns when the
  processor, not the graphics card, has to make more than one 1080p file. It has one name
  and one home: click the status light (top right) and it's under
  **Checks**, beside **Check cameras…**, with the tick **Run it by itself
  before recording or going live** (off unless you turn it on). Search (⌘K)
  finds it as "pre-show check", "precheck" or "before you start".

<img src="../precheck.png" alt="The pre-show check, with one microphone switched off" width="576">
