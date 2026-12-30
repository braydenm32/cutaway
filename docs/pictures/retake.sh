#!/bin/bash
# Retakes every picture of Cutaway in the README and the manual, from the demo
# show in this folder. On Linux, after building Cutaway:
#
#   cargo build --release && docs/pictures/retake.sh
#
# Name some to retake only those: show, light, charcoal, streaming, check,
# phone, keys, cutout. See "The manual's pictures" in docs/DEVELOPING.md.
#
#   BIN=…       the app, if it isn't in target/release
#   OUT=…       where the pictures go, if not docs/
#   SCREEN_NO=… a free X display number (99)
#   HURRY=1     go before everything else on a busy computer (needs root)
#
# Needs Xvfb, xdotool, ImageMagick, Node with Playwright, Google Chrome,
# python3 with Pillow, and ONNX Runtime (pip install onnxruntime will do, or
# set ORT_DYLIB_PATH), which finds the people as it does on Windows.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
BIN=${BIN:-${CARGO_TARGET_DIR:-$ROOT/target}/release/cutaway}
OUT=${OUT:-$ROOT/docs}
SCREEN_NO=${SCREEN_NO:-99}
REMOTE=127.0.0.1:18790
GUEST=http://127.0.0.1:18792/g/morninghana
WANTED=" ${*:-show light charcoal streaming check phone keys cutout} "
PIN=$((100000 + RANDOM % 900000))

say() { echo "retake: $*" >&2; }
for tool in Xvfb xdotool import convert node python3 curl; do
  command -v "$tool" >/dev/null || { say "$tool is missing"; exit 1; }
done
[ -x "$BIN" ] || { say "no app at $BIN: build it first (cargo build --release), or set BIN"; exit 1; }
if [ -z "${ORT_DYLIB_PATH:-}" ]; then
  ORT_DYLIB_PATH=$(python3 -c 'import glob, importlib.util as u, os; print(glob.glob(os.path.join(os.path.dirname(u.find_spec("onnxruntime").origin), "capi", "libonnxruntime.so*"))[0])' 2>/dev/null) \
    || { say "ONNX Runtime is missing (pip install onnxruntime, or set ORT_DYLIB_PATH)"; exit 1; }
fi
export ORT_DYLIB_PATH
# Drawing the window in software leaves the rest of the app two cores of four.
export LP_NUM_THREADS=2
# (Linux shares the processor between sessions first, so this one's own comes too.)
if [ -n "${HURRY:-}" ]; then
  [ -n "${HURRIED:-}" ] || HURRIED=1 exec setsid -w "$0" "$@"
  echo -15 > /proc/self/autogroup
fi

