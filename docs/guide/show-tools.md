[← The manual](README.md)

# Show tools and sound

## Titles: looks and show colours

- **Show colours:** at the top of **Graphics › All graphics**, set your
  show's **text**, **background** and **accent** colours once. Every title,
  ticker and clock that uses them changes straight away, on air too, as one
  Undo step.
- **Which graphics use them:** pick a title, ticker or clock and choose
  **Show colours** or **Its own colours** beside **Colours**. New ones start
  on Show colours. Graphics from a show made before there were any stay on
  their own colours, exactly as they were, until you change them over.
  Tickers and clocks use the text and background colours; the accent is for
  titles.
- **A title's look:** pick a title, then one of the samples beside **Look**:
  - **Box:** the name over the second line in a plain box.
  - **Accent bar:** the box with a solid bar in the accent colour down its
    left edge.
  - **Two-tone:** the name on a band of the accent colour, the second line
    on the background colour under it. With no second line it's one band. If
    your text colour can't be read on the accent (white on yellow), the name
    takes the background colour.
  - **Bold banner:** large text on a band right across the picture, at the
    title's height. **Position** (across) moves its text; **Width** doesn't
    change it.
- **Box opacity** (under **Colours**) is how solid the background is, in
  every look. Raise it if a name is hard to read over a bright picture.
- **Long names** make the box wider, not the words smaller: **Width** is how
  wide it is for a short name, and it grows away from the side it's on. Only
  a name too long for the picture gets smaller, never too small to read, and
  then ends in "…". Except for Box, a title set too close to the picture's
  edge is moved in, so nothing is cut off.
- **Any language, and emoji:** names, comments, tickers and clocks' labels
  can be in any language this computer has a font for (Macs and Windows PCs
  come with nearly all of them), including ones read from right to left, and
  can have emoji. A ticker that starts with Arabic or Hebrew moves to the
  right, so its first word comes on first. The one thing left out is a
  character no font here has.

## Replay, macros, ticker, comments and the teleprompter

