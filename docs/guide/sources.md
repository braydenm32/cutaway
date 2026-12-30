[← The manual](README.md)

# Network, phone and PTZ cameras, close-ups, backgrounds and matching cameras

## Network sources

In **Sources › Other ▾ › Network & phone feeds** (or All sources), add a **Network feed**
(then pick SRT or RTMP under **Feed**) or **NDI** and the settings show the
address to send to. To
hear a network source (or the media player), add an audio input whose device
is **Sound from <source name>**.

| Device | What it does | Send to it with |
|---|---|---|
| `rtmp-in:1935/mykey` | Cutaway's own RTMP server, port 1935, stream key `mykey` (leave the key out to accept any) | OBS: Server `rtmp://<this Mac's IP>:1935/live`, key `mykey`. Larix and hardware encoders the same way |
| `srt-in:9000` | Waits for an SRT sender on port 9000 | `srt://<this Mac's IP>:9000` |
| `srt-in:9000?passphrase=…` | The same, but only a sender with the passphrase gets in, and the feed is encrypted | `srt://<this Mac's IP>:9000?passphrase=…` (the settings show it whole) |
| `srt://10.0.0.5:9000` | Calls an SRT listener (another machine, a decoder); add `?passphrase=…` if it uses one | — |
| `ndi:Studio PC (OBS)` | An NDI source by name | Any NDI sender |
| `media` | The media player; files are set in its settings | — |

Anyone on the same network can send to an SRT input that has no
passphrase, and to an RTMP input that has no stream key: give SRT inputs a
**Passphrase** (press **New** for a random one) and keep RTMP's key, above
all on a venue's Wi-Fi. Both are kept in the Keychain (Mac) or Credential
Manager (Windows), not in the settings file, and exported settings don't have
them. If an input's saved one can't be read, or the settings came from
someone else's export, nobody can connect to it until you type it in again.

Senders can use H.264 or HEVC video with AAC sound. Network sources show
"Standing by" until a sender connects, and pick up again if it reconnects. The
source's **Buffer** of 300 ms (the default) suits a wired local network;
raise it for Wi-Fi or the internet. After a few slow seconds the picture may
arrive a little later than usual; it eases back by itself over the next few
minutes.

## Phone cameras

1. **Sources › All sources › ＋ Add → Phone camera** (the same as **＋ Phone
   camera** in Network & phone feeds and in Guests), then **Apply** on the
   bar at the bottom. A phone joins through the guest link, so adding one
   switches Guests on if it was off, and Cutaway says so when it does.
2. **Scan the QR code** (in those settings, or **QR** in the Show screen's
   guests panel) with the phone's camera app, and allow the camera. The phone
   shows its picture and **● Sending** once Cutaway has it.
3. Hold the phone sideways. It uses the back camera at up to 1080p (switch
   lens or to 720p on the phone), keeps its screen on, and reconnects by
   itself if the Wi-Fi drops. After ten minutes without getting through it
   turns its camera off and stops trying, so a phone left on after one show
   never joins the next: press **Start** on it to use it again.

Each code is for one phone at a time. If a second phone scans it, that one
takes over and the first says so, turns its camera off and stops, with a
**Use this phone instead** button. It stays stopped until that's pressed, even if the phone reloads the
page. For two phones, add two phone cameras.

The picture goes straight over your network (the tunnel only carries the
page), so keep the phone on the same Wi-Fi for the best picture. It needs
Safari on iPhone or Chrome on Android (they send H.264, which Cutaway takes).

## PTZ cameras

In **Sources › All sources**, open a camera's **PTZ camera control**: choose
**VISCA over IP** (Sony and most PTZ cameras, port 52381), **VISCA over
TCP** or **UDP** (PTZOptics and others), or **NDI** for an NDI PTZ camera,
and its address. Save presets there or from the **Close-ups & PTZ** panel on the Show screen, which has a joystick (drag from the middle; let go to stop), zoom,
**Home** and preset buttons. The Stream Deck, the remote, MIDI and OSC can
recall presets and move it too.

Each preset keeps its own number for good. Remove preset 2 and preset 3 is
still preset 3, so your keys, macros and Stream Deck buttons go on recalling
the shot they always did.

