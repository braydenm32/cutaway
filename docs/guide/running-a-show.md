[← The manual](README.md)

# Running a show and going live

## Running a show

| Action | How |
|---|---|
| Take scene 1–10 | Number keys 1–9, and 0 for the tenth, or click the scene button (with Preview on, the keys put it in preview) |
| Scene buttons | Along the bottom, every one in view. Each shows its key number (large), its name, **ON AIR** or **NEXT** (in preview; a filled dot goes with on air and a hollow ring with next, so you can tell them apart without the colours), ♪ when it changes the sound and ⚠ when a source in it has no signal; a long name has "…" in its middle, keeping its end (so *CamStream 4K 2* and *CamStream 4K 3* stay apart), and shows in full when you hover. With room, each has a live picture of its scene (its sources where its frames are, straight from the camera: one with its background or green screen taken out still shows it there, though not on air); in a narrower window (a 13" laptop) they become two rows of smaller buttons without pictures, so up to 12 scenes always fit. A bank longer than that scrolls sideways, and the edge says how many more (**+3 ›**: click it). In a window at least 1000 pixels tall they keep their pictures in two rows |
| Cut straight to a scene | Shift + number (Shift+0 for the tenth), or Shift + click |
| Back to the last scene | **⟲ Back** under the transitions, `Backspace` or the `back` command: the scene on air before this one goes back on air with the current transition and its cues (in Preview mode too, without passing through preview). Press it again to go back the other way. In Edit layout `Backspace` takes out the picked frame instead, and never switches the show |
| Put a source full screen | With Preview off, click its tile in the multiview to pick it (a blue edge), then **Put on air** on the tile: so clicking a tile to look closer never switches the show (Put on air ignores clicks for the first moment after you pick the tile, so a double-click can't put it on air). Shift+click a tile cuts to it at once. With Preview on, a click puts it in preview. Each tile shows the source's name and who's in it. On air it goes by the source's name, or, when a scene is already called that (a "Screen" scene with a camera in the corner), "Screen (full screen)", so it's never taken for that scene |
| Preview, then take | Turn on **Preview**; scene keys then load the preview. Space = Take (with the transition), Enter = Cut, or press **TAKE** and **CUT**, which sit over a small part of the preview picture. A second press of Take or Cut within a third of a second does nothing, so a double-click can't put the old scene straight back; a double-click on a scene takes it once. (Only for the mouse and keys: the phone, a Stream Deck, OSC, MIDI and macros aren't held up.) |
| Transition | **CUT** or **MIX** beside the scenes, with the length (it's greyed for Cut and Stinger, where it does nothing: a stinger lasts as long as its video). Wipe, Push, Dip and Stinger are under **⋯** (which then reads WIPE ▾ and so on). `T` toggles between Cut and the last transition |
| Automatic switching | **AUTO** or `A`. Until it has rules (Scenes › Other ▾ › Auto-switching) AUTO is greyed, and a click says so with a **Set up rules ›** link |
| Captions on screen | **CC** or `C` |
| Who a close-up that follows people follows | **⋯** on its tile (or right-click it): follow and shot size |
| Marker | `M`, or **◆ Marker** beside REC while recording (greyed out between recordings, so REC never moves) |
| Named marker | `Shift+M` while recording, or **▾ › Named marker…** beside ◆: the marker goes in at that moment and a small box under **◆ Marker** asks for its name (typing doesn't move it). Enter names it; Esc keeps "Marker 3"; clicking elsewhere keeps what you typed. It isn't a dialog: scene buttons, tiles and TAKE still work with the mouse while it's open (keys type into the box) |
| This recording's markers | **▾** beside **◆ Marker**: each marker's time, name and the scene on air. Change a name there, or ✕ to take one out, until the recording stops (clips show with ✂ and stay as they are) |
| Save a clip | `K`, or **✂ Clip** beside REC while recording (the last 30 seconds, or as set); the **▾** beside it saves the last 10, 30 or 60 seconds instead |
| Instant replay | **Replay**, under the transitions beside the scenes while recording: a click plays the last few seconds again (it then reads **Stop replay**). Right-click it for Slow, from the program, one camera or every angle, and the last 5 / 10 / 20 / 30 s. Set it up in Scenes › Switching |
| Fade to black | Hold **Fade to black** (at the end of the transitions) for a second: a fill grows across it, and a quick click does nothing but say so, so a slip off the transitions can't black out the show. It flashes while the program is black, and reads **Fade up**: one click brings it back |
| Macros, close-ups & PTZ, teleprompter, comments | Their panels on the right, the Stream Deck, the remote, MIDI or OSC. Set them up in **More › Show tools** |
| Teleprompter page keys | On the prompter page on a computer: Space rolls or pauses, ← → jump a paragraph, ↑ ↓ change the speed, Home goes to the top (the bar under the script says so) |
| Sound pads 1–12 | F1–F12, or the pad buttons in the **SOUND PADS** panel (hold for "while held" pads). On a MacBook the F-keys change brightness and volume unless you hold **Fn** with them, or turn on "Use F1, F2, etc. keys as standard function keys" in System Settings › Keyboard › Keyboard Shortcuts › Function Keys; the Shortcuts page and the cheat sheet say so on a Mac |
| Talkback | Hold `B`, or hold **TALK** in the **SOUND PADS** panel. If you hide or minimise Cutaway while you hold a key, talkback stops, and so does a camera you're moving |
| Next rundown segment | `N` (Shift+N goes back), or **Next ▶** in the rundown panel. You can edit the rundown while it runs: the segment you're in stays the one you're in, and one you remove while it's running carries on until you go to the next |
| Timers | **▶ / ⏸** and **⇤** beside a countdown or stopwatch's graphic button: start, pause, back to the start (right-click it for Stop and reset too) |
| Graphics 1–10 | Alt/Option + number (0 for the tenth), or the graphic buttons; ✎ edits a title's text live |
| Media player | ⏭ ⏯ ⇤ (next, play or pause, from the start) on its tile; **⋯** (or right-click) for the playlist |
| Record / stop | ⌘R, or **● Record** at the top right (grey until you record: red means recording or on air). While recording, the **REC** pill turns solid red, with a pulsing dot, and shows the time with **hold to stop** under it: hold it for a second to stop (a dark fill grows across it; a quick click does nothing but light up the hint). A red **● REC 00:12:41** chip on the program picture says it too, where your eyes are. ⌘R asks "Stop recording?" first, so a stray click or key can't split the recording |
| Go live / end stream | **◉ Go live** at the top right, once there's somewhere to stream to (set that up in **Record & stream › Streaming**). It says **Going live…** until a destination is really on air, and the **LIVE** time counts from then, the same on the Show screen, the phone and OSC. It has no key unless you give it one in More › Remote control › Shortcuts, so a stray key can't start or end a broadcast (a key gets the same checks and "are you sure?" as the button) |
| Put scenes in order | In **Edit layout**, drag a scene button along the bank (a bar shows where it goes). Only in Edit layout, so a slip during the show can't move one. Or ↑ ↓ in **Scenes › Scenes**, which also renames, duplicates, removes (it asks first only when something uses the scene, and says what), starts new scenes and sets a scene's **Audio** and **Also run…**, the same as Edit layout. Changes in both places save as you make them (↶ Undo at the bottom, or ⌘Z); **Edit its layout ›** opens the picked scene in Edit layout (in preview; if the scene isn't on air and Preview is off, it goes in preview just for the edit and Preview turns off again when you leave Edit layout) |
| Reset a scene to its layout | **Reset scene to layout** in Edit layout (or under the scene in Scenes › Scenes): a scene made from a layout gets its frames back as the layout has them, with the sources you have now. Its name, sound and cues stay. Undo brings your edit back |
| Add missing layouts | **Add missing layouts** under the list in Scenes › Scenes, or at the end of **＋ New scene** in Edit layout: a scene for each layout your show has none for goes at the end. Your other scenes stay as they are |
| New scene | **＋ New scene** in Edit layout (or Scenes › Scenes): **Blank**, or from a layout (a source full screen, or 2, 3, 4 or 5 cameras, screen and cameras, picture in picture; one needing more cameras than you have is greyed out). It goes at the end of the bank, so no other scene's number changes. With Preview on it goes in preview to edit; otherwise take it to edit it |
| Edit layout | `E`, or the **Edit layout** tab beside **Switch** at the top of the Show screen. What it does is listed under the table |
| Audio strip | Always at the bottom of the column, under a fixed AUDIO heading, with room kept for it. Fader beside each meter = level, −60 to +12 dB (double-click resets), **ON** = in the mixes (click to turn it off; while you're recording or live, hold it for a second instead, so a slip can't cut a mic mid-show; turning one back on is always a click; your talkback mic's isn't green and it's tagged **TB**, as it's in neither mix), 🎧 = solo in the headphones (with no headphone output chosen yet, clicking it opens **Sound › Other ▾ › Headphones & talkback** so you can choose one). Beside them, **REC MIX** (the recording) and, once there's somewhere to stream to (Record & stream › Streaming), **STREAM**, each with its loudness. The mixes stay in view on the right: with many inputs the input strips get slimmer to fit (hover a shortened name for the whole of it), and scroll sideways only when they can't get any slimmer. Then the AUDIO heading says how many are out of sight and on which side (**+3 ›**: click it to see them, and **‹ +3** to come back) |
| Fold or move a panel on the right | Click the ▾ or the name in its heading to fold it down to one line, again to open it (the rest of the heading does nothing, so a click a little high of a button can't fold the panel away). Drag a heading by its ⠿ dots onto another panel's heading to move it above that one (not while you're recording or live, so the column can't rearrange itself mid-show), or use **⋯ › Arrange panels…** at the top of the column (↑ ↓, Open, and **Reset order, folds and width**). Hovering a heading shows **Set up ›** for that panel; ⋯ lists them all. When panels go on below what fits, a line at the bottom says which (click it to scroll). **Close-ups & PTZ** starts folded when every camera in it is a close-up (you aim those before the show); with a camera that really moves it starts open, and once you open or fold it yourself it stays how you left it. Each show remembers its own |
| Widen the column on the right | Drag its left edge (the three dots), up to about 60% of the window (less in a small window at a big interface size, so the monitors keep their room). Each show remembers its width |
| Second screen | **⋯** beside CUT / MIX › **Second screen** (ticked while it's on; while it's on, clicking the **SCREEN** chip on the program turns it off). No key until you give it one in **More › Remote control › Shortcuts**; the `screen` command does the same from a Stream Deck Command key, MIDI or OSC (set it up in Record & stream › Other ▾ › Screens & virtual camera, which also has Full screen and Close buttons). On that window: double-click or `F` for full screen, Esc to leave full screen, Esc again (or ✕, or Cmd/Ctrl+W) to close. It takes the keyboard when it opens or goes full screen, and every other key works there as on the Show screen (a number takes a scene, Space takes, and so on), whatever is open in the main window. A key that asks something or opens a box, like Record's "Stop recording?", gives the keyboard back to the main window, so you can answer |
| Virtual camera | **⋯** beside CUT / MIX › **Virtual camera** (ticked while it's on, after **Record & stream › Other ▾ › Screens & virtual camera › Install…** once); while it's on, clicking the **VIRTUAL CAMERA** chip on the program turns it off. Also the Stream Deck's **Virtual Camera** key, **Virtual camera** on the phone remote's More tab, the `vcam` command, and a key of your own (**More › Remote control › Shortcuts**; none to start with) |
| Switch show | The show's name at the top of the rail, under the logo |
| Time left on the drive | Top right, beside the clock: **2 h 40 min left**, with **412 GB free** under it (hover for the drive and whether the time is from this recording's real write rate or estimated). It turns amber under 30 minutes, the same limit as the status light and the pre-show check. A window too narrow for it leaves it out: hover the status light instead |
| A narrow window, or a bigger interface size | The bar at the top gives things up in a set order, so nothing ever covers anything else: the clock first, then the space on the drive (hover the status light for both), then the words on **Marker** and **Clip**, then the status light's words (**OK**, or how many things need a look) while the **Switch** and **Edit layout** tabs share one menu, then **Marker**, **Clip** and Search go under one **⋯**, and last **REC** and **LIVE** show only their times. The status light, the record button and **Go live** always stay. A window too small for the interface size you picked (**More › App › General**) gets the biggest one that fits, and the rest when you make the window bigger |
| Time of day | The clock at the top right (when the window is wide enough). Choose 24-hour or 12-hour time in **More › App › General** or in **Graphics › Other ▾ › Clocks & timers** (clicking the clock does nothing, so a slip can't change it); each show remembers which, and clock graphics, the second screen and scheduled times follow it |
| Areas | ⌘1–⌘7 (Ctrl+1–7 on Windows): Show, Sources, Scenes, Sound, Graphics, Record & stream (shown as Record on the rail), More. **Esc** goes back to the Show screen (not while typing) |
| Settings pages | ⌘, opens the area you last had open (Sources the first time) |
| Search | ⌘K (Ctrl+K on Windows), or the magnifier in the top bar: settings, pages and the Show screen's buttons by name. ↑ ↓ and Enter to go, Esc to close |
| Tab | Moves an outline from button to button. On the Show screen the show keys go on working while it's there: the number keys and Space never press the outlined button, and neither does Enter while Preview is on (it cuts; Shift+Enter then does nothing). With Preview off, Enter presses it. On the other pages the keys are for the page while the outline is on something: Space and Enter press it, or tick the box it's on, and number and letter keys do nothing, so a number typed one box too far can't change the scene. A click elsewhere takes the outline away, and the show keys work again; so does Esc, which goes back to the Show screen from a page. In Edit layout, Tab picks the next frame instead |
| Menus and lists | While a menu, a list or a question is open, the keys are for it and never for the show: ↑ ↓ and Enter choose, Esc closes it. The status light's panel and the marker list leave the show keys on, so you can keep one open while you work |
| Every key | **More › App › Help** lists them all as they're set now |

### Edit layout

- **Preview:** with **Preview** on you edit the scene in preview (click a scene to pick it; the one on air goes there if preview is empty). The program, and so the recording and stream, stays exactly as it is until you **Take** or **Cut** it. While you edit, **TAKE** and **CUT** sit in the bar at the top, beside **PREVIEW**, so nothing covers the frames. In a narrow window the bar's buttons get shorter names, and what's used least moves under a **⋯** at the end of its own group; nothing goes away.
- **Preview off:** you edit the scene on air, and a red **ON AIR** label says so, with **Edit in preview** to turn Preview on.
- **Recording or live:** opening Edit layout (`E` or the tab) turns Preview on for you and says so, so a stray `E` and a scroll can't change the picture on air.
- **Undo and redo:** **↶ Undo** and **↷ Redo** sit at the top.
- **Picture** (the picture inside the selected frame): **Fit in frame** shows all of it, **Fill frame** crops it to the frame's shape; then **Zoom**, **✥ Move picture** (drag inside a frame, or use the arrow keys, to move its picture; Option/Alt-drag and Option/Alt + arrows do the same) and **Reset picture** (back to fitted, no zoom, centred; the frame and the scene stay as they are).
- **Scene:** its name, **Audio** (inputs it turns on or off), **Also run…** (commands it runs when it's taken: a title, a pad, a mood; and **Hide graphics**, so titles, logos and the rest fade out while this scene is on air and come back when you leave it), **＋ New scene**, **Reset scene to layout** (both are in the table above), **Duplicate**, and **Remove** (Undo brings it back; it asks first only when something uses the scene or it's on air, and says what). Scenes › Scenes has the same list.
- **Frames:** **Frame** has **Add source** (a new frame showing the source you pick) and, once you click a frame, **Remove**, **To front**, **Whole screen** (the frame itself grows to cover the whole program picture), **Swap for ▾**, the frame's place and size (**X**, **Y**, **W**, **H**) and **⋯**. Drag frames, drag a corner to resize (Shift keeps the shape), scroll to zoom, and double-click to fit or fill. A line under the bar says what the mouse does.
- **Snapping:** as you drag a frame, or its corner, it snaps to the edges and centre of the picture and to the edges and centres of the other frames, and a pink line shows what it's lined up with. The lines are only on your monitor, never in the program. Hold ⌘ (Ctrl on Windows) to put it exactly where you drag it, without snapping.
- **Exact place and size:** with a frame picked, **X** and **Y** are how far its top left corner is from the top left of the program, and **W** and **H** its width and height, all in pixels of the program. Click one, type a number and press Enter (Tab goes on to the next box, Esc leaves it as it was). Each is one step to undo. When the window is too narrow for the boxes they're under **⋯**, at the end of the frame's buttons.
- **Fine moves:** with a frame picked, the arrow keys move it one pixel of the program at a time (Shift + arrow: ten), and ⌘ + arrows (Ctrl on Windows) make it a pixel wider, narrower, taller or shorter (Shift: ten). With **✥ Move picture** on, or Option/Alt held, the arrows move the picture inside the frame instead. Presses close together are one step to undo. While a frame is picked in Edit layout, these keys do only this, even if you've given them something else in Shortcuts.
- **Pick a frame without the mouse:** Tab picks the next frame, left to right and then down, and Shift+Tab the one before. (In a box you're typing in, Tab goes to the next box as usual.)
- **Take a frame out:** with a frame picked, `Backspace` or `Delete` (or **Remove**) takes it out of the scene, also with Shift held. Undo puts it back. With no frame picked they do nothing here.
- **A source by itself:** a source you put full screen from the multiview isn't one of your scenes. Change something in it and it becomes one, at the end of the scenes, with your changes in it.
- **Swap a source:** drag a source from the multiview onto a frame (the frame lights up, and the label by the pointer says what will happen), or right-click a frame (or pick it and use **Swap for ▾**) and choose another source: it shows in the same place and size, keeping Fit or Fill, so you can turn *Cam 2 left* into *Cam 3 left* in one click. A source that's already in the scene (marked ⇄) trades places with it, each picture keeping its own zoom. Undo puts it back.
- **The same framing everywhere:** once a close-up is zoomed and framed as you like it, right-click its frame (or pick it and press **⋯**) and choose **Use this framing in every scene**. Every other scene showing that source gets the same Fit or Fill, zoom and position of the picture; the frames there keep their own place and size. A message says how many scenes changed, and one Undo puts them all back. If one of them is on air, it changes the next time you take it.
- **Saving:** there's nothing to press. Scene edits are saved as you make them (a few seconds after each change, while Edit layout is still open), like every other page, and Undo takes them back. **Done** or Esc goes back to Switch.

The keys above are the built-in ones. Any of them (except the numbered
scene, graphic and pad keys) can be moved or turned off in **More › Remote control
› Shortcuts**, where you can also add your own. The hints on buttons (REC,
TALK, Undo, the graphics) always show the key as it's set now.

## Going live

1. **Add destinations:** open **Record & stream › Streaming** (or **⋯ › Stream ›** at
   the top of the column of panels; the Stream panel appears once you have a
   destination). A show that only records has nothing about streaming on the
   Show screen, and this tab just says so, with one **＋ Add a destination** button:
   click it (or **＋ Add** once there's one) and pick a service. Paste the stream key
   from that platform's dashboard. Add as many destinations as you like and
   tick the ones to use.
2. **Set the quality:** set the stream size, frame rate and bitrate. The
   settings show typical bitrates for the size you pick and how much upload
   speed you need in total. A stream is never faster than the program, so a
   frame rate above the program's is sent at the program's (the Quality line
   shows what's really sent). Keep the total under about 70% of your measured
   upload speed.
3. **Go live:** press **◉ Go live**. With the **Pre-show check**'s tick
   turned on (click the status light at the top right: **Checks**), the
   check runs first and only stops you if something looks wrong.
   - The button pulses **Going live…** while it connects (the line beside
     it names where to), turns pink with a timer once you're live, and
     orange if any destination isn't live.
   - The **Stream** panel shows each destination's state and bitrate, and why
     a destination is reconnecting ("Retrying in 4 s (try 2)", counted up so
     it never says 0 s), in plain words ("Can't reach YouTube. Check the
     internet connection."). Before a scheduled stream, it shows when that is.
   - Adding your first destination also ticks **When going live: also start
     recording** (Record & stream › Streaming), so a stream that drops still leaves a
     full copy here. Untick it if you'd rather not.
   - If a service refuses the stream key before the destination has been live,
     retrying won't help, so Cutaway stops after three tries and says so in orange red
     ("YouTube didn't accept the stream key. Copy a fresh key from YouTube
     Studio…"), with a button to the streaming settings. Once it has been live,
     it keeps trying, in amber. If the service hasn't taken the stream back,
     Cutaway says so: if you ended it there, or changed its settings there,
     stop streaming and go live again.
   - If the computer stops making the stream's picture, every destination it feeds turns
     orange red with the reason, instead of sitting on "Connecting…" or "Live" with
     no picture. A destination that connects but gets no picture for 20
     seconds says so too.
4. **End the stream:** press the button again. By default it asks first
   (**Ask before ending a live stream**, in Record & stream › Streaming,
   under **Going live**).

![Streaming settings](../settings-streaming.png)

| Service | Server |
|---|---|
| YouTube | `rtmps://a.rtmps.youtube.com:443/live2` (secure; new YouTube destinations use it), or `rtmp://a.rtmp.youtube.com/live2` |
| Twitch | `rtmps://ingest.global-contribute.live-video.net:443/app` (secure; `rtmp://live.twitch.tv/app` works too) |
| Facebook | `rtmps://live-api-s.facebook.com:443/rtmp` (RTMPS only) |
| Kick | copy the Stream URL from your Kick dashboard |
| Custom | any `rtmp://` / `rtmps://` server: Restream, vMix, OBS, a media server |
| SRT | `srt://host:port` (an IPv6 address goes in brackets: `srt://[2001:db8::1]:9000`). The optional stream ID goes in its own box, exactly as the receiver has it, whatever characters are in it |

- **Stream format:** streams are always H.264 + AAC with a keyframe every 2
  seconds and a steady bitrate, which is what these services expect.
- **A slow connection** drops its own frames and picks up again at the next
  keyframe; it never holds up the other destinations or the recording. With
  **adaptive bitrate** (Record & stream › Streaming, on by default) the bitrate also
  eases off while a connection struggles, SRT ones included, and the Stream
  panel says so.
- **Vertical destinations:** set a destination to send **the vertical
  version (9:16)** and it gets that instead of the program (see
  [The vertical version](show-tools.md#the-vertical-version)).
- **The stream mix** can differ from the recording mix (**Heard in** on each
  input in Sound › Inputs), and stream levelling keeps it at a steady
  loudness (Sound › Mixer).
- **Stream keys** (and other passwords and tokens, such as an SRT input's
  passphrase or an RTMP input's stream key) are kept in the Keychain
  on a Mac, or Credential Manager on Windows, not in the settings file. The
  file only holds a placeholder like `@keychain:3f9a01c2b7de`. A Mac may ask
  once, after an update, to let Cutaway use them: choose **Always Allow**.
  **Export settings** leaves them out, so an exported file is safe to share.
  After importing one, an input that had a passphrase or stream key stays
  closed until you type it in again, so it never lets just anyone in.

### Scheduling a stream

**Scheduled stream**, at the end of **Record & stream › Streaming**, sets up
your next show ahead of time. It's there once the show has somewhere to
stream to (add a destination first); searching for "scheduled" with ⌘K
takes you to it.

- **Title, description and picture:** what viewers see on the YouTube page.
  The picture is the thumbnail (JPEG or PNG, 1280×720 is best, up to 2 MB).
- **Starts:** the date and time on this computer's clock, written like
  `2026-10-30 19:30`. The settings show the day it falls on and how long
  until then.
- **Who can watch:** public, unlisted or private.
- **Schedule on YouTube** makes the event, so its page (with a countdown and
  a reminder button) is there to share before you go live. **Copy link**
  copies it. Change anything and press **Update on YouTube** (also when
  you're running late, or live). Cutaway also points your YouTube destination's
  stream key at the event, so going live lands on that page.
- **Go live by itself:** tick **At the start time** and Cutaway presses
  Go live for you when it's time, as long as it's open (up to 10 minutes
  late, if the computer was asleep). The top bar counts down the last hour.
- **During the show:** YouTube starts the event when your stream arrives.
  If your internet drops, the event stays open and carries on when
  Cutaway reconnects.
- **At the end:** when you stop the stream, Cutaway waits until YouTube says
  the picture has stopped arriving, then ends the event. That can take a few
  minutes, so leave Cutaway open: the Log says when the event has ended. It only ends this
  show's event, after you've stopped the show. If you're offline it says so
  and keeps trying while it's open, whatever show you open next. If you're
  signed out of Google, or signed in to another account, it says so: end the
  event in YouTube Studio.
- **If a picture keeps arriving after you've stopped,** another computer may
  have carried on with the show. Cutaway then leaves the event open and says
  so: end it on that computer, or in YouTube Studio.
- **Quitting:** if the event is still to be ended, Cutaway saves your
  recording and settings first, then stays until YouTube has ended the event,
  for about three minutes at most, and says **Ending the YouTube event…**. If
  it couldn't be ended, Cutaway says so before it closes. **Quit now** doesn't
  wait. An event that couldn't be
  ended is remembered. The next time Cutaway starts, it makes sure for a
  couple of minutes that no picture is arriving, then ends it, or tells you
  it's still open. An event on another Google account waits until Cutaway
  starts with a show that's signed in to that account.
- **If Cutaway or the computer crashes or restarts while you're live, the
  event stays open on YouTube,** and Cutaway says so when it starts again: go
  live again to carry on with it, or end it yourself in YouTube Studio.
- **Your next show:** once the event is over, press **Schedule the next one**.
  The finished event and its video stay on YouTube, and you can set up
  another one for the new date. If the last event is still open, Cutaway says so
  and you can try again once it has ended (both use the same stream key, so
  your next show would appear on its page too).
- **Two shows scheduled at once:** YouTube starts every event that's waiting
  on a stream key as soon as a picture arrives on it, so two shows with the
  same key both start with the first one. Cutaway warns you when you schedule
  the second (if both are made on this computer), and names the other event if it does start. It doesn't end it,
  because it isn't this show's: end it in YouTube Studio and schedule it
  again. To avoid this, schedule the second show after the first is over, or
  give it a stream key of its own: in the second show, empty the YouTube
  destination's stream key, then press **Schedule on YouTube**, and Cutaway
  makes a new key. (If it's scheduled already, take it off YouTube first.)
  While a picture is arriving on a stream key, Cutaway won't schedule another
  show on it, as that would start at once.
- **Take it off YouTube…** deletes the event, and its video if it has been
  live. It shows the event's title and asks first, because it can't be undone.
  An event that's on air can't be deleted: end it first.
- **The first time**, follow the link under those settings to the
  [YouTube and Google sign-in](after-the-show.md#youtube-and-google-sign-in)
  card on **Record & stream › Other ▾ › Upload**, and press **Sign in to allow
  scheduling YouTube streams** (**Sign in again…** if you're signed in): it
  asks Google to let Cutaway manage your live streams. Back here, the line
  says "Connected as" and your account, and **Schedule on YouTube** appears.
- **Other destinations** (Twitch, Facebook and the others) go live at the
  same moment; set their titles on their own sites.