- **Instant replay:** while recording, a **Replay** button appears beside
  the scenes on the Show screen, under the transitions. It plays the last few
  seconds (Scenes › Switching, under **Instant replay**, sets how many, and
  the slow motion speed) over the program, labelled "REPLAY", and fades
  back to live; while one plays the button reads **Stop replay**.
  It comes from the recording itself, so it costs nothing extra.
  - **From any camera:** right-click **Replay** for **Slow**, each camera
    and **the last 5 / 10 / 20 / 30 s**. Pick a
    camera to see
    the moment from its angle, even one the program wasn't showing, or
    **Every angle** (2 to 4 cameras, in a grid). **Plays back** in
    the replay settings sets what a plain click plays. It uses each camera's
    own file, so the camera needs **Record to its own file** on (and files
    that aren't ProRes, which are too big to keep in memory).
- **Macros:** **More › Show tools › Macros:** a name, a colour and a list of commands
  (any from the [command list](control.md#every-command), with `wait:` between). They're buttons on the
  Show screen, Stream Deck keys and remote buttons, and can be cues.
- **Scrolling ticker:** **Graphics › Other ▾ › Tickers & web overlays → ＋ Scrolling ticker:** the text, a label
  and the speed. ✎ on its button changes the text live.
- **Web page overlays:** **Graphics › Other ▾ › Tickers & web overlays → ＋ Web page:** an address
  (or **Choose file…** for an HTML file) and the size the page is laid out
  at (the program's size by default). Its button shows and hides it like
  any graphic; **⟳** beside it (or **⟳ Load again** on its page) loads the page again. Pages are drawn by
  Google Chrome or Microsoft Edge (or Brave, Chromium or Vivaldi), run
  hidden in the background, so one of them needs to be installed: every
  Windows PC has Edge. A page's sound isn't heard.
- **Viewer comments:** **More › Show tools › Viewer comments:** your Twitch channel
  (no sign-in needed) and/or a YouTube live video, which needs a YouTube API
  key (free; it goes in the [YouTube and Google sign-in](after-the-show.md#youtube-and-google-sign-in)
  card on **Record & stream › Other ▾ › Upload**, and this page says whether it's there).
  Comments appear in the Show screen's **Comments** panel; click one to put
  it on screen (styled in those settings), or **Show next**. In a new show a
  comment sits just above where titles go, and moves up if one is in its way.
  The Comments panel
  appears on **Show** once you've set a Twitch channel or a YouTube stream
  here. The page itself is always there, so you can set it up before going live.
- **Teleprompter:** **More › Show tools › Teleprompter:** type or paste the script
  (a long one scrolls in its box, so the settings under it stay in view), or
  use the rundown's segment notes (it then jumps to each segment as the
  rundown moves on). Show it on the second screen (**Record & stream › Other ▾ › Screens &
  virtual camera › The teleprompter**), or open `http://<address>:8790/prompter` on
  a tablet, which needs the remote control on. Mirror it for a glass
  prompter. Roll, pause, speed and jumps work from the Teleprompter panel,
  the Stream Deck, the remote, MIDI, or a keyboard on the tablet (space,
  arrows).

## Sound pads, Syrinscape and talkback

- **Sound pads:** **Sound › Pads → ＋ Add sounds…** (WAV, AIFF,
  MP3, AAC/M4A, FLAC, Ogg or CAF). A pad plays the first 10 minutes of its
  file (5 for one at 192 kHz), and a longer file says so on its row. Each pad has a name, colour, how it plays
  (once, loop, or while held), a level and a fade-out. Cutaway adds a **Sound
  pads** audio input for them, with its own fader, meter and WAV file (it
  waits for **Apply** on the bar, as a new input does). Tick
  **Duck under voices** on it (in Sound › Inputs, under **Advanced**) to keep beds below the talking.
- **Syrinscape:** **Sound › Other ▾ › Syrinscape:** paste your Syrinscape key (the auth
  token from syrinscape.com/account/auth-token), press **Test**, then **Load my
  soundsets** and **＋ Add** the moods and sounds you want as buttons (or
  paste a remote-control link). A sound that goes on is stopped by a second
  press; one that plays once (a one-shot, like a thunderclap) plays at every
  press. If an older button, or one from a link, still stops at the second
  press, choose its soundset once in the list there. Keep the Syrinscape Online player open. To
  hear it in Cutaway, add an audio input set to **Sound from an app** → your
  browser or the Syrinscape app (on a Mac, allow Screen Recording when
  asked), or route the player to a virtual cable. ▶ beside a button plays
  it now (■ stops it), and **Volume** sets Syrinscape's own volume.
- **Talkback:** **Sound › Other ▾ › Headphones & talkback → Talkback:** choose your
  mic: one you use only for talkback, as it's left out of the recording, the
  stream and what guests hear (its strip says **TB**). Its own WAV file, if it
  records one, still has everything said on it. Add the presenters' headphones under **More outputs** (tick
  **Talkback**). Hold **TALK** or `B` to speak to them. Remote guests don't
  hear it until you tick **remote guests too** (beside **Guests hear it**),
  best done before they join: a guest who's already on has to reload their page
  and press **Join** again.
- **Callers:** **More outputs → ＋ Caller's own mix** (a mix-minus, so they don't hear
  themselves): pick the output channels that go to the phone hybrid or call app, and tick
  the caller's input under **Leave out**.

## Getting your DAW's audio in

Cutaway records from audio *inputs*, so route the DAW's output to one:

- **Two computers, or a hardware mixer:** send the DAW's output into your audio
  interface inputs. In **Sound › Inputs**, pick the interface and set
  how many channels to capture. Then set the mix channels to the pair carrying
  the DAW mix, e.g. 3 and 4.
- **Same Mac:** set the DAW's output to a loopback device and pick that device
  in Cutaway. BlackHole (free) and Rogue Amoeba's Loopback both work. Many
  interfaces (RME, MOTU, UA, Focusrite) also have a built-in loopback channel
  pair you can use.
- **Lip sync:** cameras are usually 2–5 frames behind the audio. Press
  **Measure lip sync…** (Sound › Inputs, or in the pre-show check),
  then clap once, sharply, where every camera can see it. Cutaway finds the
  clap in every camera and every input and shows the delays it suggests;
  tick the ones to apply. (`cutaway --measure-sync` does the same from the
  command line.) You can also set **Delay** on any input or source by hand.

## Captions, transcripts and the podcast

- **Captions:** turn them on in **Graphics › Other ▾ › Captions** (it saves as
  you go) and pick what to
  listen to (the mix, or one input) and the language. The first time, macOS
  asks for **Speech Recognition** permission; on Windows, press
  **Download** for the speech model (once). Captions appear on the stream,
  and on the recording too if you choose (**Show on**). **CC** (or `C`)
  shows and hides them during the show. In a new show they never cover a
  title, a ticker or a comment, nor the middle of the picture, where faces
  are: they go just above it, on one line if that's what fits, or beside it
  when there's no room above.
  (Shows saved before this keep their captions and comments where they are.)
  - Recognition runs on your computer. On a Mac, if a language isn't
    installed, the page says so: turn on Dictation for it in System Settings
    → Keyboard, which downloads it.
  - Each recording gets `Transcript.txt`, `Captions.srt` and `Captions.vtt` (for
    YouTube and editors), timed to the recording.
- **Input tracks:** **Record & stream › Quality and files**, under **For editing**: turn on **Each input
  on its own track** to put every input on its own track in the Program file. **Input tracks**
  picks whether that's before or after the fader.
- **Podcast:** **Record & stream › Quality and files**, under **Podcast**, makes an M4A of the mix
  after each recording: measured, levelled to the target loudness (−16 LUFS for
  Apple Podcasts and Spotify), peaks limited to −1.5 dB, optionally mono,
  tagged with the title, show and author, with the markers as chapters.

## The vertical version

**Record & stream › Other ▾ › Vertical version** makes a 9:16 version of the show (1080×1920
or 720×1280) alongside the program, from the same sources. It appears as a
tall monitor beside the program; click it to change its settings.

- **Each scene gets a tall layout:** automatically, a full-screen source
  fills it, picture in picture keeps its inset (at the top right, clear of
  the captions and buttons apps put at the bottom), and side-by-side and
  grid scenes are stacked top to bottom, edge to edge. While a logo or clock
  shows at the top right, the inset moves to the top left, or below them when
  both corners are taken. Or choose **Stacked** or **One
  source** for any scene.
- **Each source gets a framing:** which part of its picture fills a tall
  frame (slide it to where the person sits) and how close.
- **Graphics:** the program's titles, logos and tickers come along, across
  its width: ones at the top stay near the top, the rest sit low down. Turn
  them off if you'd rather not.
- **Record** it in each recording as `Program_Vertical`, with the recording mix,
  and/or **stream** it: in Record & stream › Streaming, set a destination to send
  the vertical version.
- Wipes, pushes and dips become mixes in the tall picture; fade to black,
  replays and stingers come along.