If a camera hangs up (its power was cut, or its network dropped out), Cutaway
connects to it again at the next press and that press still moves it.

"PTZ" here always means a real, motorised camera. The picture taken from
part of a wider camera is a **close-up**, and there are two kinds: one you
aim, and one that follows people. The **Which one do I want?** card at the
top of **Sources › Close-ups & PTZ** says when to use each, with a button
that starts it (**✕** closes it for good; **Which one?** brings it back).

A **close-up you aim** (a source type) is a camera operator inside
another source: it pans, tilts and zooms around that picture (best from a 4K
camera), with presets it glides to in the time you set. It records like any
source, and starts on the first preset in its list.

Its **Record** row says how it's saved:

- **as its own video file** (the usual): a file of what it showed, like any
  camera's.
- **as a crop of Cam 1** (the camera it's a close-up of): no file of its own, so
  less work for the computer and less disk. One 4K camera split in two is then
  recorded once, not three times. The editor timelines use Cam 1's file for
  its angle, zoomed in and moved to the same shot, so you can still reframe
  it there. If it moved during the recording, Final Cut gets the moves as
  keyframes; in DaVinci Resolve and Premiere a move cuts to where it ended
  (add keyframes there for a glide). Instant replays from it still show its
  shot, cut from Cam 1's recording, aimed as it is when you press Replay.
  This needs Cam 1 itself recorded (otherwise it gets its own file), and
  takes effect from the next recording. Close-ups that follow people always
  get their own file: their shot never stops moving.

Its presets are aimed in **Sources › Close-ups & PTZ**: the wide camera's
picture shows each preset as a numbered box, the shot it's on now in red.
Drag a box to move that preset and scroll over the picture to zoom it; the
small picture beside shows what it sends out. **＋ Preset** adds a close-up in
the middle to drag into place. Moving a preset is saved as you go, without
the camera stopping (a new close-up starts once you press Apply). These
presets keep their numbers too when you remove one.

## Close-ups that follow people, and backgrounds (blur, replace, cut out)

![Background removal and a close-up that follows people](../framing.png)

*The presenter cut out over the slides (no green screen), and a close-up
that follows the person on the right of the wide camera's picture.*

- **A close-up that follows people:** in **Sources › All sources**, **＋ Add** a
  **Close-up that follows people** (or use its button on the card in Sources ›
  Close-ups & PTZ) and pick the wide camera under **Close-up of**, who to
  follow and the shot size (close-up, medium, wide). Add several for several
  people. Use **⋯** on its tile (or right-click it) during the show to change who it follows.
  Its tile says **FOLLOWING** and who (just **FOLLOWING** on a small tile,
  **NOT FOLLOWING** if this computer can't find people).
  - Best from a 4K camera: a 1080p close-up cut from 4K stays sharp. **Zoom
    limit** caps how far a smaller picture is enlarged.
  - Small movements are ignored, so the shot holds steady. When its person
    looks away, the shot holds still for three seconds and then widens until
    they're back. If they walk out of the picture it widens sooner.
  - **It stays with its person.** Until the show starts, "the person on the
    left" is whoever sits there, so people can swap chairs. Once the close-up
    has been on air in a recording or a stream, it keeps to that person
    wherever they go, even if two people cross. It tells them apart by where
    they are and the colours they're wearing, and never works out who anyone
    is. Someone who comes in while its person is away only gets the close-up
    by sitting in that person's seat, and then without the name. When it can't
    tell who's who, because two people dressed alike met or the lights changed
    at the wrong moment, it goes by who sits where and shows no name.
  - **Names are only shown when it's sure.** A name title that follows people
    leaves this close-up's name off while its person is out of the picture, or
    while someone else might be in it, from the moment two people come close
    enough to be mixed up. It also goes for a moment if they hold something up
    in front of them. With two close-ups side by side, one it isn't sure of means no
    names at all. A dark or grainy picture, or a slower computer, makes names
    go missing more often. A missing name is better than a wrong one. The tile
    then says **looking for them**, or **not sure who: choose again** when it
    can't work it out by itself (**NOT SURE WHO** on a small tile).
  - **Two people dressed alike**, in matching shirts or two dark tops, can't be
    told apart by their colours. If they cross or leave the picture, the names
    can stay off until you choose again.
  - **To give it to someone else** during the show, choose who it follows
    again from **⋯** on its tile, even if it's the same choice: it picks from
    who's there now. That also brings the name back when the tile says **not
    sure who**. **If somebody else now sits in that seat, change the
    close-up's name instead:** choosing again gives the old name to whoever it
    picks. If the picture is on the right person, changing the close-up's name
    does the same.
  - The close-up uses the wide camera's frame rate and delay, and is
    recorded to its own file.
- **Blur or replace the background, no green screen:** in a source's
  **Picture adjustments**, tick **Background** and choose what goes behind
  the people: **blurred** (the room softly out of focus, like a portrait
  lens, as strong as you like), **a picture instead** (your own image fills
  the frame behind them), or **cut out** (put the source above slides, a
  background image or another camera in a scene and that shows through).
  **Fast**, **Balanced** and **Best edges** trade speed for finer hair and
  edges. Like the other adjustments it changes the program only; the
  source's own file is untouched.
- On a Mac both use Apple's **Vision** framework on the Neural Engine; on
  Windows, two small open models on the graphics card (see `models/`).
  Nothing leaves the computer.

## Checking your cameras match

**Sources › All sources › Check cameras…** (also one click away under the
status light at the top right, in **Checks**) looks at each camera's picture before
the show and tells you what to change on each camera so they all match and
look their best. It only gives advice: it never changes a camera or the
picture, and everything is measured on your computer.

1. Turn the room lights on as they'll be for the show, and pick the camera
   the others should match (**Match the others to**; your main camera).
2. **Start**. For each camera in turn:
   - Step out of the shot for two seconds while it reads the normal picture.
   - Hold a sheet of plain white paper where a guest sits, facing that
     camera, filling about a quarter of the picture. A green box shows where
     it sees the page; hold still until it moves on. Use the same sheet for
     every camera.
3. Each camera gets a card with a green, amber or red mark and its one or two
   most important fixes. A strip along the top shows every camera with a
   square of its page as it comes out on the program, so you can see the
   match by eye too.
4. Change the camera, then **Check again** on its card. **Mark as done**
   saves any new numbers (white balance, ISO) in its remembered settings.
   **Done** remembers the check, so next time it can tell you if a camera
   got softer.

What it checks:

| Check | What it looks at |
|---|---|
| Colour | The page should come out white, and the same as on the reference camera: warmer, cooler, greener or pinker says which way to move white balance |
| Brightness match | How bright the page is compared with the reference, in stops |
| Too dark or bright | Pure white areas, and how bright faces are |
| Flicker | Bands rolling through the picture, or the whole picture pulsing, when the lights and the shutter are out of step. Where mains power is 50 Hz (Australia, the UK, Europe) use a 1/50 or 1/100 shutter, the camera at 25p and the show at 25 fps; where it's 60 Hz, 1/60 or 1/120 and 30. Which one it suggests comes from the System Frequency in the camera's notes, else from the camera's and the show's frame rates |
| Black level | Blacks that look grey (or crushed) next to the other cameras, usually a camera and capture card disagreeing about the video range (16-235 or 0-255) |
| Focus and grain | How crisp it is and how grainy, compared with the reference and with the last check |

**Remembered settings:** a capture card can't tell Cutaway what the camera
itself is set to, so each camera has **Camera's own settings** under its
picture: the kind of camera, lens, shutter, aperture, ISO, white balance,
Photo Style, luminance level, frequency and frame rate, focus and notes.
Fill them in once (**Copy from** fills them from another camera); they stay
for next time, and the advice uses them: "change white balance from 4300K to
4000K". Underneath is a list of things worth setting once on that kind of
camera, with a separate list for the Panasonic Lumix G85.

**Webcams and built-in cameras** have no settings of their own, so set
**Kind of camera** to webcam and the advice is for its **Picture adjustments**
instead: Warmth, Tint and Brightness, with the values to set. These change the
program only; the camera's own file stays as it came.
