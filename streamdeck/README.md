# Cutaway for Stream Deck

Run Cutaway from an Elgato Stream Deck (any model, including Stream Deck+
dials and the Stream Deck app's virtual decks).

## Install

1. In Cutaway: **More › Remote control**, turn on **Remote control** and
   note the port (8790) and PIN.
2. Press **Install the Stream Deck plugin…** in **More › Remote control ›
   Stream Deck**, or double-click **Cutaway.streamDeckPlugin** (on the Releases
   page, and in the `streamdeck` folder of the Windows download). The Stream
   Deck app asks to install it. Do it again after an update of Cutaway that
   changes the plugin: it doesn't update by itself. Needs Stream Deck 6.5 or later, on macOS 12+ or Windows 10+.
3. Drag a Cutaway action onto a key. In its settings, enter the address
   (`127.0.0.1:8790` when Cutaway runs on the same computer) and the PIN,
   once: every key shares them.

## Actions

| Action | Key | Notes |
|---|---|---|
| Scene | like the Show screen's scene button (the default: into preview when Preview is on, otherwise taken), or always take, always preview, or cut | live picture of the scene, red border and a filled dot on air, green border and a hollow ring in preview |
| Source | a source full screen | live picture and tally |
| Take / Cut | preview to program | lit while something is in preview |
| Preview | Preview mode on/off, as the Show screen's Preview button | green while on, with the scene in preview |
| Back | back to the last scene (the one on air before this) | |
| Transition | cut, mix, wipe, push, dip, stinger | lit when it's the current one |
| Record | start; hold a second to stop | dark with a pulsing red dot and the running time (the Show screen's REC turns solid red instead); an amber edge when something needs a look (drive nearly full, a source lost, a recording problem); SAVING 40% while the last recording is finished |
| Go Live | hold to go live, hold to end | GOING LIVE… while it connects, then pink with the running time; "LIVE 1 of 2" with an amber edge while a destination isn't live, as on the phone; holds can be turned off |
| Marker | drop a marker, plain or named (one of your quick marker names or your own) | shows its name |
| Graphic | show/hide a logo, title or lower third | lit while on |
| Audio Input | on/off, with a level meter; turning a mic off while recording or live takes a one-second hold (on is a press) | on a Stream Deck+ dial: turn for level, press or tap for on/off |
| Auto Switching | follow who's talking on/off | |
| Captions | live captions on/off | |
| Virtual Camera | the virtual camera on/off (the program as a camera in Zoom, Teams, Meet…) | lit while on; "unavailable" where the computer has none |
| Media Player | play/pause, next, restart, previous | shows the item playing |
| Sound Pad | play a pad (press again to stop) | the pad's colour, filling as it plays, with the seconds left; "while held" pads play while the key is down |
| Syrinscape | one of Cutaway's Syrinscape buttons | lit while that mood or sound is playing |
| Talkback | your mic in the presenters' ears | while held (or press on, press off) |
| Clip | save the last few seconds as a clip | while recording; the length is Cutaway's setting or the key's own |
| Timer | start/pause, reset, start, pause or stop a countdown or stopwatch | shows its time |
| Guest | a remote guest: show them full screen or in preview. Pick one by name and the key keeps to them when the list of guests, shared screens and phones changes | green with their name when they're on; the border shows the tally |
| Fade to Black | hold a second to fade the program (picture and sound) to black; a press fades back up | "BLACK" with an amber edge while it's black |
| Instant Replay | play the last few seconds again (slow motion if set) while recording | red while it plays; press again to stop |
| Macro | run one of Cutaway's macros | the macro's colour and name |
| PTZ Camera | go to a preset, home, or pan/tilt/zoom while held (a PTZ camera or a close-up you aim) | the preset's name; the border shows the camera's tally |
| Teleprompter | roll/pause, faster, slower, back, forward, top | green while rolling, with the speed |
| Viewer Comment | show the next chat comment, or hide it | amber while one's on screen, with how many are waiting |
| Rundown | next segment, previous, or stop | the next key shows this segment's time left (an amber edge when over) and what's next |
| Command | any Cutaway command | e.g. `preview:2`, `graphic:Logo:on`, `gain:Mic:-6` |

Long scene and source names take two lines.

### Multi Actions

A step that turns something on or off always does the one you choose from the
list beside its title in the Stream Deck app, needs no hold, and never switches
over, so a second press does no harm:

| Step | Choose |
|---|---|
| Record | **Start recording** or **Stop recording** |
| Go Live | **Go live** or **End stream** |
| Fade to Black | **Fade back up** or **Fade to black** |
| Graphic | **Show** or **Hide** |
| Preview | **Preview on** or **Preview off** |
| Audio Input, Talkback, Auto Switching, Captions, Virtual Camera | **Turn on** or **Turn off** |

**End of show**, for example, is three steps: Fade to Black set to **Fade to
black**, Record set to **Stop recording**, Go Live set to **End stream**.

A step starts at the first of its two. If the Stream Deck app doesn't say which
was chosen, the step does nothing and shows the alert mark.

A Sound Pad plays to its end, and Media Player, Timer, Teleprompter, Viewer
Comment and Instant Replay only ever start. To stop one, set the step's button
to **Pause** or **Stop** (Timer) or **Hide** (Viewer Comment), or use a Command
key (`pads:stop`, `media:Clips:pause`, `prompter:pause`, `replay:stop`).

A step made with plugin 0.9.14 or older works exactly as it did there: it does
what the key does by itself (so it can switch over at each press), and nothing
where that takes a hold. Click it and choose from **This step** in its
settings, and from then on it does that every time.

These 16 keys are in `manifest.json` twice for this. The Stream Deck app tells
the plugin the same about an old step as about a new one set to its first
choice, so the new keys have names of their own (ending in `.v2`), and the old
ones stay, hidden from the list, for the keys and steps people already have.

### Guest keys

A Guest key whose guest was picked by name keeps to that guest. One with
nothing picked is for the first guest, and one from an older plugin goes by its
place in the list, as it always did, until you pick a name in its settings.

### Pictures and colours

Live pictures refresh once a second by default (choose Smooth (twice a second), Slow or Off
in any key's settings).

Colours mean what they mean on the Show screen: red is on air, green is
preview, pink is a live stream, amber means "have a look". Red is also
Record's dot, Instant Replay while one plays, an input that's off, the top of
an input's level meter, and a timer or segment that has run over. Keys
send numbers as places (`scene:#2`), so a scene named "2" can't be mistaken
for the second one.

## How it works

The plugin (`app.cutaway.streamdeck.sdPlugin/bin/plugin.js`) has no
dependencies: it talks to the Stream Deck app and to Cutaway's remote
control (`/api/ws` for state and commands, `/api/key/…png` for key
pictures) with a small built-in WebSocket client.

## For developers

```sh
python3 make_icons.py                       # redraw the icons (the plugin icon is Cutaway's logo, from ../assets/logo)
npx @elgato/cli validate app.cutaway.streamdeck.sdPlugin
./pack.sh   # → Cutaway.streamDeckPlugin (a test checks it matches the folder)
node test/mock-streamdeck.js 127.0.0.1:8790 1234       # end-to-end test against a running Cutaway
node test/keys.js                                      # Guest keys and Multi Actions, with a stand-in for Cutaway and for the settings panel
```

The test stands in for the Stream Deck app: it takes scene 2, starts a
recording, checks a short press doesn't stop it but a held one does, turns a
dial, plays a pad, talks back, steps the rundown, starts a timer, saves a
clip, fades to black and back (and checks that a held FTB or mic key still
fades out or turns the mic off when someone else got there first), rolls the
prompter, recalls a PTZ preset, and checks the key pictures and the settings panel (the pad, talkback, rundown,
timer, macro, prompter and PTZ checks run when the show has them).
