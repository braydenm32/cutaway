// Draws the stand-in pictures for the manual's screenshots: three made-up
// presenters round a table, the cameras' view of each, a slide, a guest at
// home and the show's logo. Flat drawings: nobody real is in them.
//
//   node docs/pictures/draw.mjs       (needs Playwright and Chrome, and python3 with Pillow)
//
// The pictures it makes are kept in docs/pictures/sources/, so this only
// needs running again to change them.

import { execFileSync } from "child_process";
import { mkdirSync, rmSync } from "fs";
import { dirname, join } from "path";
import { fileURLToPath } from "url";
import { browser as open } from "./browser.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const out = join(here, "sources");

// ---- people ------------------------------------------------------------------

/** One person from the chest up, facing us: the head is 200 wide, its middle at 0,0. */
function person(p) {
  const { skin, shade, hair, top, topShade, lip, style } = p;
  const back = {
    // Tight curls, gathered high.
    ada: `<circle cx="0" cy="-128" r="78" fill="${hair}"/><path d="M-112 30 C-128 -96 -70 -142 0 -142 C70 -142 128 -96 112 30 C108 60 100 64 96 40 L-96 40 C-100 64 -108 60 -112 30Z" fill="${hair}"/>`,
    tomasz: "",
    // Long and straight, over the shoulders.
    marisol: `<path d="M-122 250 C-142 60 -138 -150 0 -152 C138 -150 142 60 122 250 C90 276 60 262 52 230 L-52 230 C-60 262 -90 276 -122 250Z" fill="${hair}"/>`,
    // A bob.
    hana: `<path d="M-124 92 C-138 -40 -112 -146 0 -148 C112 -146 138 -40 124 92 C118 118 84 124 70 104 L-70 104 C-84 124 -118 118 -124 92Z" fill="${hair}"/>`,
  }[style];
  const front = {
    ada: `<path d="M-103 -14 C-108 -108 -60 -138 0 -138 C60 -138 108 -108 103 -14 C82 -66 48 -88 0 -88 C-48 -88 -82 -66 -100 -22Z" fill="${hair}"/>`,
    tomasz: `<path d="M-104 -4 C-118 -104 -66 -146 4 -144 C78 -144 116 -98 104 -4 C98 -30 92 -52 78 -70 C40 -62 -14 -66 -46 -88 C-66 -72 -92 -46 -104 -4Z" fill="${hair}"/>
             <path d="M-100 8 C-98 82 -60 132 0 132 C60 132 98 82 100 8 C94 34 84 44 66 44 C44 30 22 36 0 36 C-22 36 -44 30 -66 44 C-84 44 -94 34 -100 8Z" fill="${hair}"/>`,
    marisol: `<path d="M-104 34 C-122 -112 -66 -140 0 -140 C66 -140 122 -112 104 34 C98 -34 74 -72 26 -96 C-14 -62 -88 -48 -104 34Z" fill="${hair}"/>`,
    hana: `<path d="M-106 20 C-122 -112 -66 -138 0 -138 C66 -138 122 -112 106 20 C102 -14 96 -36 88 -48 C40 -40 -40 -40 -88 -48 C-96 -36 -102 -14 -106 20Z" fill="${hair}"/>`,
  }[style];
  const eye = (x) => `<ellipse cx="${x}" cy="-8" rx="15" ry="10.5" fill="#fff"/><circle cx="${x + (p.look || 0)}" cy="-7" r="8.6" fill="${p.eyes}"/><circle cx="${x + (p.look || 0)}" cy="-7" r="4" fill="#15100e"/><circle cx="${x + 3 + (p.look || 0)}" cy="-10" r="2.4" fill="#fff"/><path d="M${x - 18} -9 C${x - 10} -22 ${x + 10} -22 ${x + 18} -9" fill="none" stroke="#2a1c17" stroke-width="4.5" stroke-linecap="round"/>`;
  const brow = (x, s) => `<path d="M${x - 21 * s} -33 C${x - 8 * s} -43 ${x + 10 * s} -42 ${x + 21 * s} -34" fill="none" stroke="${p.brow || hair}" stroke-width="7" stroke-linecap="round"/>`;
  const glasses = p.glasses ? `<g fill="none" stroke="${p.glasses}" stroke-width="5.5"><rect x="-68" y="-31" width="56" height="46" rx="19"/><rect x="12" y="-31" width="56" height="46" rx="19"/><path d="M-12 -12 C-5 -18 5 -18 12 -12 M-68 -14 L-98 -20 M68 -14 L98 -20"/></g>` : "";
  const mouth = p.talking
    ? `<path d="M-27 58 C-12 52 12 52 27 58 C22 84 -22 84 -27 58Z" fill="#6d2226"/><path d="M-21 58 C-10 55 10 55 21 58 L18 65 L-18 65Z" fill="#fff"/><path d="M-29 58 C-12 48 12 48 29 58" fill="none" stroke="${lip}" stroke-width="6" stroke-linecap="round"/><path d="M-22 74 C-8 86 8 86 22 74" fill="none" stroke="${lip}" stroke-width="6" stroke-linecap="round"/>`
    : `<path d="M-30 56 C-14 74 14 74 30 56" fill="none" stroke="${lip}" stroke-width="7.5" stroke-linecap="round"/><path d="M-36 53 C-34 57 -31 59 -28 58 M36 53 C34 57 31 59 28 58" fill="none" stroke="${shade}" stroke-width="4" stroke-linecap="round"/>`;
  const collar = {
    ada: `<path d="M-52 168 C-30 214 30 214 52 168 L64 178 C40 236 -40 236 -64 178Z" fill="${topShade}"/>`,
    tomasz: `<path d="M-58 164 L0 236 L-26 268 L-84 186Z M58 164 L0 236 L26 268 L84 186Z" fill="${topShade}"/><path d="M-4 236 L-4 470 L4 470 L4 236Z" fill="${topShade}"/>`,
    marisol: `<path d="M-58 158 C-40 178 40 178 58 158 L62 198 C40 214 -40 214 -62 198Z" fill="${topShade}"/>`,
    hana: `<path d="M-54 170 L0 226 L54 170 L66 182 L0 250 L-66 182Z" fill="${topShade}"/>`,
  }[style];
  const extra = {
    ada: `<circle cx="-101" cy="38" r="9" fill="#e9b949"/><circle cx="101" cy="38" r="9" fill="#e9b949"/>`,
    tomasz: "",
    marisol: "",
    hana: "",
  }[style];
  return `
  <g transform="translate(${p.x} ${p.y}) scale(${p.s})">
    ${back}
    <path d="M-250 480 C-252 300 -226 214 -118 186 C-70 172 -56 166 -50 146 L50 146 C56 166 70 172 118 186 C226 214 252 300 250 480Z" fill="${top}"/>
    <path d="M-250 480 C-252 380 -240 300 -206 250 C-186 320 -176 400 -176 480Z M250 480 C252 380 240 300 206 250 C186 320 176 400 176 480Z" fill="${topShade}"/>
    <path d="M-48 70 L48 70 L52 166 C34 204 -34 204 -52 166Z" fill="${skin}"/>
    <path d="M-48 92 C-26 130 26 130 48 92 L49 124 C26 146 -26 146 -49 124Z" fill="${shade}"/>
    ${collar}
    <ellipse cx="-101" cy="4" rx="17" ry="25" fill="${skin}"/><ellipse cx="101" cy="4" rx="17" ry="25" fill="${skin}"/>
    <path d="M-100 -30 C-100 -104 -56 -132 0 -132 C56 -132 100 -104 100 -30 C100 56 58 118 0 118 C-58 118 -100 56 -100 -30Z" fill="${skin}"/>
    <path d="M62 -112 C104 -82 108 -10 92 34 C78 76 44 112 0 118 C58 118 100 56 100 -30 C100 -72 86 -98 62 -112Z" fill="${shade}" opacity=".55"/>
    ${front}
    ${extra}
    <ellipse cx="-56" cy="28" rx="21" ry="13" fill="${p.blush}"/><ellipse cx="56" cy="28" rx="21" ry="13" fill="${p.blush}"/>
    ${eye(-40)}${eye(40)}
    ${brow(-40, 1)}${brow(40, 1)}
    <path d="M4 -6 C10 12 18 24 13 30 C6 37 -8 37 -14 30" fill="none" stroke="${shade}" stroke-width="6" stroke-linecap="round"/>
    ${mouth}
    ${glasses}
  </g>`;
}

