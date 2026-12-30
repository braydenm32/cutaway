// Chrome, driven by Playwright (from this folder's node_modules, or the
// computer's own: npm install -g playwright).

import { createRequire } from "module";
import { execSync } from "child_process";

const require = createRequire(import.meta.url);

function playwright() {
  try {
    return require("playwright");
  } catch {
    return require(`${execSync("npm root -g").toString().trim()}/playwright`);
  }
}

/** Google Chrome, as it has the H.264 a guest's video needs (CHROME: where it is). */
export function browser(args = []) {
  const executablePath = process.env.CHROME || "/usr/bin/google-chrome";
  return playwright().chromium.launch({ executablePath, args: ["--no-sandbox", "--disable-component-update", "--disable-background-networking", ...args] });
}
