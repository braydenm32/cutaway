// A picture of the phone remote, as a phone shows it.
//
//   node phone.mjs <address> <PIN> <picture to write>

import { browser } from "./browser.mjs";

const [address, pin, out] = process.argv.slice(2);
const chrome = await browser();
const page = await (await chrome.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true, colorScheme: "dark" })).newPage();
await page.goto(`http://${address}/?pin=${pin}`);
await page.waitForTimeout(4000); // (the program picture)
// Not while Cutaway is behind or a camera missed a beat, on a busy computer.
const behind = () => page.evaluate(() => document.body.classList.contains("stale") || document.getElementById("conn").getClientRects().length > 0 || document.getElementById("lighttext").textContent !== "All good");
for (let tries = 0; tries < 60; tries++) {
  await page.waitForFunction(() => !document.body.classList.contains("stale"), null, { timeout: 120000 });
  await page.screenshot({ path: out });
  if (!(await behind())) break;
  await page.waitForTimeout(1000);
}
await chrome.close();
