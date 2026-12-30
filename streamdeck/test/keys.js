// Tests of what the plugin's keys send, without Cutaway or the Stream Deck:
// this stands in for both (each is a local WebSocket server the plugin
// connects to).
//
//   node test/keys.js
//
// Guest keys keep to their guest, and keys that need a hold run inside a
// Multi Action.

"use strict";

const net = require("net");
const crypto = require("crypto");
const path = require("path");
const { spawn } = require("child_process");

/** A WebSocket server for one client: `onMessage(object, send)`. */
function server(onMessage, onOpen = () => {}) {
  const srv = net.createServer((sock) => {
    let buf = Buffer.alloc(0);
    let open = false;
    const send = (obj) => {
      const data = Buffer.from(JSON.stringify(obj));
      const head = data.length < 126 ? Buffer.from([0x81, data.length]) : Buffer.from([0x81, 126, data.length >> 8, data.length & 255]);
      sock.write(Buffer.concat([head, data]));
    };
    sock.on("error", () => {});
    sock.on("data", (d) => {
      buf = Buffer.concat([buf, d]);
      if (!open) {
        const end = buf.indexOf("\r\n\r\n");
        if (end < 0) return;
        const key = buf.subarray(0, end).toString().match(/Sec-WebSocket-Key: (\S+)/i);
        buf = buf.subarray(end + 4);
        if (!key) return sock.end("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        const accept = crypto.createHash("sha1").update(key[1] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
        sock.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
        open = true;
        onOpen(send);
      }
      while (buf.length >= 6) {
        const small = buf[1] & 0x7f;
        const [at, len] = small === 126 ? [4, buf.readUInt16BE(2)] : [2, small];
        if (buf.length < at + 4 + len) return;
        const mask = buf.subarray(at, at + 4);
        const payload = Buffer.from(buf.subarray(at + 4, at + 4 + len)).map((b, i) => b ^ mask[i & 3]);
        const text = (buf[0] & 0x0f) === 1;
        buf = buf.subarray(at + 4 + len);
        if (text) onMessage(JSON.parse(payload.toString()), send);
      }
    });
  });
  return new Promise((resolve) => srv.listen(0, "127.0.0.1", () => resolve(srv)));
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(what, test, ms = 10000) {
  const end = Date.now() + ms;
  for (;;) {
    const v = test();
    if (v) return v;
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await sleep(20);
  }
}
let failures = 0;
function same(got, want, what) {
  const ok = JSON.stringify(got) === JSON.stringify(want);
  console.log(`${ok ? "ok  " : "FAIL"}  ${what}${ok ? "" : `: ${JSON.stringify(got)}, not ${JSON.stringify(want)}`}`);
  if (!ok) failures++;
}

const spot = (name, source, kind = "guest", id = `mark-${name}`) => ({ name, source, kind, id, guest_name: "", connected: true, connecting: false });
const source = (name) => ({ name, tally: "off", offline: false });

(async () => {
  let sd, cut;
  const received = [];
  let ran = [];
  const state = {
    show_name: "Friday",
    recording: true,
    live: true,
    black: false,
    talkback: false,
    talkback_available: true,
    scenes: [],
    graphics: [],
    players: [],
    sources: ["Wide", "Guest 1", "Guest 2"].map(source),
    inputs: [{ name: "Mic", on: true, gain_db: 0, level: -60 }],
    pads: [{ name: "Applause", color: "#3b6fd8", playing: false, progress: 0, remaining: 0 }],
    guests: [spot("Guest 1", 2), spot("Guest 2", 3)],
  };
  const show = (change) => {
    Object.assign(state, change);
    cut({ type: "state", state });
  };
  const deck = await server((m) => received.push(m), (send) => (sd = send));
  const cutaway = await server(
    (m, send) => {
      if (m.get) return send({ type: "state", state });
      ran.push(m.do);
      send({ type: "reply", id: m.id, command: m.do, ok: true, message: "" });
    },
    (send) => (cut = send)
  );
  const plugin = spawn(process.execPath, [path.join(__dirname, "..", "app.cutaway.streamdeck.sdPlugin", "bin", "plugin.js"), "-port", String(deck.address().port), "-pluginUUID", "PLUGIN", "-registerEvent", "registerPlugin", "-info", "{}"], { stdio: "inherit" });
  const last = (event, context) => [...received].reverse().find((m) => m.event === event && (!context || m.context === context));
  const settings = {};
  const appear = (context, action, set, isInMultiAction = false) => {
    settings[context] = [action, set];
    sd({ event: "willAppear", action: `app.cutaway.streamdeck.${action}`, context, payload: { settings: set, controller: "Keypad", isInMultiAction } });
  };
  /** What pressing (and letting go of) a key runs. `multi`: as a step of a Multi Action. */
  const press = async (context, multi = false) => {
    const [action] = settings[context];
    ran = [];
    for (const event of ["keyDown", "keyUp"]) sd({ event, action: `app.cutaway.streamdeck.${action}`, context, payload: { settings: {}, isInMultiAction: multi } });
    // (A Marker key's command comes back after everything the key sent.)
    sd({ event: "keyDown", action: "app.cutaway.streamdeck.marker", context: "end", payload: { settings: {} } });
    await until("the key's commands", () => ran.includes("marker"));
    return ran.filter((c) => c !== "marker");
  };
  const picture = (context) => {
    const m = last("setImage", context);
    return m ? decodeURIComponent(m.payload.image) : "";
  };
  try {
    await until("the plugin", () => last("getGlobalSettings"));
    sd({ event: "didReceiveGlobalSettings", payload: { settings: { address: `127.0.0.1:${cutaway.address().port}`, pin: "1", thumbnails: "off" } } });
    await until("the connection", () => cut);
    appear("end", "marker", {});
    await until("the show", () => picture("end").includes("Marker"));

    // ---- Guest keys keep to their guest ----
    // One from an older plugin knows only "the second in the list".
    appear("old", "guest", { guest: "2", press: "source" });
    appear("new", "guest", { guestId: "mark-Guest 2", guestName: "Guest 2" });
    same(await press("old"), ["source:#3"], "an old Guest key works as it did");
    const kept = await until("the old key to remember its guest", () => last("setSettings", "old"));
    same([kept.payload.guestId, kept.payload.guest, kept.payload.press], ["mark-Guest 2", "2", "source"], "and remembers who it's for, with its other settings");
    // Guest 1 shares their screen and a phone joins: both sort before Guest 2.
    show({ sources: ["Wide", "Guest 1", "Guest 2", "Guest 1's screen", "A phone"].map(source), guests: [spot("A phone", 5, "phone"), spot("Guest 1", 2), spot("Guest 1's screen", 4, "screen"), spot("Guest 2", 3)] });
    await until("the new list", () => picture("old").includes("Guest 2"));
    same(await press("old"), ["source:#3"], "a screen and a phone added: the old key stays with its guest");
    same(await press("new"), ["source:#3"], "and so does a new one");
    appear("fresh", "guest", {});
    same(await press("fresh"), ["source:#2"], "a key just made is for the first guest, not a phone");
    // The settings panel offers guests only.
    sd({ event: "propertyInspectorDidAppear", action: "app.cutaway.streamdeck.guest", context: "new" });
    const lists = (await until("the lists", () => last("sendToPropertyInspector", "new"))).payload;
    same([lists.guests.map((g) => g.name), lists.guest.name], [["Guest 1", "Guest 2"], "Guest 2"], "the settings panel lists the guests, not screens and phones");
    // Renamed, and another guest before them.
    show({ guests: [spot("Aaron", 1), spot("Guest 1", 2), spot("Maya", 3, "guest", "mark-Guest 2")] });
    await until("the new name", () => picture("new").includes("Maya"));
    same([await press("old"), await press("new")], [["source:#3"], ["source:#3"]], "renamed: both still show them");
    // Gone: the key does nothing rather than show somebody else.
    show({ guests: [spot("Aaron", 1), spot("Guest 1", 2)] });
    await until("the empty key", () => picture("new").includes("no guest spot"));
    received.length = 0;
    same([await press("old"), await press("new")], [[], []], "their spot removed: nobody else goes on air");
    same(!!last("showAlert", "old"), true, "and the key says so");
    // Another show, whose spots have other marks: by name, and an old key by its place.
    show({ show_name: "Sunday", guests: [spot("Guest 1", 2, "guest", "x1"), spot("Guest 2", 1, "guest", "x2")] });
    await until("the other show", () => picture("new").includes("Guest 2"));
    same([await press("old"), await press("new")], [["source:#1"], ["source:#1"]], "another show: the guest with that name");
    show({ guests: [spot("Host", 2, "guest", "x1"), spot("Panel", 1, "guest", "x2")] });
    await until("no such name", () => picture("new").includes("no guest spot"));
    same([await press("old"), await press("new")], [["source:#1"], []], "no such name there: an old key goes by its place, a new one waits");

    // ---- keys that need a hold, in a Multi Action ----
    appear("rec", "record", {}, true);
    appear("live", "live", {}, true);
    appear("ftb", "ftb", {}, true);
    appear("mic", "audio", { input: "Mic" }, true);
    appear("talk", "talkback", {}, true);
    appear("pad", "pad", { pad: "1" }, true);
    for (const [k, does] of [["rec", "record:off"], ["live", "live:off"], ["ftb", "ftb:on"], ["mic", "audio:Mic:off"]]) {
      same(await press(k, true), [does], `${does} runs in a Multi Action`);
      same(await press(k), [], `and still takes a hold as a key of its own`);
    }
    same(await press("talk", true), ["talkback:on"], "talkback goes on in a Multi Action, and stays on");
    show({ talkback: true });
    await until("talking", () => picture("talk").includes("talking"));
    same(await press("talk", true), ["talkback:off"], "and off the next time");
    same(await press("talk"), ["talkback:on", "talkback:off"], "as a key of its own it's on while held");
    same(await press("pad", true), ["pad:#1:press"], "a pad plays to the end in a Multi Action");
    same(await press("pad"), ["pad:#1:press", "pad:#1:release"], "as a key of its own it's let go");
  } catch (e) {
    console.log(`FAIL  ${e.message}`);
    failures++;
  } finally {
    plugin.kill();
    deck.close();
    cutaway.close();
  }
  console.log(failures ? `${failures} failed` : "all passed");
  process.exit(failures ? 1 : 0);
})();
