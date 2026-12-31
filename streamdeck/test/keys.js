// Tests of what the plugin's keys send, without Cutaway or the Stream Deck:
// this stands in for both (each is a local WebSocket server the plugin
// connects to).
//
//   node test/keys.js
//
// Guest keys keep to their guest (once one is picked). A step of a Multi
// Action does what was chosen for it, however often it's pressed, and one
// from an older plugin what it always did, until it's given a choice.

"use strict";

const net = require("net");
const crypto = require("crypto");
const fs = require("fs");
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

/** The settings panel for a key, in a stand-in for a browser, given the plugin's `lists`. */
function inspector(action, set, lists) {
  const html = fs.readFileSync(path.join(__dirname, "..", "app.cutaway.streamdeck.sdPlugin", "ui", "inspector.html"), "utf8");
  const sent = [];
  const make = (tagName, data = {}) => {
    const el = { tagName, dataset: data, options: [], value: "", heard: {}, hidden: false };
    el.appendChild = (o) => el.options.push(o);
    el.addEventListener = (event, f) => (el.heard[event] = f);
    el.closest = () => ({ hidden: false });
    Object.defineProperty(el, "innerHTML", { set: () => (el.options.length = 0) });
    return el;
  };
  const sel = make("SELECT", { setting: "guest", list: "guests" });
  const button = make("SELECT", { setting: "button" });
  const others = {};
  const document = {
    getElementById: (id) => (others[id] = others[id] || make("DIV")),
    createElement: make,
    querySelectorAll: (q) => (/data-setting/.test(q) ? [sel, button] : /data-list/.test(q) ? [sel] : []),
  };
  const window = {};
  class WebSocket {
    constructor() {
      this.readyState = 1;
      window.ws = this;
    }
    send(text) {
      sent.push(JSON.parse(text));
    }
  }
  new Function("document", "window", "WebSocket", html.split("<script>")[1].split("</script>")[0])(document, window, WebSocket);
  window.connectElgatoStreamDeckSocket(1, "PI", "registerPropertyInspector", "{}", JSON.stringify({ action: `app.cutaway.streamdeck.${action}`, payload: { settings: set } }));
  window.ws.onopen();
  window.ws.onmessage({ data: JSON.stringify({ event: "sendToPropertyInspector", payload: lists }) });
  const offers = () => sel.options.map((o) => o.textContent);
  const { "old-step": oldStep, multi } = others;
  return {
    offers,
    /** The choice an old step of a Multi Action has here: its words, or nothing when it isn't there. */
    choices: () => (oldStep.hidden ? null : multi.options.map((o) => o.textContent)),
    choice: () => (multi.options.find((o) => o.value === multi.value) || {}).textContent,
    choose(words) {
      const { value } = multi.options.find((o) => o.textContent === words);
      multi.value = value;
      multi.heard.change({ target: multi });
      return sent.filter((m) => m.event === "setSettings").pop().payload;
    },
    /** Choose another of the key's buttons (Media Player, Timer…). */
    pickButton(value) {
      button.value = value;
      button.heard.change();
    },
    hints: () => [others["in-multi"].hidden, others["only-starts"].hidden],
    shown: () => (sel.options.find((o) => o.value === sel.value) || {}).textContent,
    /** Choose one by its words: what's saved for the key. */
    pick(words) {
      sel.value = sel.options.find((o) => o.textContent === words).value;
      sel.heard.change();
      return sent.filter((m) => m.event === "setSettings").pop().payload;
    },
  };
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
    clocks: [{ name: "Back in", timer: true, running: false, over: false, text: "5:00" }],
    prompter: { playing: false, words_per_minute: 140 },
    comments: { showing: false, waiting: 2 },
    replaying: false,
    guests: [spot("Guest 1", 2), spot("Guest 2", 3)],
  };
  const show = (change) => {
    Object.assign(state, change);
    cut({ type: "state", state });
  };
  // (Cutaway says something at least every 2 seconds.)
  setInterval(() => cut && cut({ type: "tick" }), 1000).unref();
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
  /** What pressing (and letting go of) a key runs. `more`: the rest of what the Stream Deck says. */
  const press = async (context, more = { isInMultiAction: false }) => {
    const [action] = settings[context];
    ran = [];
    for (const event of ["keyDown", "keyUp"]) sd({ event, action: `app.cutaway.streamdeck.${action}`, context, payload: { settings: {}, ...more } });
    // (This key's command comes back after everything the other sent.)
    sd({ event: "keyDown", action: "app.cutaway.streamdeck.command", context: "end", payload: { settings: {} } });
    await until("the key's commands", () => ran.includes("the end"));
    return ran.filter((c) => c !== "the end");
  };
  /** As a step of a Multi Action, set to the manifest's first or second state (or not said). */
  const step = (context, state) => press(context, { isInMultiAction: true, ...(state === undefined ? {} : { userDesiredState: state }) });
  /** The one command that runs (undefined: none; more than one is a fault). */
  const stepRuns = async (context, state) => {
    const got = await step(context, state);
    if (got.length > 1) throw new Error(`${context} ran ${got.join(", ")}`);
    return got[0];
  };
  const picture = (context) => {
    const m = last("setImage", context);
    return m ? decodeURIComponent(m.payload.image) : "";
  };
  try {
    await until("the plugin", () => last("getGlobalSettings"));
    sd({ event: "didReceiveGlobalSettings", payload: { settings: { address: `127.0.0.1:${cutaway.address().port}`, pin: "1", thumbnails: "off" } } });
    await until("the connection", () => cut);
    appear("end", "command", { command: "the end" });
    await until("the show", () => picture("end").includes("the end"));

    // ---- Guest keys ----
    // One from an older plugin has a place in the list ("2"), or nothing at
    // all when it was left at the first choice.
    appear("old", "guest", { guest: "2", press: "source" });
    appear("first", "guest", {});
    appear("new", "guest", { guestId: "mark-Guest 2", guestName: "Guest 2" });
    same([await press("old"), await press("first"), await press("new")], [["source:#3"], ["source:#2"], ["source:#3"]], "old Guest keys work as they did, and a new one goes to its guest");
    // Guest 1 shares their screen and a phone joins: both sort before Guest 2.
    show({ sources: ["Wide", "Guest 1", "Guest 2", "Guest 1's screen", "A phone"].map(source), guests: [spot("A phone", 5, "phone"), spot("Guest 1", 2), spot("Guest 1's screen", 4, "screen"), spot("Guest 2", 3)] });
    await until("the new list", () => picture("old").includes("Guest 1"));
    same(await press("new"), ["source:#3"], "a screen and a phone added: a new key stays with its guest");
    same(await press("first"), ["source:#2"], "one with nothing picked is for the first guest, not a phone");
    // The page with another old key opens only now, and the list stays as it is for a while.
    appear("page 2", "guest", { guest: "4" });
    await sleep(4500);
    same(["old", "first", "page 2"].map((k) => !!last("setSettings", k)), [false, false, false], "nobody is tied to an old key without being asked");
    show({ guests: [spot("Guest 1", 2), spot("Guest 2", 3)] });
    await until("the usual list", () => picture("old").includes("Guest 2"));
    same(await press("old"), ["source:#3"], "so when they've gone it's right again");
    // The settings panel offers guests only.
    show({ guests: [spot("A phone", 5, "phone"), spot("Guest 1", 2), spot("Guest 1's screen", 4, "screen"), spot("Guest 2", 3)] });
    await until("the phone", () => picture("old").includes("Guest 1"));
    const lists = async (context) => {
      received.length = 0;
      sd({ event: "propertyInspectorDidAppear", action: "app.cutaway.streamdeck.guest", context });
      return (await until("the lists", () => last("sendToPropertyInspector", context))).payload;
    };
    const l = await lists("new");
    same([l.guests.map((g) => g.name), l.guest.name], [["Guest 1", "Guest 2"], "Guest 2"], "the settings panel lists the guests, not screens and phones");
    // Renamed, and another guest before them.
    show({ guests: [spot("Aaron", 1), spot("Guest 1", 2), spot("Maya", 3, "guest", "mark-Guest 2")] });
    await until("the new name", () => picture("new").includes("Maya"));
    same([await press("old"), await press("new")], [["source:#2"], ["source:#3"]], "renamed: a new key still shows them, an old one whoever is second");
    // In the settings panel an old key says what it goes by, until a name is picked.
    const panel = inspector("guest", { guest: "2", press: "source" }, await lists("old"));
    same([panel.shown(), panel.offers()], ["Number 2 in the list (now Guest 1)", ["Number 2 in the list (now Guest 1)", "Aaron", "Guest 1", "Maya"]], "the settings panel says an old key goes by the list");
    same(inspector("guest", {}, await lists("first")).shown(), "The first guest (now Aaron)", "and one with nothing picked by the first guest");
    same(panel.pick("Maya"), { press: "source", guestId: "mark-Guest 2", guestName: "Maya" }, "picking a name makes it theirs");
    same(panel.offers(), ["Aaron", "Guest 1", "Maya"], "and it no longer goes by the list");
    // Gone: the key does nothing rather than show somebody else.
    show({ guests: [spot("Aaron", 1), spot("Guest 1", 2)] });
    await until("the empty key", () => picture("new").includes("no guest spot"));
    received.length = 0;
    same(await press("new"), [], "their spot removed: nobody else goes on air");
    same(!!last("showAlert", "new"), true, "and the key says so");
    // Another show, whose spots have other marks: by name. Old keys by their place, whoever is there.
    show({ show_name: "Sunday", guests: [spot("Guest 1", 2, "guest", "x1"), spot("Guest 2", 1, "guest", "x2")] });
    await until("the other show", () => picture("new").includes("Guest 2"));
    same(await press("new"), ["source:#1"], "another show: the guest with that name");
    show({ guests: [spot("Host", 2, "guest", "x1"), spot("Panel", 1, "guest", "x2")] });
    await until("no such name", () => picture("new").includes("no guest spot"));
    same([await press("old"), await press("first"), await press("new")], [["source:#1"], ["source:#2"], []], "no such name there: old keys still go by their place, a new one waits");

    // ---- a step of a Multi Action ----
    const ids = [...fs.readFileSync(path.join(__dirname, "..", "app.cutaway.streamdeck.sdPlugin", "ui", "inspector.html"), "utf8").matchAll(/ id="([^"]+)"/g)].map((m) => m[1]);
    same(ids.filter((id, i) => ids.indexOf(id) !== i), [], "nothing in the settings panel has another's id");
    // The states' names in the manifest are what the Stream Deck offers there.
    const manifest = JSON.parse(fs.readFileSync(path.join(__dirname, "..", "app.cutaway.streamdeck.sdPlugin", "manifest.json"), "utf8"));
    const named = (action) => manifest.Actions.find((a) => a.UUID === `app.cutaway.streamdeck.${action}`);
    const steps = {
      record: [{}, { "Start recording": "record:on", "Stop recording": "record:off" }],
      live: [{}, { "Go live": "live:on", "End stream": "live:off" }],
      ftb: [{}, { "Fade back up": "ftb:off", "Fade to black": "ftb:on" }],
      audio: [{ input: "Mic" }, { "Turn on": "audio:Mic:on", "Turn off": "audio:Mic:off" }],
      talkback: [{}, { "Turn on": "talkback:on", "Turn off": "talkback:off" }],
      graphic: [{ graphic: "2" }, { Show: "graphic:#2:on", Hide: "graphic:#2:off" }],
      preview: [{}, { "Preview on": "preview:on", "Preview off": "preview:off" }],
      auto: [{}, { "Turn on": "auto:on", "Turn off": "auto:off" }],
      captions: [{}, { "Turn on": "captions:on", "Turn off": "captions:off" }],
      vcam: [{}, { "Turn on": "vcam:on", "Turn off": "vcam:off" }],
    };
    for (const [action, [set]] of Object.entries(steps)) appear(`step ${action}`, `${action}.v2`, set, true);
    same(
      manifest.Actions.filter((a) => a.States.length > 1).map((a) => [a.UUID.slice("app.cutaway.streamdeck.".length), a.States.length, a.States.every((x) => x.Image), a.DisableAutomaticStates]).sort(),
      Object.keys(steps).map((k) => [`${k}.v2`, 2, true, true]).sort(),
      "the on/off keys have two states each, which only Cutaway changes"
    );
    for (const on of [true, false]) {
      show({ recording: on, live: on, black: on, talkback: on, auto: on, captions: on, vcam: on, preview_mode: on, inputs: [{ name: "Mic", on, gain_db: 0, level: -60 }], graphics: [{ name: "Logo", on }, { name: "Title", on }] });
      await until("the show to change", () => picture("step ftb").includes(on ? "BLACK" : "FTB"));
      for (const [action, [, does]] of Object.entries(steps)) {
        const got = {};
        for (const [i, state] of named(`${action}.v2`).States.entries()) got[state.Name] = await stepRuns(`step ${action}`, i);
        same(got, does, `${action} in a Multi Action, with everything ${on ? "on" : "off"} already`);
        for (const m of received) if (m.event === "showAlert") m.event = "seen";
        same([await stepRuns(`step ${action}`), !!last("showAlert", `step ${action}`)], [undefined, true], `${action}: not told which, it does nothing and says so`);
      }
    }
    // "End of show", pressed twice.
    const endOfShow = async () => [await stepRuns("step ftb", 1), await stepRuns("step record", 1), await stepRuns("step live", 1)];
    show({ recording: true, live: true, black: false });
    await until("the show on", () => picture("step ftb").includes("FTB"));
    same(await endOfShow(), ["ftb:on", "record:off", "live:off"], "End of show ends it");
    show({ recording: false, live: false, black: true });
    await until("the show over", () => picture("step ftb").includes("BLACK"));
    same(await endOfShow(), ["ftb:on", "record:off", "live:off"], "and pressed again it's still over");

    // Keys that start and stop only start there. Their other buttons do what they say.
    show({ recording: true, live: true, black: false, talkback: false, inputs: [{ name: "Mic", on: true, gain_db: 0, level: -60 }] });
    await until("the show on again", () => picture("step ftb").includes("FTB"));
    appear("pad", "pad.v2", { pad: "1" });
    appear("player", "media.v2", { player: "1" });
    appear("player next", "media.v2", { player: "1", button: "next" });
    appear("timer", "timer.v2", { clock: "1", button: "toggle" });
    appear("timer stop", "timer.v2", { clock: "1", button: "stop" });
    appear("prompter", "prompter.v2", {});
    appear("comment", "comment.v2", {});
    appear("replay", "replay.v2", {});
    for (const [k, does] of Object.entries({ pad: "pad:#1:play", player: "media:#1:play", "player next": "media:#1:next", timer: "timer:Back in:start", "timer stop": "timer:Back in:stop", prompter: "prompter:play", comment: "comment:next", replay: "replay" })) {
      same(await step(k), [does], `${does} in a Multi Action`);
    }
    show({ replaying: true });
    await until("a replay", () => picture("replay").includes("press to stop"));
    same([await step("replay"), await press("replay")], [[], ["replay:stop"]], "a replay is stopped by its own key, not by a Multi Action");

    // ---- a step from an older plugin ----
    // Each such key is in the manifest twice: as it was, hidden, and as a new one.
    const uuids = manifest.Actions.map((a) => a.UUID.slice("app.cutaway.streamdeck.".length));
    const twice = uuids.filter((u) => u.endsWith(".v2")).map((u) => u.slice(0, -3));
    same(twice.sort(), [...Object.keys(steps), "pad", "media", "timer", "prompter", "comment", "replay"].sort(), "every key that switches over has a new one");
    same(twice.map((k) => [named(k).VisibleInActionsList, named(k).States.length, named(k).Name === named(`${k}.v2`).Name]), twice.map(() => [false, 1, true]), "the old ones are there still, but not in the list");
    same(uuids.filter((u) => !u.endsWith(".v2") && !twice.includes(u)).every((u) => named(u).VisibleInActionsList === undefined), true, "and all the others are in it");
    // What each did in 0.9.14: with everything off, with everything on, and
    // with the show on. (Checked against that version's own plugin.)
    const olds = {
      record: [{}, ["record:on"], [], []],
      "record, no hold": [{ holdToStop: false }, ["record:on"], ["record:off"], ["record:off"]],
      live: [{}, [], [], []],
      "live, no hold": [{ holdToStart: false, holdToEnd: false }, ["live:on"], ["live:off"], ["live:off"]],
      ftb: [{}, [], ["ftb:off"], []],
      audio: [{ input: "Mic" }, ["audio:Mic:on"], [], []],
      talkback: [{}, ["talkback:on", "talkback:off"], ["talkback:on", "talkback:off"], ["talkback:on", "talkback:off"]],
      "talkback, press on, press off": [{ mode: "toggle" }, ["talkback"], ["talkback"], ["talkback"]],
      graphic: [{ graphic: "2" }, ["graphic:#2"], ["graphic:#2"], ["graphic:#2"]],
      preview: [{}, ["preview:on"], ["preview:off"], ["preview:on"]],
      auto: [{}, ["auto"], ["auto"], ["auto"]],
      captions: [{}, ["captions"], ["captions"], ["captions"]],
      vcam: [{}, ["vcam"], ["vcam"], ["vcam"]],
      pad: [{ pad: "1" }, ["pad:#1:press", "pad:#1:release"], ["pad:#1:press", "pad:#1:release"], ["pad:#1:press", "pad:#1:release"]],
      media: [{ player: "1" }, ["media:#1:toggle"], ["media:#1:toggle"], ["media:#1:toggle"]],
      timer: [{ clock: "1", button: "toggle" }, ["timer:Back in:toggle"], ["timer:Back in:toggle"], ["timer:Back in:toggle"]],
      prompter: [{}, ["prompter:toggle"], ["prompter:toggle"], ["prompter:toggle"]],
      comment: [{}, ["comment:toggle"], ["comment:toggle"], ["comment:toggle"]],
      replay: [{}, [], ["replay:stop"], ["replay"]],
    };
    for (const [k, [set]] of Object.entries(olds)) appear(`old ${k}`, k.split(",")[0], set, true);
    const everything = (on) => ({ recording: on, live: on, black: on, talkback: on, auto: on, captions: on, vcam: on, preview_mode: on, replaying: on, inputs: [{ name: "Mic", on, gain_db: 0, level: -60 }] });
    const three = [["everything off", everything(false)], ["everything on", everything(true)], ["the show on", { ...everything(false), recording: true, live: true, inputs: [{ name: "Mic", on: true, gain_db: 0, level: -60 }] }]];
    const change = async (to) => {
      show({ ...to, prompter: { playing: false, words_per_minute: (state.prompter.words_per_minute % 300) + 1 } });
      await until("the show to change", () => picture("old prompter").includes(`>${state.prompter.words_per_minute} wpm`));
    };
    for (const [i, [when, is]] of three.entries()) {
      await change(is);
      const got = {}, want = {};
      for (const [k, [, ...does]] of Object.entries(olds)) {
        want[k] = does[i];
        // (Whatever the Stream Deck app says was chosen: it isn't so.)
        got[k] = [await step(`old ${k}`), await step(`old ${k}`, 0), await step(`old ${k}`, 1)];
      }
      same(got, Object.fromEntries(Object.entries(want).map(([k, w]) => [k, [w, w, w]])), `old steps do what they did in 0.9.14, with ${when}`);
    }
    // Given a choice in their settings, they do that, every time.
    const choices = async (k) => inspector(k.split(",")[0], olds[k][0], await lists(`old ${k}`));
    for (const [k, [set]] of Object.entries(olds)) {
      const kind = k.split(",")[0];
      const names = steps[kind] ? Object.keys(steps[kind][1]) : [{ timer: "Start", prompter: "Roll", comment: "Show the next" }[kind] || "Play"];
      const panel = await choices(k);
      same([panel.choices(), panel.choice(), panel.hints()], [["Works as it did before", ...names], "Works as it did before", [true, true]], `the settings panel offers an old ${k} step its choice`);
      const wants = steps[kind] ? Object.values(steps[kind][1]) : [{ pad: "pad:#1:play", media: "media:#1:play", timer: "timer:Back in:start", prompter: "prompter:play", comment: "comment:next", replay: "replay" }[kind]];
      const got = [];
      for (const name of names) {
        const saved = panel.choose(name);
        sd({ event: "didReceiveSettings", action: `app.cutaway.streamdeck.${kind}`, context: `old ${k}`, payload: { settings: saved, isInMultiAction: true } });
        for (const [, is] of kind === "replay" ? three.slice(2) : three) {
          await change(is);
          got.push(await step(`old ${k}`, 0));
        }
      }
      same(got, wants.flatMap((w) => (kind === "replay" ? [[w]] : [[w], [w], [w]])), `and an old ${k} step then does that every time`);
      const back = panel.choose("Works as it did before");
      sd({ event: "didReceiveSettings", action: `app.cutaway.streamdeck.${kind}`, context: `old ${k}`, payload: { settings: back, isInMultiAction: true } });
      same([Object.entries(set).every(([a, b]) => back[a] === b), await step(`old ${k}`)], [true, olds[k][3]], `or goes back to what it did`);
    }
    // A key that only starts there has no such choice once it's another button.
    const player = await choices("media");
    player.pickButton("next");
    same(player.choices(), null, "nothing to choose for a button that does one thing");
    // Nor has a key of its own, or a new step (the Stream Deck app has it).
    appear("own old key", "record", {});
    same([inspector("record", {}, await lists("own old key")).choices(), inspector("record.v2", {}, await lists("step record")).choices(), inspector("record.v2", {}, await lists("step record")).hints(), inspector("pad.v2", {}, await lists("pad")).hints()], [null, null, [false, true], [true, false]], "only an old step has the choice in its settings");

    // ---- the same keys on their own ----
    await change(three[2][1]);
    for (const action of ["record", "live", "ftb", "audio"]) same([await press(`step ${action}`), await press(`old ${action}`)], [[], []], `${action} still takes a hold as a key of its own`);
    same(await press("step talkback"), ["talkback:on", "talkback:off"], "talkback is on while held");
    same(await press("pad"), ["pad:#1:press", "pad:#1:release"], "and a pad is let go");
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