const ada = { style: "ada", skin: "#8d5a3c", shade: "#74462d", hair: "#1f1715", eyes: "#3a2418", blush: "#93553b", lip: "#a8443f", top: "#e0a32e", topShade: "#c0861c", brow: "#1f1715" };
const tomasz = { style: "tomasz", skin: "#f0c4a2", shade: "#dba481", hair: "#8a5a34", eyes: "#4d6f86", blush: "#eab396", lip: "#b8645a", top: "#2f5f8f", topShade: "#244b73", glasses: "#2b2b30", brow: "#6f4526" };
const marisol = { style: "marisol", skin: "#d49a70", shade: "#b97c54", hair: "#33201a", eyes: "#4a2d1c", blush: "#cf8a66", lip: "#b23d4b", top: "#b9483a", topShade: "#99382c", brow: "#33201a" };
const hana = { style: "hana", skin: "#f2cfae", shade: "#dcae89", hair: "#241f26", eyes: "#38241b", blush: "#eebb9f", lip: "#c25a5e", top: "#5d8a6b", topShade: "#497257", brow: "#241f26" };

// ---- the room ------------------------------------------------------------------

const wall = (id = "wall") => `<linearGradient id="${id}" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#31565c"/><stop offset="1" stop-color="#1d383f"/></linearGradient>`;
const plant = (x, y, s) => `<g transform="translate(${x} ${y}) scale(${s})"><g fill="#4f8a5b"><path d="M0 0 C-70 -40 -92 -120 -80 -176 C-26 -140 0 -76 0 0Z"/><path d="M0 0 C70 -40 92 -120 80 -176 C26 -140 0 -76 0 0Z" fill="#3f7549"/><path d="M0 0 C-34 -80 -26 -164 0 -226 C26 -164 34 -80 0 0Z" fill="#62a06d"/></g><path d="M-52 -6 L52 -6 L40 78 L-40 78Z" fill="#c9704a"/><path d="M-58 -14 H58 V10 H-58Z" fill="#b45f3b"/></g>`;
const books = (x, y, s) => `<g transform="translate(${x} ${y}) scale(${s})">${[["#d9a441", 26, 118], ["#8fb3a6", 20, 104], ["#c65c44", 30, 126], ["#e8dcc6", 22, 96], ["#44708a", 28, 112]].reduce(([svg, at], [c, w, h]) => [svg + `<rect x="${at}" y="${-h}" width="${w}" height="${h}" rx="3" fill="${c}"/>`, at + w + 3], ["", 0])[0]}</g>`;
const lamp = (x, y, s) => `<g transform="translate(${x} ${y}) scale(${s})"><circle cx="0" cy="40" r="190" fill="#ffd58a" opacity=".13"/><circle cx="0" cy="40" r="110" fill="#ffd58a" opacity=".16"/><path d="M-3 -400 H3 V-20 H-3Z" fill="#16282c"/><path d="M-84 60 C-80 0 -42 -26 0 -26 C42 -26 80 0 84 60Z" fill="#e6b04b"/><ellipse cx="0" cy="60" rx="84" ry="13" fill="#fff0c9"/></g>`;
const shelf = (x, y, w) => `<rect x="${x}" y="${y}" width="${w}" height="16" rx="3" fill="#b98656"/><rect x="${x}" y="${y + 16}" width="${w}" height="7" fill="#132a2f" opacity=".5"/>`;
const windowPane = (x, y, w, h) => `<g><rect x="${x}" y="${y}" width="${w}" height="${h}" rx="8" fill="#e9dcc3"/><rect x="${x + 16}" y="${y + 16}" width="${w - 32}" height="${h - 32}" fill="url(#sky)"/><circle cx="${x + w * 0.66}" cy="${y + h * 0.52}" r="${w * 0.11}" fill="#fff2cf"/><path d="M${x + 16} ${y + h * 0.74} C${x + w * 0.3} ${y + h * 0.6} ${x + w * 0.55} ${y + h * 0.8} ${x + w - 16} ${y + h * 0.64} V${y + h - 16} H${x + 16}Z" fill="#7ba58a"/><rect x="${x + w / 2 - 6}" y="${y}" width="12" height="${h}" fill="#e9dcc3"/></g>`;
const sky = `<linearGradient id="sky" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#9fcbd8"/><stop offset="1" stop-color="#f7d9a8"/></linearGradient>`;
const mug = (x, y, s, c) => `<g transform="translate(${x} ${y}) scale(${s})"><path d="M34 -52 C70 -56 70 -6 32 -10" fill="none" stroke="${c}" stroke-width="11"/><path d="M-38 -66 H38 L33 0 C20 8 -20 8 -33 0Z" fill="${c}"/><ellipse cx="0" cy="-66" rx="38" ry="9" fill="#3a241a"/></g>`;
// A mic on a short stand.
const mic = (x, y, s, lean = 0) => `<g transform="translate(${x} ${y}) scale(${s})"><ellipse cx="0" cy="0" rx="52" ry="12" fill="#14181b"/><rect x="-5" y="-96" width="10" height="96" fill="#2a3034"/><g transform="translate(0 -104) rotate(${lean})"><rect x="-23" y="-86" width="46" height="96" rx="21" fill="#23282c"/><rect x="-23" y="-50" width="46" height="8" fill="#e0a32e"/><rect x="-18" y="-80" width="36" height="28" rx="14" fill="#3b4348"/></g></g>`;
const wordmark = (x, y, s, dark) => `<g transform="translate(${x} ${y}) scale(${s})" font-family="Georgia, 'DejaVu Serif', serif" font-weight="700" text-anchor="middle"><g fill="none" stroke="#e6b04b" stroke-width="9" stroke-linecap="round"><path d="M-54 -62 A54 54 0 0 1 54 -62"/><path d="M0 -136 V-150 M-52 -114 L-62 -125 M52 -114 L62 -125 M-86 -72 L-100 -77 M86 -72 L100 -77"/><path d="M-116 -46 H116"/></g><text x="0" y="6" font-size="44" fill="${dark ? "#1d383f" : "#fbf3e2"}">The Morning</text><text x="0" y="54" font-size="44" fill="${dark ? "#1d383f" : "#fbf3e2"}">Table</text></g>`;