WORK=$(mktemp -d /tmp/cutaway-pictures.XXXXXX)
RUNNING=()
stop() { # everything this started, newest first
  local i
  for ((i = ${#RUNNING[@]} - 1; i >= 0; i--)); do kill "${RUNNING[i]}" 2>/dev/null || true; done
  for i in "${RUNNING[@]}"; do wait "$i" 2>/dev/null || true; done
  RUNNING=()
}
finish() {
  local ok=$?
  stop
  if [ $ok = 0 ]; then rm -rf "${WORK:?}"; else say "it didn't finish: the app's own words are in $WORK"; fi
}
trap finish EXIT
trap 'say "stopped at line $LINENO: $BASH_COMMAND"' ERR
trap 'exit 130' INT TERM

# The show's files, away from the repository, with nothing of this computer's.
cp -r "$HERE/sources" "$WORK/"
mkdir "$WORK/sounds"
python3 "$HERE/sounds.py" "$WORK/sounds"
python3 - "$WORK/sources/guest.png" "$WORK/guest.y4m" <<'PY'
import sys
from PIL import Image
y, cb, cr = Image.open(sys.argv[1]).convert("RGB").resize((640, 360)).convert("YCbCr").split()
frame = b"FRAME\n" + y.tobytes() + cb.resize((320, 180)).tobytes() + cr.resize((320, 180)).tobytes()
open(sys.argv[2], "wb").write(b"YUV4MPEG2 W640 H360 F25:1 Ip A1:1 C420\n" + frame * 25)
PY

# It's a morning show: nine and a bit wherever this runs.
export TZ="SHOW$(($(date -u +%-H) - 9))"

# app <show file> <look> <width> <height>: the demo show, in a window this
# size at two pixels to a point, with the switches for --ui-test before it.
app() {
  local show=$1 look=$2 w=$3 h=$4 home
  home=$(mktemp -d "$WORK/home.XXXXXX")
  sed -e "s|^folder = .*|folder = \"$home/Recordings\"|" -e "s#= \"\(sources\|sounds\)/#= \"$WORK/\1/#" "$HERE/$show" > "$home/show.toml"
  printf 'look = "%s"\ncheck_before_start = %s\n' "$look" "${CHECK:-false}" >> "$home/show.toml"
  [ -z "${FPS:-}" ] || sed -i "0,/^fps = 10/s//fps = $FPS/" "$home/show.toml" # (the program's; the cameras' stay)
  # A made-up stream key; and to go live, the server is the sink on this computer.
  python3 - "$home/show.toml" "${STREAMS:-}" <<'PY'
import re, sys
s = open(sys.argv[1]).read()
if sys.argv[2] == "here":
    s = re.sub(r'(?m)^server = .*\n', "", s)
    s = re.sub(r"(?m)(^\[streaming\]\n)width = .*\nheight = .*\nfps = .*", r"\1width = 640\nheight = 360\nfps = 10", s)
    for service, port, key in [("youtube", 18935, "one"), ("twitch", 18936, "two")]:
        s = s.replace(f'service = "{service}"\n', f'service = "{service}"\nserver = "rtmp://127.0.0.1:{port}/live"\nkey = "{key}"\n')
else:
    s = re.sub(r'(?m)^service = .*$', r'\g<0>\nkey = "made-up-key"', s)
open(sys.argv[1], "w").write(s)
PY
  printf '[remote]\nenabled = true\nport = 18790\npin = "%s"\n' "$PIN" > "$home/this-computer.toml"
  Xvfb ":$SCREEN_NO" -screen 0 $((w * 2 + 80))x$((h * 2 + 160))x24 -noreset -nolisten tcp >/dev/null 2>&1 &
  RUNNING+=($!)
  export DISPLAY=":$SCREEN_NO"
  for _ in $(seq 100); do xdotool getdisplaygeometry >/dev/null 2>&1 && break; sleep 0.2; done
  # (The pointer out of the way, so nothing lights up under it.)
  xdotool mousemove $((w * 2 + 79)) $((h * 2 + 159))
  # (The guest's browser goes first: it's the one that shows when it's slow.)
  (cd "$home" && exec env HOME="$home" XDG_CONFIG_HOME="$home/.config" XDG_DATA_HOME="$home/.local" XDG_CACHE_HOME="$WORK/cache" \
    WINIT_X11_SCALE_FACTOR=2 CUTAWAY_UI_TEST_STUDIO="$WORK/sources" CUTAWAY_UI_TEST_WINDOW="${w}x$h" \
    nice -n 5 "$BIN" --config "$home/show.toml" --ui-test) > "$WORK/app.log" 2>&1 &
  RUNNING+=($!)
  until_state "the app to start" 'len(s["scenes"]) > 0' 120
}

state() { curl -s --noproxy 127.0.0.1 --max-time 5 "http://$REMOTE/api/state?pin=$PIN"; }
do_() { # run commands on the app, as a phone would
  local c
  for c in "$@"; do
    curl -s --noproxy 127.0.0.1 --max-time 30 -G "http://$REMOTE/api/action" --data-urlencode "do=$c" --data "pin=$PIN" >/dev/null || say "\"$c\" got no answer"
    sleep 0.5
  done
}
until_state() { # until_state <what for> <python about the state, s> <seconds>
  local end=$((SECONDS + $3))
  until state | python3 -c "import json, sys; s = json.load(sys.stdin); sys.exit(not ($2))" 2>/dev/null; do
    [ $SECONDS -lt $end ] || { say "gave up waiting for $1"; exit 1; }
    sleep 0.5
  done
}

guest() {
  node "$HERE/guest.mjs" "$GUEST" "$WORK/guest.y4m" "$WORK/sounds/guest.wav" > "$WORK/guest.log" 2>&1 &
  RUNNING+=($!)
  until_state "the guest to join" 'any(g["connected"] for g in s["guests"]) and not any(x["offline"] for x in s["sources"])' 90
}

sink() { # somewhere to go live to
  mkdir -p "$WORK/sink" && cp "$HERE/sink.toml" "$WORK/sink/"
  (cd "$WORK/sink" && exec env HOME="$WORK/sink" XDG_CONFIG_HOME="$WORK/sink/.config" XDG_DATA_HOME="$WORK/sink/.local" nice -n 5 "$BIN" --config "$WORK/sink/sink.toml" --headless --no-record --seconds 900) > "$WORK/sink.log" 2>&1 &
  RUNNING+=($!)
}

# Everything runs: every source has a picture and every stream is up.
FINE='not s["problems"] and not any(x["offline"] for x in s["sources"]) and s["stream"]["state"] in ("off", "live")'

# Where the status light is, on the display, if it's amber.
amber() {
  python3 - "$WORK/shot.png" <<'PY'
import sys
from PIL import Image
im = Image.open(sys.argv[1]).convert("RGB")
w, h = im.size
for x in range(w * 3 // 10, w * 6 // 10, 2):
    if all((lambda p: p[0] > 120 and 50 < p[1] < 190 and p[2] < 70 and p[0] - p[2] > 80)(im.getpixel((x + dx, y))) for y in (50, 52, 54) for dx in (0, 4, 8)):
        print(x + 44, 52 + 60)
        sys.exit()
sys.exit(1)
PY
}

# snap <file> <width> [scale] [size of its middle, in pixels]: a picture of the
# window, once everything has run well for a moment. On a busy computer a camera
# can miss a beat, so it's only kept if all is still well after it.
snap() {
  local win try light=
  win=$(xdotool search --name '^Cutaway' | tail -1)
  sleep "${SETTLE:-12}" # (messages go, meters settle, the close-up reaches its shot)
  for try in 1 2 3 4 5 6 7 8; do
    until_state "everything to run" "$FINE" 180
    if [ -n "${CUTAWAY_UI_TEST_LOG:-}" ]; then
      # Close the status light's panel: seeing the log there turns the light green.
      xdotool mousemove $((445 * 2 + 40)) $((14 * 2 + 60)) click 1
      sleep 1
      xdotool mousemove $(($2 * 2 + 79)) 0
    fi
    sleep 1.5
    import -window "$win" "$WORK/shot.png"
    if state | python3 -c "import json, sys; s = json.load(sys.stdin); sys.exit(not ($FINE))" 2>/dev/null \
      && [ "$(tail -n 1 "$WORK/guest.log" 2>/dev/null)" != "weak connection" ] \
      && { [ -z "${CUTAWAY_UI_TEST_LOG:-}" ] || ! light=$(amber); }; then break; fi
    [ $try != 8 ] || say "$1: something was amiss each time, so look at it closely"
    if [ -n "${light:-}" ]; then # (open it again)
      # shellcheck disable=SC2086
      xdotool mousemove $light click 1
      light=
    fi
    sleep 3
  done
  convert "$WORK/shot.png" ${3:+-resize "$3"} ${4:+-gravity center -crop "$4+0+0" +repage} "$WORK/$1"
  keep "$1"
}

# Fewer colours make the file a third of the size, and it looks the same.
keep() {
  python3 - "$WORK/$1" "$OUT/$1" <<'PY'
import sys
from PIL import Image
im = Image.open(sys.argv[1]).convert("RGB")
im.quantize(256, dither=Image.Dither.NONE).save(sys.argv[2], optimize=True)
PY
  say "$OUT/$1 ($(($(stat -c %s "$OUT/$1") / 1024)) KB)"
}

want() { [[ $WANTED == *" $1 "* ]]; }

# On air: Ada and the guest, named. Next: the slides with Ada in the corner.
on_air() {
  export CUTAWAY_UI_TEST_TAKE="Slides + Ada" CUTAWAY_UI_TEST_LOG=1
  STREAMS=here
  sink
  app demo-show.toml "$1" "$2" "$3"
  guest
  until_state "the recording" 's["recording"]' 60
  do_ rundown:start "rundown:Gardens" live:on
  until_state "the stream" 's["live"]' 60
  do_ "scene:Ada + guest" "preview:Slides + Ada"
  until_state "the scenes" 's["program"] == "Ada + guest" and s["preview"] == "Slides + Ada"' 30
  do_ graphic:Clock:on graphic:Ticker:on graphic:Names:on
}

if want show || want phone || want keys; then
  on_air dark 1480 920
  ! want show || snap screenshot.png 1480
  ! want phone || { node "$HERE/phone.mjs" "$REMOTE" "$PIN" "$WORK/remote.png" && keep remote.png; }
  ! want keys || { node "$HERE/keys.mjs" "$REMOTE" "$PIN" "$WORK/streamdeck.png" && keep streamdeck.png; }
  stop
fi

for look in light charcoal; do
  want $look || continue
  on_air $look 1480 920
  snap look-$look.png 1480 50%
  stop
done

unset CUTAWAY_UI_TEST_TAKE CUTAWAY_UI_TEST_LOG
STREAMS=

if want streaming; then
  export CUTAWAY_UI_TEST_LOG=1
  CUTAWAY_UI_TEST_AREA=record/streaming/where FPS=25 app demo-show.toml dark 1280 620
  guest
  snap settings-streaming.png 1280
  unset CUTAWAY_UI_TEST_LOG
  stop
fi

if want check; then
  STREAMS=here
  sink
  CHECK=true app demo-show.toml dark 1280 1040
  guest
  # The check that recording asked for came before the guest did. Start that,
  # then another for going live, with one thing to put right.
  # (Asked again until it has started: on a busy computer the check may not
  # be open yet the first time.)
  for _ in $(seq 20); do
    do_ precheck:start
    state | python3 -c 'import json, sys; sys.exit(not json.load(sys.stdin)["recording"])' 2>/dev/null && break
    sleep 3
  done
  until_state "the recording" 's["recording"]' 10
  do_ pad:Opening mute:Tomasz live:on
  until_state "the check" 's["precheck"]' 60
  snap precheck.png 1280 100% 1300x1640
  stop
  STREAMS=
fi

if want cutout; then
  export CUTAWAY_UI_TEST_TAKE="Ada over the slides" CUTAWAY_UI_TEST_LOG=1
  app demo-cutout.toml dark 1480 920
  snap framing.png 1480
  stop
fi
