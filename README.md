<img src="assets/logo/cutaway-mac.svg" width="112" alt="Cutaway's icon: a leaning C and A, the A's left leg a red cut, inside a camera's corner brackets with a red recording light">

# Cutaway

A software take on hardware production consoles like the RØDECaster Video. It
captures any number of video sources at once, records each one to its own file,
and lets you switch a composited program feed live. It records the audio coming
from your DAW, both as WAV and inside the video files, and streams the program
to as many places as you like at once.

Cutaway is a single native app for **macOS** (Apple Silicon) and **Windows
11**. Capture, GPU compositing, hardware encoding, file writing, streaming,
the web remote and MIDI are all built in, using the media frameworks that
come with each system. There is nothing else to install: no GStreamer, no
FFmpeg, no drivers. (NDI sources and the virtual camera are optional extras;
see [Installing Cutaway](docs/guide/install.md).)

![Cutaway recording and live on two destinations](docs/screenshot.png)
*Preview/program mode: the host and a remote guest are on air side by side with
a logo, their names, a clock and a ticker, the slides wait in preview, and the
program is recorded and live on two destinations.*

## Download

Get the newest version from the
**[Releases page](https://github.com/braydenm32/cutaway/releases/latest)**:

| For | Download |
|---|---|
| Mac with Apple Silicon (M1 or later), macOS 13 or newer | `Cutaway-<version>-macos-arm64.zip` |
| Windows 11, 64-bit | `Cutaway-<version>-windows-x64.zip` |
| Stream Deck (Mac or Windows) | `Cutaway.streamDeckPlugin` |

**Windows is new:** it passes the same tests as the Mac on every change, but
it hasn't been used on a Windows PC with real cameras yet.

- **Mac:** unzip, move **Cutaway.app** to Applications and open it. It's
  signed and checked by Apple, so macOS only asks whether you're sure you want
  to open an app downloaded from the internet: click **Open**.
- **Windows:** the Windows app isn't signed yet, so the first launch takes one
  extra step. Unzip the whole folder somewhere of your own, such as
  Documents, and run **Cutaway.exe**. When
  **Windows protected your PC** appears, click **More info**, then **Run
  anyway**.

[Installing Cutaway](docs/guide/install.md) has every step, what each system
asks you to allow, and updating.

> **Windows won't open it?**
> - **No "Run anyway" button:** Smart App Control may be on. Open **Windows
>   Security → App & browser control → Smart App Control**. While it's **On**,
>   Windows blocks apps that aren't signed, and Cutaway isn't yet. Turning it
>   off lets Cutaway run, but some versions of Windows can't turn it back on
>   without being reset, so decide whether that's right for this PC.
> - **Cutaway.exe vanished or "contains a virus":** Microsoft Defender
>   sometimes flags new, unsigned apps. Open **Windows Security → Virus &
>   threat protection → Protection history**, check it's Cutaway, and choose
>   **Allow on device**. Then unzip again.
> - **Nothing happens at all:** make sure you unzipped the whole folder first
>   (running it from inside the zip doesn't work).

### What it needs

| | Smallest | Comfortable (several cameras, 4K) |
|---|---|---|
| Mac | Apple Silicon (M1), 8 GB memory, macOS 13 | M1 Pro/Max or newer, 16 GB |
| Windows | Windows 11 64-bit, a graphics card with a video encoder (NVIDIA GTX 1050 or newer, AMD RX 5000 or newer, Intel 7th-generation graphics or newer), 8 GB memory | NVIDIA RTX, recent AMD or Intel Arc, 16 GB |
| Drive | An SSD with room for the show: about 6 GB an hour for each 1080p file | A fast external SSD for 4K and many files |
| Network (streaming) | Upload speed about 1.5 times the stream's bitrate | |

These are a guide, not a promise: the work depends on how many files you
record and their size. The pre-show check adds them up and says when a show
may be too much for the computer.

When a newer version comes out, Cutaway shows a blue dot on **More** in the
rail, and **More › App › Updates & about** offers **Update now**: it downloads
and checks the new version inside Cutaway, then puts it in when you restart or
quit. Your settings, shows and recordings stay as they are. More on
[updating](docs/guide/install.md#updating).
To see which version you have, click the logo at the top left (**About
Cutaway**, with links to what's new and to the manual).

Programmers can also [build Cutaway themselves](docs/guide/install.md#building-it-yourself).

## New to Cutaway?

Start with **[Your first hour](docs/guide/first-hour.md)**. It covers what
your computer needs, opening it the first time, the permissions
to allow, where your files go, what Cutaway sends over the internet, and
the ten things most likely to go wrong in a first show, with their fixes.
Then the first-show guide inside the app walks you through cameras, people,
sound, scenes and a test recording.

## The manual

The **[Cutaway manual](docs/guide/README.md)** has everything, one page per
part of the show. Inside the app, **Help** (More › App) and the **Manual**
button on About open it.

- [Your first hour](docs/guide/first-hour.md)
- [What Cutaway does](docs/guide/features.md): every feature, area by area
- [Installing Cutaway](docs/guide/install.md): downloading, opening and updating it on a Mac or Windows, the virtual camera, NDI
- [Getting started](docs/guide/getting-started.md): the first run, finding your way, and what to do if something goes wrong
- [Running a show and going live](docs/guide/running-a-show.md)
- [Network, phone and PTZ cameras, close-ups, backgrounds and matching cameras](docs/guide/sources.md)
- [Remote guests](docs/guide/guests.md)
- [Remote control, Stream Deck, OSC and MIDI](docs/guide/control.md)
- [Show tools and sound](docs/guide/show-tools.md): title looks and show colours, replay, macros, the teleprompter, sound pads, your DAW, captions, the vertical version
- [After the show: uploads and editing](docs/guide/after-the-show.md): YouTube, Google Drive, DaVinci Resolve, Premiere Pro, Final Cut and REAPER
- [Performance: 4K and many sources](docs/guide/performance.md)
- [Privacy](docs/guide/privacy.md): what Cutaway keeps, what it sends, your guests, and removing it all

## Getting help

When something goes wrong, the [Getting started](docs/guide/getting-started.md#if-something-goes-wrong)
page says where to look. To report a problem, use **More › App ›
Diagnostics → Save a problem report…**. It saves one .zip with the log, your
settings and the devices found, with stream keys and passwords taken out.
Cutaway never sends it by itself.

## For developers

Cutaway is written in Rust, with an [egui](https://github.com/emilk/egui)
interface and a [wgpu](https://wgpu.rs) compositor (Metal on a Mac, DirectX
12 on Windows). How it works, building and testing it, signing releases and
what has been tested where are in **[DEVELOPING.md](docs/DEVELOPING.md)**.