const svg = (w, h, body, defs = "") => `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}"><defs>${wall()}${sky}<linearGradient id="table" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#c28d5b"/><stop offset="1" stop-color="#8f6038"/></linearGradient><filter id="soft" x="-5%" y="-5%" width="110%" height="110%"><feGaussianBlur stdDeviation="7"/></filter>${defs}</defs>${body}</svg>`;

const wide = svg(1920, 1080, `
  <rect width="1920" height="1080" fill="url(#wall)"/>
  ${windowPane(70, 110, 400, 470)}
  ${shelf(1440, 340, 400)}${books(1475, 340, 1)}${plant(1755, 264, 0.95)}
  ${lamp(660, 150, 0.95)}${lamp(1260, 150, 0.95)}
  ${wordmark(960, 330, 1.35)}
  ${person({ ...ada, x: 380, y: 624, s: 0.58, look: 3, talking: true })}
  ${person({ ...tomasz, x: 960, y: 636, s: 0.58, look: -3 })}
  ${person({ ...marisol, x: 1540, y: 630, s: 0.58, look: -3 })}
  <path d="M0 850 C400 796 1520 796 1920 850 V1080 H0Z" fill="url(#table)"/>
  <path d="M0 850 C400 796 1520 796 1920 850 V866 C1520 812 400 812 0 866Z" fill="#dcab78"/>
  ${mug(200, 950, 0.8, "#e8dcc6")}${mug(1130, 930, 0.8, "#8fb3a6")}${mug(1715, 946, 0.8, "#d9a441")}
  ${mic(500, 922, 0.8, -8)}${mic(840, 914, 0.8, 8)}${mic(1420, 922, 0.8, 8)}
`);

