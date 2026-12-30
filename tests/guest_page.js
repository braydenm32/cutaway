// Tests of the guest and phone pages' own code, without a browser: this
// stands in for one (the page's elements, the camera, the connection), for
// the show, and for the clock, so hours pass in a moment.
//
//   node tests/guest_page.js
//
// (`cargo test` runs it too, where there's Node.)

"use strict";

const fs = require("fs");
const path = require("path");
const pages = process.env.PAGES || path.join(__dirname, "..", "src", "engine");
const { setImmediate: realImmediate, console } = globalThis;

/** A page opened in a pretend browser. `show` answers it; `opts.kept` is what this tab remembers. */
async function open(file, show, opts = {}) {
  const html = fs.readFileSync(path.join(pages, file), "utf8");
  const b = { now: 1e12, timers: [], posts: [], tracks: [], recorders: [], pcs: [], kept: opts.kept || {} };
  // ---- time
  const later = (f, ms, every) => { const t = { at: b.now + (ms || 0), f, every }; b.timers.push(t); return t; };
  const cancel = (t) => { b.timers = b.timers.filter((x) => x !== t); };
  const settle = async () => { for (let i = 0; i < 6; i++) await new Promise((r) => realImmediate(r)); };
  b.run = async (ms) => {
    const end = b.now + ms;
    for (await settle(); ; await settle()) {
      const t = b.timers.sort((x, y) => x.at - y.at)[0];
      if (!t || t.at > end) break;
      b.now = Math.max(b.now, t.at);
      if (t.every) t.at = b.now + t.every; else cancel(t);
      t.f();
    }
    b.now = Math.max(b.now, end);
  };
  // The computer is shut: time goes by and nothing runs.
  b.asleep = (ms) => { b.now += ms; };
  // ---- the page's elements
  const els = {};
  class El {
    constructor(tag) { Object.assign(this, { tag, hidden: false, textContent: "", className: "", style: {}, options: [], value: "", selectedIndex: -1, disabled: false }); }
    set innerHTML(_) { this.options = []; this.value = ""; }
    appendChild(e) { if (e.tag === "option") this.options.push(e); }
    setAttribute() {}
    get classList() { return { toggle() {}, add() {}, remove() {} }; }
  }
  for (const m of html.matchAll(/<(\w+)([^>]*?)\sid="(\w+)"([^>]*)>/g)) { els[m[3]] = new El(m[1]); els[m[3]].hidden = /\shidden/.test(m[2] + m[4]); els[m[3]].disabled = /\sdisabled/.test(m[2] + m[4]); }
  const heard = {};
  const on = (n, f) => (heard[n] = heard[n] || []).push(f);
  // ---- camera, microphone, recording
  class Track { constructor(kind) { this.kind = kind; this.readyState = "live"; this.enabled = true; b.tracks.push(this); } stop() { this.readyState = "ended"; } getSettings() { return { deviceId: this.kind, width: 1280, height: 720 }; } }
  class MediaStream { constructor(t = []) { this.t = t; } getTracks() { return this.t; } getVideoTracks() { return this.t.filter((t) => t.kind === "video"); } getAudioTracks() { return this.t.filter((t) => t.kind === "audio"); } }
  class MediaRecorder {
    static isTypeSupported() { return true; }
    constructor() { this.state = "inactive"; b.recorders.push(this); }
    start(ms) { this.state = "recording"; this.piece = () => this.ondataavailable({ data: { size: 1000 } }); this.timer = later(this.piece, ms, ms); }
    stop() { this.state = "inactive"; cancel(this.timer); later(() => { this.piece(); this.onstop(); }); }
  }
  // ---- the connection: up as soon as the show has answered
  class RTCPeerConnection {
    constructor() { this.connectionState = "new"; this.iceGatheringState = "complete"; this.senders = []; b.pcs.push(this); }
    addTransceiver(t) { const sender = { track: typeof t === "string" ? null : t, async replaceTrack(x) { this.track = x; }, getParameters: () => ({}), setParameters: async () => {} }; this.senders.push(sender); return { sender }; }
    getSenders() { return this.senders; }
    async createOffer() { return {}; }
    async setLocalDescription() { this.localDescription = { sdp: "offer" }; }
    async setRemoteDescription() { later(() => this.becomes("connected"), 50); }
    async getStats() { return new Map(b.stats || []); }
    close() { this.connectionState = "closed"; }
    becomes(s) { if (this.connectionState !== "closed") { this.connectionState = s; this.onconnectionstatechange && this.onconnectionstatechange(); } }
  }
  RTCPeerConnection.prototype.sends = function () { return this.connectionState === "connected"; };
  const caps = { getCapabilities: () => ({ codecs: [{ mimeType: "video/H264", sdpFmtpLine: "packetization-mode=1" }] }) };
  // ---- the show
  const fetch = (url, o = {}) => new Promise((resolve, reject) => {
    const what = url.split("?")[0].split("/")[3];
    const body = typeof o.body === "string" ? JSON.parse(o.body) : o.body;
    if (o.method === "POST") b.posts.push({ what, body, url, at: b.now });
    if (o.signal) o.signal.addEventListener("abort", () => reject(new Error("aborted")));
    const answer = () => {
      if (show.unreachable) return reject(new Error("can't be reached"));
      if (show.silent && show.silent(what)) return; // never answers
      const [status, j] = what === "info" ? [200, { show: "Test", slot: "Guest 1", returnVideo: true, backup: true, iceServers: [] }]
        : what === "offer" ? show.offer(body)
        : what === "backup" && show.backup ? [show.backup(new URL(url, "http://x").searchParams), {}]
        : what === "state" ? [200, { you: show.you, onAir: false, recording: show.recording, backup: true, take: "t1", elapsedMs: 60000, seen: String(b.now), waitedMs: 1000 }]
        : [200, { quality: "good" }];
      resolve({ ok: status === 200, status, json: async () => j, text: async () => "" });
    };
    later(answer, what === "state" ? 1000 : 100);
  });
  const window = { addEventListener: on, RTCPeerConnection, MediaRecorder, isSecureContext: !opts.http };
  const env = {
    window, fetch, RTCPeerConnection, MediaRecorder, MediaStream, RTCRtpSender: caps, RTCRtpReceiver: caps, addEventListener: on,
    location: { pathname: "/g/abc" }, HTMLMediaElement: function () {}, Blob, AbortController, URL,
    document: { getElementById: (x) => els[x] || (els[x] = new El("div")), createElement: (t) => new El(t), addEventListener: on, visibilityState: "visible", title: "" },
    navigator: {
      sendBeacon() {}, permissions: { query: async () => ({ state: "granted" }) },
      mediaDevices: opts.http ? undefined : { getUserMedia: async (c) => new MediaStream([c.video && new Track("video"), c.audio && new Track("audio")].filter(Boolean)), enumerateDevices: async () => [{ kind: "videoinput", deviceId: "video", label: "Cam" }, { kind: "audioinput", deviceId: "audio", label: "Mic" }], addEventListener: on },
    },
    localStorage: { getItem: () => null, setItem() {} },
    sessionStorage: { getItem: (k) => (k in b.kept ? b.kept[k] : null), setItem: (k, v) => { b.kept[k] = String(v); }, removeItem: (k) => { delete b.kept[k]; } },
    crypto: globalThis.crypto, innerWidth: 800, innerHeight: 400, requestAnimationFrame() {},
    performance: { now: () => b.now }, Date: class extends Date { static now() { return b.now; } },
    setTimeout: later, clearTimeout: cancel, setInterval: (f, ms) => later(f, ms, ms), clearInterval: cancel,
  };
  new Function(...Object.keys(env), html.split("<script>")[1].split("</script>")[0])(...Object.values(env));
  b.els = els;
  b.fire = (n, e = {}) => (heard[n] || []).forEach((f) => f(e));
  b.press = async (x) => { if (els[x].hidden || els[x].disabled) throw new Error(x + " can't be pressed"); els[x].onclick(); await b.run(0); };
  b.pc = () => b.pcs[b.pcs.length - 1];
  b.live = () => b.tracks.filter((t) => t.readyState === "live").length;
  b.count = (what) => b.posts.filter((p) => p.what === what).length;
  b.recording = () => b.recorders.some((r) => r.state === "recording");
  await b.run(1000);
  return b;
}

