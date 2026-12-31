[← The manual](README.md)

# Installing Cutaway

Cutaway comes ready-made: download it, open it, allow what it asks for.
There is nothing to build and nothing else to install.

- [Install on a Mac](#install-on-a-mac)
- [Install on Windows](#install-on-windows)
- [Updating](#updating)
- [Virtual camera](#virtual-camera) and [NDI](#ndi), both optional
- [What's different on Windows](#whats-different-on-windows)
- [Building it yourself](#building-it-yourself), for programmers

## Install on a Mac

Needs a Mac with Apple Silicon (M1 or later) and macOS 13 Ventura or newer.

1. **Download** `Cutaway-<version>-macos-arm64.zip` from the
   [Releases page](https://github.com/braydenm32/cutaway/releases/latest)
   (under **Assets**).
2. **Put it in Applications:** double-click the zip if your browser hasn't
   unzipped it already, then drag **Cutaway.app** to your **Applications**
   folder. The virtual camera only works from there.
3. **Open it.** The app is signed and checked by Apple, so macOS only asks
   whether you're sure you want to open an app downloaded from the internet:
   click **Open**. It asks once.
4. **Allow the camera and microphone** when macOS asks, just after Cutaway
   opens.
5. **Allow the rest as you need it.** macOS asks the first time you use each:
   - **Screen Recording**, for a screen or window source: turn Cutaway on in
     **System Settings → Privacy & Security → Screen Recording**, then quit
     and reopen Cutaway.
   - **Local Network** (macOS 15 and later), for the phone remote, a network
     source or a stream server on your network.
   - **Incoming connections**, for the same things, if the Mac's firewall is
     on.
   - **Speech Recognition**, for live captions.

Said no by mistake? [Permissions to allow](first-hour.md#permissions-to-allow)
says where to change each one.

## Install on Windows

Needs Windows 11 (64-bit, Intel or AMD) and a DirectX 12 graphics card.
**The Windows version is new:** it's built from the same code as the Mac
version, and GitHub's Windows machines run its tests and a test recording on
every change, but it hasn't been used on a Windows PC with real cameras yet.
Expect some tuning on first contact; the log
(`%LOCALAPPDATA%\Cutaway\Logs\Cutaway.log`) and the status light (top
right) are the places to start.

1. **Download** `Cutaway-<version>-windows-x64.zip` from the
   [Releases page](https://github.com/braydenm32/cutaway/releases/latest)
   (under **Assets**). The Windows app isn't signed yet, so your browser may
   hold it back. In Edge, open **Downloads**, point at the file and choose
   **⋯ → Keep**, then **Show more → Keep anyway**.
2. **Unzip it:** right-click the zip and choose **Extract All…**. Running it
   from inside the zip doesn't work. Then move the **Cutaway** folder
   somewhere of your own, such as Documents or the Desktop: from there,
   Cutaway can update itself.
3. **Open it:** in that folder, double-click **Cutaway.exe**. A blue
   **Windows protected your PC** window opens, because the app isn't signed.
   Click **More info**, then **Run anyway**. It asks once. If there's no
   such button, or Cutaway.exe has gone, see
   [Opening Cutaway the first time](first-hour.md#opening-cutaway-the-first-time).
4. **Cameras and microphones:** if they don't show, turn on **Windows
   Settings → Privacy & security → Camera** (and **Microphone**) → **Let
   desktop apps access…**.
5. **Firewall:** the first time you turn on the phone remote, a network
   source, the stream server or guests, Windows asks whether to let Cutaway
   accept connections. Say yes for **private** networks (they may be under
   **Show more**). If you said no, the phone can't connect:
   go to **Windows Security → Firewall & network protection → Allow an app
   through firewall**, find Cutaway and tick **Private**.

The download leaves out ASIO. Audio interfaces still work, through Windows
audio; for ASIO, [build it yourself](#building-it-on-windows).

Settings are in `%APPDATA%\Cutaway\config.toml`, and recordings go to
`Videos\Cutaway`.

## Updating

Cutaway tells you when a newer version is out: a blue dot shows on **More**
in the rail, and **More › App › Updates & about** says what's new. (It asks
GitHub once, when it starts. Turn that off in **More › App › General**.)

1. Press **Update now**. Cutaway downloads the new version and checks it
   while you carry on.
2. Press **Restart to update** once recording, streaming, saving and uploads
   have finished, or **When I quit** to have it put in the next time you
   close Cutaway.

Your settings, shows and recordings stay as they are. To have every update
arrive that way, tick **download it by itself, and put it in when I quit**
in **More › App › General**, beside **Updates**.

- **It's checked first.** The download has to match the release's
  fingerprints, those have to be signed by Cutaway's maker, and the new
  version has to start. The old one is kept
  until the new one has run for a few seconds, and comes back by itself if it
  doesn't start. (On Windows, a new version that gets stuck as it opens is closed
  after about two minutes, and the old one comes back.)
- **If Cutaway can't change its own folder,** the notice takes you to the
  download page instead. On Windows, move the Cutaway folder somewhere of
  your own. On a Mac, an administrator has to update it.
- **If an update can't go in,** the Cutaway you had stays, and opens again
  by itself, after a short wait, if you pressed **Restart to update**. It says why and what
  to do: another program may be using its files, or antivirus may have taken
  part of the new version.
- **On Windows, an update that changes the virtual camera** asks you to
  reinstall it (**Record & stream › Other ▾ › Screens & virtual camera**),
  which needs administrator rights once.
- **The Stream Deck plugin doesn't update with Cutaway.** If What's new says
  its keys have changed, [install it again](control.md#stream-deck).
- **Doing it by hand** works too: quit Cutaway, download the new version as
  above, and replace the old app or folder with it.

If Cutaway can't reach its releases page, **Updates & about** says it can't
check, rather than that you're up to date.

## Virtual camera

The program can be a camera called **Cutaway** in Zoom, Teams, Meet and
others. Install it once:

1. On a Mac, make sure **Cutaway.app** is in **Applications**; macOS only
   loads camera extensions from there.
2. Choose **Record & stream › Other ▾ › Screens & virtual camera ›
   Install…**. Windows 11 asks for administrator rights. A Mac may ask you to
   approve the extension in System Settings (**Privacy & Security** on macOS
   13 and 14; **General → Login Items & Extensions** on macOS 15 and later).
3. On the Show screen, press **⋯** beside CUT / MIX and tick **Virtual
   camera**. In the video-call app, choose the **Cutaway** camera, and your
   interface or a loopback device as the microphone.

## NDI

NDI is optional, and Cutaway doesn't include it. Choose **NDI** as a
source's type in **Sources › Other ▾ › Network & phone feeds** and pick from the senders it
finds. To send the program (and, if you like, every source) to the network
as NDI, turn it on in **Record & stream › Other ▾ › Screens & virtual camera › NDI output**; it shows
how many receivers are watching. PTZ cameras on NDI can be steered from
Cutaway (see [PTZ cameras](sources.md#ptz-cameras)).

If NDI isn't installed, those settings offer **Install NDI…**: it downloads
NDI's free runtime from NDI and opens its installer, which asks for your
password. Cutaway picks NDI up as soon as it's installed, without a restart,
and starts any NDI sources and NDI output that were waiting for it. The
pre-show check offers the same when a show uses NDI on a computer without
it. NDI Tools, from [ndi.video](https://ndi.video/tools/), works
too. Nothing else changes if NDI isn't installed.

NDI® is a registered trademark of Vizrt NDI AB.

## What's different on Windows

| | Mac | Windows |
|---|---|---|
| Cameras, capture cards | AVFoundation | Media Foundation (webcams, USB/PCIe capture cards) |
| Screen | ScreenCaptureKit | Windows Graphics Capture, scaled and converted on the graphics card, or on the processor if the card can't (set `CUTAWAY_CPU_SCREEN_CONVERT=1` to always use the processor) |
| Encoding | VideoToolbox: H.264, HEVC, ProRes | The graphics card's H.264/HEVC encoder (NVIDIA, AMD, Intel), or Microsoft's software H.264. No ProRes |
| Decoding (players, network sources, replays, MJPEG webcams) | VideoToolbox | Media Foundation on the graphics card, or in software if the card can't (set `CUTAWAY_SOFTWARE_DECODE=1` to always use software) |
| Audio | CoreAudio | Windows audio (WASAPI). In a copy you [build yourself](#building-it-on-windows), **ASIO** too (interfaces show as "ASIO: …", every channel) |
| Live captions | Apple's speech recognition | **Whisper**, on the PC: the speech model downloads once from Graphics › Other ▾ › Captions (57 MB Fast, 181 MB Accurate) |
| Close-ups that follow people, background removal | Apple's Vision | Open models (YuNet, PP-HumanSeg) on the graphics card through ONNX Runtime and DirectML |
| Virtual camera | A camera extension: **Record & stream › Other ▾ › Screens & virtual camera › Install…** once, with Cutaway in Applications (not in builds you make yourself unless you sign them) | Windows 11's virtual camera: **Record & stream › Other ▾ › Screens & virtual camera › Install…** asks for administrator rights once |
| Log | `~/Library/Logs/Cutaway` | `%LOCALAPPDATA%\Cutaway\Logs` |

Everything else (switching, graphics, the mixer, recording formats,
streaming, network sources, NDI, the remote, OSC, MIDI and the Stream Deck
plugin) is the same. Two small differences: Windows' AAC encoder tops out at
192 kbit/s, and HEVC network sources and clips need Microsoft's free **HEVC
Video Extensions** on some PCs.

## Building it yourself

This part is for programmers. The download above is the same app, ready to
use. How the code works is in [DEVELOPING.md](../DEVELOPING.md).

Builds of every change are also kept on GitHub, under **Actions → macOS** (or
**Windows**) **→** a run **→ Artifacts**. Those aren't signed, so a Mac refuses
them the first time: **System Settings → Privacy & Security → Open Anyway**
lets them in.

### Building it on a Mac

1. **Command line tools:** in Terminal, run `xcode-select --install` (skip if
   you already have Xcode).
2. **Rust:** install it from https://rustup.rs, then add the Apple Silicon
   target:
   ```sh
   rustup target add aarch64-apple-darwin
   ```
3. **Build the app:** in this project's folder, run:
   ```sh
   ./macos/bundle.sh --install
   ```
   This builds `Cutaway.app` and copies it to Applications. Without
   `--install` it stays in `target/Cutaway.app`.

You can also run it straight from Terminal, which is handy for the
command-line options:

```sh
cargo run --release -- --list-devices
cargo run --release
```

**The virtual camera in your own build:** macOS only runs camera extensions
from apps signed with a paid Apple Developer account, so a copy you build has
no **Virtual camera** switch. If you have such an account, this is the
one-time signing step:

1. In your [Apple Developer account](https://developer.apple.com/account),
   create an App ID `app.cutaway.Cutaway` with the **System Extension**
   capability, and an App ID `app.cutaway.Cutaway.Camera`.
2. Create a **Developer ID** provisioning profile for `app.cutaway.Cutaway`
   and download it.
3. Build and sign:
   ```sh
   ./macos/bundle.sh
   ./macos/virtualcam/build.sh "Developer ID Application: Your Name (TEAMID)" TEAMID ~/Downloads/Cutaway.provisionprofile
   ```
4. Copy `target/Cutaway.app` to `/Applications`, open it, and install the
   camera as in [Virtual camera](#virtual-camera).

### Building it on Windows

1. **Tools, once:** [Rust](https://rustup.rs) and the
   [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)
   with **Desktop development with C++** (it includes CMake). For ASIO
   interfaces, also LLVM: `winget install LLVM.LLVM`.
2. **Build:** in this project's folder, in PowerShell:
   ```powershell
   powershell -ExecutionPolicy Bypass -File windows\build.ps1
   ```
   The first time, it downloads ONNX Runtime (for close-ups that follow people and
   background removal) and Steinberg's ASIO SDK. The result is
   `dist\Cutaway` (run `Cutaway.exe`) and a zip of it to copy to other PCs.
   `-NoAsio` builds without ASIO.