const soft = (body) => `<g filter="url(#soft)">${body}</g>`;
const camAda = svg(1920, 1080, `
  <rect width="1920" height="1080" fill="url(#wall)"/>
  ${soft(`${windowPane(-120, -60, 640, 830)}${lamp(1500, 210, 1.5)}${shelf(1330, 790, 700)}${books(1400, 790, 1.6)}${plant(1770, 690, 1.3)}`)}
  ${person({ ...ada, x: 930, y: 500, s: 2.0, talking: true })}
  ${mic(1560, 1130, 2.1, -14)}
`);
const camTomasz = svg(1920, 1080, `
  <rect width="1920" height="1080" fill="url(#wall)"/>
  ${soft(`${lamp(330, 230, 1.5)}${lamp(1640, 230, 1.5)}${plant(180, 900, 2)}${wordmark(1640, 620, 1.5)}`)}
  ${person({ ...tomasz, x: 960, y: 456, s: 2.15 })}
  ${mic(1420, 1130, 2.1, -12)}
`);
const camHana = svg(1280, 720, `
  <rect width="1280" height="720" fill="#e7d9c4"/>
  <rect y="560" width="1280" height="160" fill="#cbb595"/>
  ${soft(`<rect x="70" y="70" width="300" height="230" rx="6" fill="#fffaf0"/><circle cx="220" cy="180" r="66" fill="#c9704a"/><path d="M90 280 C170 210 270 240 350 200 V280Z" fill="#5d8a6b"/><rect x="900" y="150" width="330" height="14" fill="#a9794b"/><g fill="#7a9aa6"><path d="M930 150 C912 100 940 74 960 74 C980 74 1008 100 990 150Z"/></g><path d="M1040 150 V96 C1040 84 1100 84 1100 96 V150Z" fill="#c9704a"/><path d="M1140 150 C1126 120 1150 60 1160 60 C1170 60 1194 120 1180 150Z" fill="#e6b04b"/>${plant(1130, 540, 1.15)}`)}
  ${person({ ...hana, x: 620, y: 300, s: 1.42 })}
`);
const slide = svg(1920, 1080, `
  <rect width="1920" height="1080" fill="#fbf3e2"/>
  <rect width="1920" height="26" fill="#e0a32e"/>
  <g font-family="Georgia, 'DejaVu Serif', serif" fill="#1d383f">
    <text x="130" y="262" font-size="86" font-weight="700">Three gardens to visit</text>
    <text x="130" y="330" font-size="44" fill="#8a5a34">This weekend, all of them free</text>
  </g>
  ${[["Riverbank Plots", "Saturday, 9 to 12", "#5d8a6b"], ["Hillside Orchard", "Saturday, 1 to 4", "#c9704a"], ["The Rooftop Beds", "Sunday, 10 to 2", "#44708a"]].map(([a, b, c], i) => `<g transform="translate(130 ${382 + i * 138})"><rect width="1010" height="120" rx="16" fill="#fff"/><rect width="16" height="120" rx="8" fill="${c}"/><text x="54" y="54" font-family="Georgia, 'DejaVu Serif', serif" font-size="42" font-weight="700" fill="#1d383f">${a}</text><text x="54" y="98" font-family="Georgia, 'DejaVu Serif', serif" font-size="32" fill="#6b5a49">${b}</text></g>`).join("")}
  <g transform="translate(1540 560)"><circle r="250" fill="#dcebdc"/>${plant(0, 112, 1.5)}</g>
`);
const logo = svg(400, 232, `<rect width="400" height="232" rx="30" fill="#1d383f"/>${wordmark(200, 160, 1.0)}`);