let conns = 0;
const aShow = () => ({ you: "on", recording: true, offer: () => [200, { sdp: "answer", conn: ++conns }] });
const is = (what, got, want = true) => { if (JSON.stringify(got) !== JSON.stringify(want)) throw new Error(`${what}: ${JSON.stringify(got)}, not ${JSON.stringify(want)}`); };

/** Nothing of theirs has gone out, or is being recorded, since `b.posts` was emptied. */
function nothingSent(b, when) {
  is(when + ": recorded", b.recording(), false);
  is(when + ": sent", b.posts.map((p) => p.what), []);
  is(when + ": connected", b.pcs.some((c) => c.sends()), false);
}

async function onTheShow(show) {
  const b = await open("guest.html", show);
  await b.press("join");
  await b.run(10000);
  is("on", [b.els.title.textContent, b.recording(), b.count("backup") > 0], ["You're on Test", true, true]);
  return b;
}

const tests = {
  async "nothing is recorded or sent before Join"() {
    const b = await open("guest.html", aShow());
    await b.run(60000);
    is("Join can be pressed", b.els.join.disabled, false);
    nothingSent(b, "waiting");
  },

  async "nor after Join again, until Join is pressed"() {
    for (const why of ["hungup", "taken"]) {
      const show = aShow(), b = await onTheShow(show);
      show.you = why;
      await b.run(5000);
      is("camera and microphone off", b.live(), 0);
      is("Join again is there", b.els.ended.hidden, false);
      b.posts = [];
      show.you = "on";
      await b.press("rejoin");
      await b.run(60000);
      nothingSent(b, "after " + why);
      await b.press("join");
      await b.run(10000);
      is("then they're on, and recorded", [b.count("offer"), b.recording()], [1, true]);
    }
  },

  async "nor when Join again is pressed while the old call was still getting back"() {
    // The show answers "hungup" while the page waits to hear how to reconnect.
    const show = aShow(), b = await onTheShow(show);
    let ask = true;
    show.silent = (what) => what === "info" && ask;
    b.pc().becomes("failed");
    await b.run(500);
    show.you = "hungup";
    await b.run(3000);
    is("off", b.els.ended.hidden, false);
    b.posts = [];
    ask = false;
    show.you = "on";
    await b.press("rejoin");
    await b.run(60000);
    nothingSent(b, "after the old try");
    // Turned away when it tried again, while its question was resting.
    const b2 = await onTheShow(show);
    show.offer = () => [409, { error: "", why: "hungup" }];
    b2.pc().becomes("failed");
    for (let i = 0; i < 40 && b2.els.ended.hidden; i++) await b2.run(100);
    await b2.run(400); // (the last piece of the recording that was going)
    show.offer = aShow().offer;
    b2.posts = [];
    await b2.press("rejoin");
    await b2.run(60000);
    nothingSent(b2, "after being turned away");
  },

  async "nor when the Back button brings the page back as it was"() {
    // Safari can keep a page they've left, and show it again as it stood.
    for (const minutes of [0, 3, 60]) {
      const show = aShow(), b = await onTheShow(show);
      b.fire("pagehide", { persisted: true });
      show.you = "gone"; // (the page said they'd left)
      b.asleep(minutes * 60000);
      b.pc().connectionState = "closed";
      b.fire("pageshow", { persisted: true });
      is("camera and microphone off", b.live(), 0);
      await b.run(500); // (the last piece of what was recorded while they were on)
      b.posts = [];
      await b.run(120000);
      nothingSent(b, minutes + " minutes later");
      is("it says so", [b.els.title.textContent, b.els.ended.hidden, b.els.rejoin.textContent], ["Thanks for joining!", false, "Join again"]);
      show.you = "on";
      await b.press("rejoin");
      await b.run(60000);
      nothingSent(b, "after Join again");
      await b.press("join");
      await b.run(10000);
      is("then they're on, and recorded", [b.count("offer"), b.recording()], [1, true]);
    }
    // One they hadn't joined from is as it was, and so is one that's opening.
    const b = await open("guest.html", aShow());
    b.fire("pageshow", { persisted: false });
    b.fire("pageshow", { persisted: true });
    is("not joined yet", [b.els.join.disabled, b.live(), b.els.ended.hidden], [false, 2, true]);
  },

  async "a page that can't get back stops after ten minutes"() {
    const show = aShow(), b = await onTheShow(show);
    show.unreachable = true;
    b.pc().becomes("failed");
    await b.run(9 * 60000);
    is("still trying", [b.els.badge.textContent, b.live()], ["Reconnecting…", 2]);
    await b.run(2 * 60000);
    is("stopped", [b.els.title.textContent, b.els.rejoin.textContent, b.els.ended.hidden, b.live()], ["The show can't be reached", "Join again", false, 0]);
    show.unreachable = false;
    await b.run(5000);
    is("joined by itself", b.count("offer"), 1);
    await b.press("rejoin");
    await b.run(1000);
    is("and can be joined again", b.els.join.disabled, false);
  },

  async "a computer shut for hours doesn't join when it's opened"() {
    for (const wakes of ["the connection still looks alive", "it's seen to have dropped"]) {
      const show = aShow(), b = await onTheShow(show);
      b.asleep(3 * 3600000);
      show.you = "gone";
      if (wakes !== "the connection still looks alive") b.pc().becomes("disconnected");
      b.posts = b.posts.filter((p) => p.what === "offer");
      await b.run(60000);
      is(wakes, [b.count("offer"), b.live(), b.els.ended.hidden], [1, 0, false]);
    }
    // For a few minutes, it does.
    const show = aShow(), b = await onTheShow(show);
    b.asleep(5 * 60000);
    show.you = "gone";
    const { offer } = show;
    show.offer = (o) => { show.you = "on"; return offer(o); };
    await b.run(10000);
    is("back", [b.count("offer"), b.els.title.textContent, b.els.badge.textContent], [2, "You're on Test", "ON THE SHOW"]);
  },

  async "someone who's on isn't cut off for the page's own trouble"() {
    // Their page can't ask anything for a while, but the call holds.
    const show = aShow(), b = await onTheShow(show);
    show.unreachable = true;
    await b.run(20 * 60000);
    show.unreachable = false;
    b.pc().becomes("failed");
    await b.run(5000);
    is("back", [b.count("offer"), b.els.badge.textContent], [2, "ON THE SHOW"]);
    // The page itself stood still, and the show says they're on.
    b.asleep(20 * 60000);
    await b.run(5000);
    is("still on", [b.count("offer"), b.els.badge.textContent], [2, "ON THE SHOW"]);
    b.pc().becomes("failed");
    await b.run(5000);
    is("and back after a drop then", [b.count("offer"), b.els.badge.textContent], [3, "ON THE SHOW"]);
  },

  async "with the camera off the show is told to use their name"() {
    const show = aShow(), b = await onTheShow(show);
    const voice = () => b.posts.filter((p) => p.what === "stats").pop().body.voice;
    is("camera on", voice(), false);
    await b.press("camoff");
    await b.run(100);
    is("camera off", voice(), true);
    b.pc().becomes("failed");
    await b.run(3000);
    is("still, when it reconnects", b.posts.filter((p) => p.what === "offer").pop().body.voice, true);
    await b.press("camoff");
    await b.run(100);
    is("on again", voice(), false);
  },

  async "a page says who it is when it says how it's doing"() {
    // (The show takes that only from the page that's on.)
    for (const [file, joins] of [["guest.html", true], ["phone.html", false]]) {
      const b = await open(file, aShow());
      if (joins) await b.press("join");
      await b.run(5000);
      const { page } = b.posts.find((p) => p.what === "offer").body;
      is(file, [/^[a-z0-9]{8}$/.test(page), [...new Set(b.posts.filter((p) => p.what === "stats").map((p) => new URL(p.url, "http://x").searchParams.get("page")))]], [true, [page]]);
    }
  },

  async "a backup recording is whole when the show was away for a moment"() {
    // Settings applied (or another show opened) as the last of it comes in:
    // their link isn't there for some seconds, then it is. The show takes
    // the pieces of a part in order, and nothing after one it missed.
    const show = aShow(), next = {}, had = [];
    let away = false;
    show.backup = (q) => {
      const part = q.get("part"), seq = Number(q.get("seq"));
      if (away) return 404;
      if (seq !== (next[part] || 0)) return 409;
      next[part] = seq + 1;
      had.push(seq);
      return 200;
    };
    const b = await onTheShow(show);
    away = true;
    show.recording = false;
    await b.run(20000);
    is("still sending", /^Sending your backup recording/.test(b.els.bkstat.textContent), true);
    away = false;
    await b.run(5000);
    const pieces = new Set(b.posts.filter((p) => p.what === "backup").map((p) => p.url));
    is("all of it, and it says so", [had.length, b.els.bkstat.textContent], [pieces.size, "✓ Your backup recording is with the show."]);
    // The recording has gone for good (Cutaway was started again): it says
    // that some of it is missing, and doesn't go on asking for ever.
    show.recording = true;
    await b.run(10000);
    away = true;
    show.recording = false;
    await b.run(3 * 60000);
    is("it says what's true", [/some of it is missing/.test(b.els.bkstat.textContent), b.els.bkstat.className], [true, "note warn"]);
    b.posts = [];
    await b.run(60000);
    is("and has stopped asking", b.count("backup"), 0);
    // Once they've left, only the words under the heading are there to say so.
    await b.press("leave");
    await b.run(1000);
    is("after leaving", b.els.subtitle.textContent, "The show didn't get all of your backup recording: some of it is missing. Let the host know. You can close this page.");
    const c = await onTheShow(aShow());
    await c.press("leave");
    await c.run(5000);
    is("all of it there", c.els.subtitle.textContent, "You can close this page.");
  },

  async "with the camera off nothing's said about a slow upload"() {
    // (The browser goes on saying the picture was held back.)
    const show = aShow(), b = await onTheShow(show);
    b.stats = [["v", { type: "outbound-rtp", kind: "video", qualityLimitationReason: "bandwidth", packetsSent: 0, bytesSent: 0 }]];
    const limited = async () => { await b.run(2500); return b.posts.filter((p) => p.what === "stats").pop().body.limited; };
    is("camera on", await limited(), "bandwidth");
    await b.press("camoff");
    is("camera off", await limited(), "none");
    await b.press("camoff");
    is("on again", await limited(), "bandwidth");
  },

  async "a phone that can't get back stops after ten minutes"() {
    const show = aShow(), b = await open("phone.html", show);
    is("sending", [b.count("offer"), b.els.state.textContent], [1, "● Sending"]);
    show.unreachable = true;
    b.pc().becomes("failed");
    await b.run(9 * 60000);
    is("still trying", [b.els.state.textContent, b.live()], ["Reconnecting…", 1]);
    await b.run(2 * 60000);
    is("stopped, camera and all", [b.els.state.textContent, b.live(), b.els.go.textContent, /10 minutes/.test(b.els.msg.textContent)], ["Not connected", 0, "Start", true]);
    show.unreachable = false;
    const { length } = b.posts;
    await b.run(30 * 60000);
    is("nothing more by itself", [b.posts.length, b.live()], [length, 0]);
    await b.press("go");
    await b.run(3000);
    is("Start puts it back", [b.els.state.textContent, b.live(), b.els.go.textContent], ["● Sending", 1, "Stop"]);
    // One that never got through stops too.
    const c = await open("phone.html", { ...aShow(), offer: () => [503, { error: "busy" }] });
    await c.run(11 * 60000);
    is("never through", [c.live(), c.els.go.textContent], [0, "Start"]);
  },

  async "a phone asleep for hours doesn't join when it wakes"() {
    for (const wakes of ["the connection still looks alive", "it's seen to have dropped"]) {
      const show = aShow(), b = await open("phone.html", show);
      b.asleep(3 * 3600000);
      show.you = "gone";
      if (wakes !== "the connection still looks alive") b.pc().becomes("disconnected");
      await b.run(60000);
      is(wakes, [b.count("offer"), b.live(), b.els.go.textContent], [1, 0, "Start"]);
    }
    // Asleep for a few minutes, or still on when it wakes: it carries on.
    for (const [ms, you] of [[5 * 60000, "gone"], [3 * 3600000, "on"]]) {
      const show = aShow(), b = await open("phone.html", show), { offer } = show;
      b.asleep(ms);
      show.you = you;
      show.offer = (o) => { show.you = "on"; return offer(o); };
      await b.run(20000);
      if (you === "on") { b.pc().becomes("failed"); await b.run(5000); }
      is("back after " + ms, [b.count("offer"), b.els.state.textContent, b.live()], [2, "● Sending", 1]);
    }
  },

  async "a link without https says so"() {
    for (const page of ["guest.html", "phone.html"]) {
      const b = await open(page, aShow(), { http: true });
      const said = (page === "guest.html" ? b.els.ptext : b.els.msg).textContent;
      is(page, [/https:\/\//.test(said), /Try Chrome|Use Safari/.test(said)], [true, false]);
    }
  },

  async "a phone that was put off stays off when its page reloads"() {
    for (const why of ["taken", "hungup"]) {
      const show = aShow(), kept = {};
      const a = await open("phone.html", show, { kept });
      is("sending", [a.count("offer"), a.els.state.textContent], [1, "● Sending"]);
      show.you = why;
      await a.run(3000);
      is("put off, camera and all", [a.live(), a.els.go.className, a.els.go.hidden, a.els.flip.hidden], [0, "primary", false, true]);
      const b = await open("phone.html", show, { kept });
      await b.run(20000);
      is(why + ", then reloaded", [b.count("offer"), b.live(), b.els.go.className], [0, 0, "primary"]);
      show.you = "on";
      await b.press("go");
      await b.run(3000);
      is("pressed", [b.count("offer"), b.els.state.textContent], [1, "● Sending"]);
      const c = await open("phone.html", show, { kept });
      is("reloaded while it's in use", c.count("offer"), 1);
    }
  },
};

(async () => {
  let failed = 0;
  for (const [name, test] of Object.entries(tests)) {
    try { await test(); console.log("ok      " + name); } catch (e) { failed++; console.log("FAILED  " + name + "\n        " + e.message); }
  }
  process.exit(failed ? 1 : 0);
})();
