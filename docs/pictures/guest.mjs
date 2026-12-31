// The demo show's guest: joins from a browser, as a guest does, with a
// drawing for a camera. Stays until it's stopped.
//
//   node guest.mjs <address of the guest's link> <camera .y4m> <microphone .wav>

import { browser } from "./browser.mjs";

const [link, camera, microphone] = process.argv.slice(2);
const chrome = await browser(["--use-fake-ui-for-media-stream", "--use-fake-device-for-media-stream", `--use-file-for-fake-video-capture=${camera}`, `--use-file-for-fake-audio-capture=${microphone}`, "--disable-features=WebRtcHideLocalIpsWithMdns", "--autoplay-policy=no-user-gesture-required"]);
const page = await (await chrome.newContext({ permissions: ["camera", "microphone"], viewport: { width: 320, height: 200 } })).newPage();
// Its line is this computer's own, so it's a good one: a busy computer would
// have the page call it weak.
await page.route("**/stats*", (route) => route.continue({ postData: JSON.stringify({ ...route.request().postDataJSON(), limited: "none", fps: 25, rtt: 20, loss: 0 }) }));
await page.goto(link);
await page.fill("#name", "Hana Fujimoto");
await page.waitForFunction(() => !document.getElementById("join").disabled, null, { timeout: 60000 });
await page.click("#join");
console.log("joined");
// (retake.sh waits for a good one.)
for (let was = ""; ; await page.waitForTimeout(500)) {
  const now = (await page.locator("#linkstat").isVisible()) ? "weak connection" : "good connection";
  if (now !== was) console.log((was = now));
}
