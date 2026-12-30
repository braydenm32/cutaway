// A picture of the Stream Deck plugin's keys. This stands in for the Stream
// Deck app: the real plugin, run against the demo show, draws the keys and
// they're laid out as on a Stream Deck.
//
//   node keys.mjs <address> <PIN> <picture to write>

import { createHash } from "crypto";
import { createServer } from "net";
import { spawn } from "child_process";
import { dirname, join } from "path";
import { fileURLToPath } from "url";
import { browser } from "./browser.mjs";

const [address, pin, out] = process.argv.slice(2);
const plugin = join(dirname(fileURLToPath(import.meta.url)), "../../streamdeck/app.cutaway.streamdeck.sdPlugin/bin/plugin.js");

const KEYS = [
  ["scene", { scene: "Slides + Ada" }],
  ["scene", { scene: "Ada + guest" }],
  ["source", { source: "Tomasz" }],
  ["take", {}],
  ["record", {}],
  ["live", {}],
  ["graphic", { graphic: "Names" }],
  ["graphic", { graphic: "Clock" }],
  ["audio", { input: "Ada" }],
  ["pad", { pad: "Applause" }],
  ["rundown", { button: "next" }],
  ["marker", {}],
];

const pictures = new Map();
const server = createServer((sock) => {
  let buf = Buffer.alloc(0);
  let open = false;
  const send = (obj) => {
    const data = Buffer.from(JSON.stringify(obj));
    const head = data.length < 126 ? Buffer.from([0x81, data.length]) : Buffer.from([0x81, 126, data.length >> 8, data.length & 255]);
    sock.write(Buffer.concat([head, data]));
  };
  const heard = (m) => {
    if (m.event === "registerPlugin") {
      send({ event: "didReceiveGlobalSettings", payload: { settings: { address, pin, thumbnails: "250" } } });
      KEYS.forEach(([action, settings], i) => send({ event: "willAppear", action: `app.cutaway.streamdeck.${action}`, context: `key-${i}`, device: "D", payload: { settings, controller: "Keypad", coordinates: { column: i % 6, row: Math.floor(i / 6) }, isInMultiAction: false } }));
    }
    if (m.event === "setImage" && m.payload.image) pictures.set(m.context, m.payload.image);
  };
  sock.on("error", () => {});
  sock.on("data", (d) => {
    buf = Buffer.concat([buf, d]);
    if (!open) {
      const end = buf.indexOf("\r\n\r\n");
      if (end < 0) return;
      const key = buf.subarray(0, end).toString().match(/Sec-WebSocket-Key: (\S+)/i)[1];
      buf = buf.subarray(end + 4);
      sock.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${createHash("sha1").update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest("base64")}\r\n\r\n`);
      open = true;
    }
    while (buf.length >= 6) {
      const small = buf[1] & 0x7f;
      const [at, len] = small === 126 ? [4, buf.readUInt16BE(2)] : small === 127 ? [10, Number(buf.readBigUInt64BE(2))] : [2, small];
      if (buf.length < at + 4 + len) return;
      const mask = buf.subarray(at, at + 4);
      const text = Buffer.from(buf.subarray(at + 4, at + 4 + len)).map((b, i) => b ^ mask[i & 3]).toString();
      const words = (buf[0] & 0x0f) === 1;
      buf = buf.subarray(at + 4 + len);
      if (words) heard(JSON.parse(text));
    }
  });
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const running = spawn(process.execPath, [plugin, "-port", String(server.address().port), "-pluginUUID", "PLUGIN", "-registerEvent", "registerPlugin", "-info", "{}"], { stdio: "inherit" });
// (The keys' pictures of the scenes come a moment after the keys.)
await new Promise((r) => setTimeout(r, 6000));
running.kill();
server.close();
if (pictures.size < KEYS.length) throw new Error(`only ${pictures.size} of ${KEYS.length} keys were drawn`);

const chrome = await browser();
const page = await (await chrome.newContext({ viewport: { width: 960, height: 324 }, deviceScaleFactor: 2 })).newPage();
const keys = KEYS.map((_, i) => `<img src="${pictures.get(`key-${i}`).replaceAll('"', "&quot;")}">`).join("");
await page.setContent(`<style>body{margin:0;background:#000;display:grid;grid-template-columns:repeat(6,144px);gap:12px;padding:12px 18px;box-sizing:border-box;width:960px;height:324px;align-content:center;justify-content:center}img{width:144px;height:144px;border-radius:18px;background:#16181d}</style>${keys}`);
await page.waitForTimeout(500);
await page.screenshot({ path: out });
await chrome.close();