// ---- out ------------------------------------------------------------------------

mkdirSync(out, { recursive: true });
const b = await open();
const page = await b.newPage({ deviceScaleFactor: 1 });
for (const [file, picture, w, h, colours] of [
  ["cameras/Wide camera.png", wide, 1920, 1080, 256],
  ["cameras/Desk camera 1.png", camAda, 1920, 1080, 256],
  ["cameras/Desk camera 2.png", camTomasz, 1920, 1080, 256],
  ["screen.png", slide, 1920, 1080, 64],
  ["guest.png", camHana, 1280, 720, 256],
  ["logo.png", logo, 400, 232, 0],
]) {
  mkdirSync(dirname(join(out, file)), { recursive: true });
  await page.setViewportSize({ width: w, height: h });
  await page.setContent(`<style>body{margin:0;background:transparent}svg{display:block}</style>${picture}`);
  const full = join(out, `${file}.full.png`);
  await page.screenshot({ path: full, omitBackground: true });
  // Fewer colours: a fifth of the size, and it looks the same.
  execFileSync("python3", ["-c", "import sys\nfrom PIL import Image\nsrc, dst, n = sys.argv[1], sys.argv[2], int(sys.argv[3])\nim = Image.open(src)\nim = im.convert('RGB').quantize(n, kmeans=3, dither=Image.Dither.NONE) if n else im\nim.save(dst, optimize=True)", full, join(out, file), String(colours)]);
  rmSync(full);
}
await b.close();
