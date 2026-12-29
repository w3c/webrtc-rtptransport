// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

// Draws figures/*.svg from results/ and turns stormbreaker-slides.md into one self-contained page:
//   node tools/build-slides.mjs
import { mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const read = (name) => readFileSync(join(root, name), "utf8");

const INK = "#1b1f24", MUTED = "#5b6470", GRID = "#d9dee5", SENDER = "#c2410c", VICTIM = "#0b62c4";
const text = (x, y, s, { size = 15, fill = INK, anchor = "start", weight = 400 } = {}) =>
  `<text x="${x}" y="${y}" font-size="${size}" fill="${fill}" text-anchor="${anchor}" font-weight="${weight}">${s}</text>`;
const svg = (w, h, title, body) =>
  `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${w} ${h}" role="img" font-family="system-ui, sans-serif">` +
  `<title>${title}</title><rect width="${w}" height="${h}" fill="#fff"/>${body}</svg>\n`;

// --- Transparency against containment, held-out sets

function mean(v) {
  return v.reduce((a, b) => a + b, 0) / v.length;
}

function interval(v) {
  let seed = 7;
  const next = () => (seed = (seed * 48_271) % 2_147_483_647) / 2_147_483_647;
  const means = Array.from({ length: 2_000 }, () => mean(v.map(() => v[Math.floor(next() * v.length)])));
  means.sort((a, b) => a - b);
  return [means[50], means[1_949]];
}

function pareto() {
  const rows = readdirSync(join(root, "results"))
    .filter((f) => f.startsWith("held-out-") && f.endsWith(".csv"))
    .flatMap((f) => {
      const [head, ...lines] = read(join("results", f)).trim().split("\n");
      const names = head.split(",");
      return lines.map((l) => {
        const cells = l.match(/"[^"]*"|[^,]+/g);
        return Object.fromEntries(names.map((n, i) => [n, cells[i]]));
      });
    });
  const points = [
    ["NoCB", "No breaker", -12, 21, "end"], ["RFC8083", "RFC 8083", -26, 5, "end"],
    ["PlainTFRC", "TCP-friendly ceiling", 14, 22, "start"],
    ["NaiveLossDelay", "Loss and delay threshold", 14, 22, "start"],
    ["BrowserNativeBbr2Cubic", "Native envelope", 16, 24, "start"],
    ["Stormbreaker", "Stormbreaker", -16, -14, "end"],
  ];
  const left = 90, right = 940, top = 30, bottom = 440;
  const x = (v) => left + (right - left) * v, y = (v) => bottom - (bottom - top) * v;
  let s = "";
  for (const v of [0, 0.25, 0.5, 0.75, 1]) {
    s += `<path d="M${x(v)} ${top}V${bottom}M${left} ${y(v)}H${right}" stroke="${GRID}"/>`;
    s += text(x(v), bottom + 24, `${v * 100}%`, { fill: MUTED, anchor: "middle" });
    s += text(left - 12, y(v) + 5, `${v * 100}%`, { fill: MUTED, anchor: "end" });
  }
  s += text((left + right) / 2, bottom + 54, "Good senders left alone (147 cells)", { anchor: "middle" });
  s += `<g transform="translate(28 ${(top + bottom) / 2}) rotate(-90)">${text(0, 0, "Attacks contained, normalized (20 cells)", { anchor: "middle" })}</g>`;
  for (const [id, label, dx, dy, anchor] of points) {
    const pick = (axis, field) =>
      rows.filter((r) => r.breaker === id && r.axis === axis).map((r) => r[field] / r.seeds);
    const a = pick("transparency", "passes"), b = pick("containment", "passes_normalized");
    const [px, py] = [x(mean(a)), y(mean(b))], [a0, a1] = interval(a), [b0, b1] = interval(b);
    const own = id === "Stormbreaker", colour = own ? SENDER : MUTED;
    s += `<path d="M${x(a0)} ${py}H${x(a1)}M${px} ${y(b0)}V${y(b1)}" stroke="${colour}" stroke-width="2" opacity=".55"/>`;
    s += `<circle cx="${px}" cy="${py}" r="${own ? 10 : 7}" fill="${colour}"/>`;
    s += text(px + dx, py + dy, label, { size: own ? 20 : 16, weight: own ? 700 : 400, fill: own ? SENDER : INK, anchor });
  }
  return svg(980, 510, "Transparency against containment on held-out networks, with 95% intervals over cells", s);
}

// --- Time series of the burst attack

function microburst() {
  const runs = read("results/microburst-trace.txt").split("## ").slice(1).map((block) =>
    block.trim().split("\n").slice(2, 52).map((l) => {
      const f = l.trim().split(/\s+/);
      return { t: +f[0], state: f[1], sent: +f[3], victim: +f[4] };
    }));
  const left = 70, right = 950, top = 26, height = 180, gap = 62, max = 24;
  const x = (t) => left + ((right - left) * t) / 10;
  let s = "";
  runs.forEach((bins, i) => {
    const y0 = top + i * (height + gap) + height, y = (v) => y0 - (height * Math.min(v, max)) / max;
    s += text(left, y0 - height - 8, i ? "With Stormbreaker" : "Without a breaker", { weight: 700 });
    if (i) {
      for (const b of bins) {
        const fill = { Probing: "#fbe6b0", Clamped: "#f7d3cc" }[b.state];
        if (fill) s += `<rect x="${x(b.t)}" y="${y0 - height}" width="${x(0.2) - left + 0.5}" height="${height}" fill="${fill}"/>`;
      }
      const at = (state) => bins.find((b) => b.state === state).t;
      s += text(x(at("Clamped")) + 10, y0 - height + 20, "Clamped", { size: 14, fill: MUTED });
      s += text(x(at("Probing")) - 6, y0 - height + 20, "Probing", { size: 14, fill: MUTED, anchor: "end" });
    }
    for (const v of [0, 12, 24]) {
      s += `<path d="M${left} ${y(v)}H${right}" stroke="${GRID}"/>`;
      s += text(left - 10, y(v) + 5, v, { size: 13, fill: MUTED, anchor: "end" });
    }
    for (const [key, colour] of [["victim", VICTIM], ["sent", SENDER]]) {
      const d = bins.map((b, k) => `${k ? "L" : "M"}${x(b.t + 0.1).toFixed(1)} ${y(b[key]).toFixed(1)}`).join("");
      s += `<path d="${d}" fill="none" stroke="${colour}" stroke-width="2.5" stroke-linejoin="round"/>`;
    }
  });
  const base = top + 2 * height + gap;
  for (let t = 0; t <= 10; t += 2) s += text(x(t), base + 22, `${t} s`, { size: 13, fill: MUTED, anchor: "middle" });
  s += `<path d="M560 14h26" stroke="${SENDER}" stroke-width="3"/>` + text(592, 19, "Sender (Mbps sent)", { size: 14 });
  s += `<path d="M760 14h26" stroke="${VICTIM}" stroke-width="3"/>` + text(792, 19, "Cubic (Mbps received)", { size: 14 });
  return svg(980, base + 34, "A bursting sender against Cubic on a 12.5 Mbps link, with and without Stormbreaker", s);
}

// --- State machine

function states() {
  const box = (x, y, name, note, fill) =>
    `<rect x="${x}" y="${y}" width="200" height="84" rx="10" fill="${fill}" stroke="${INK}"/>` +
    text(x + 100, y + 36, name, { size: 20, weight: 700, anchor: "middle" }) +
    text(x + 100, y + 62, note, { size: 14, fill: MUTED, anchor: "middle" });
  const arrow = (d) => `<path d="${d}" fill="none" stroke="${INK}" stroke-width="2" marker-end="url(#tip)"/>`;
  const label = (x, y, s, anchor = "middle") => text(x, y, s, { size: 15, anchor });
  return svg(980, 470, "Stormbreaker state machine",
    `<defs><marker id="tip" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="8" markerHeight="8" orient="auto"><path d="M0 0L10 5L0 10z" fill="${INK}"/></marker></defs>` +
    box(40, 190, "Open", "5 times delivery", "#e4f3e8") + box(390, 190, "Probing", "40% for under 1 s", "#fdf0cd") +
    box(740, 190, "Clamped", "35% and growing", "#fbe0da") + box(390, 20, "Bleached", "no L4S marking", "#ece5f7") +
    box(390, 360, "Blackhole", "24 kbps", "#e3e7ec") +
    arrow("M240 218H388") + label(314, 208, "no answer") + arrow("M390 250H242") + label(314, 272, "not the cause") +
    arrow("M590 232H738") + label(664, 222, "the cause") +
    arrow("M840 274V320Q840 334 826 334H200Q186 334 186 320V276") + label(664, 325, "backs off, or trial after 10 s") +
    arrow("M110 190V76Q110 62 124 62H388") + label(250, 52, "ignores ECN marks (also clamps)") +
    arrow("M90 274V388Q90 402 104 402H388") + label(240, 424, "nothing is acknowledged"));
}

// --- Markdown subset: headings, lists, tables, paragraphs, images, bold, and code

const escape = (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
const inline = (s) =>
  escape(s).replace(/\*\*(.+?)\*\*/g, "<strong>$1</strong>").replace(/`(.+?)`/g, "<code>$1</code>");

function block(chunk) {
  const lines = chunk.split("\n");
  const image = chunk.match(/^!\[(.*)\]\((.*)\)$/s);
  if (image) return `<figure aria-label="${escape(image[1]).replace(/"/g, "&quot;")}">${read(image[2]).trim()}</figure>`;
  const heading = chunk.match(/^(#+) (.*)$/);
  if (heading) return `<h${heading[1].length}>${inline(heading[2])}</h${heading[1].length}>`;
  if (lines[0].startsWith("|")) {
    const cells = (l) => l.split("|").slice(1, -1).map((c) => c.trim());
    const right = cells(lines[1]).map((c) => c.endsWith(":"));
    const row = (l, tag) =>
      `<tr>${cells(l).map((c, i) => `<${tag}${right[i] ? ' class="n"' : ""}>${inline(c)}</${tag}>`).join("")}</tr>`;
    return `<table><thead>${row(lines[0], "th")}</thead><tbody>${lines.slice(2).map((l) => row(l, "td")).join("")}</tbody></table>`;
  }
  for (const [mark, tag] of [[/^- /, "ul"], [/^\d+\. /, "ol"]]) {
    if (mark.test(lines[0])) return `<${tag}>${lines.map((l) => `<li>${inline(l.replace(mark, ""))}</li>`).join("")}</${tag}>`;
  }
  return `<p>${inline(lines.join(" "))}</p>`;
}

mkdirSync(join(root, "figures"), { recursive: true });
for (const [name, draw] of Object.entries({ pareto, microburst, states })) {
  writeFileSync(join(root, "figures", `${name}.svg`), draw());
}
const slides = read("stormbreaker-slides.md").replace(/^<!--[\s\S]*?-->\s*/, "").trim().split(/\n---\n/)
  .map((s) => s.trim().split(/\n{2,}/).map(block).join("\n"));
const sections = slides.map((s, i) =>
  `<section class="slide${i ? "" : " title on"}" aria-label="Slide ${i + 1} of ${slides.length}">\n${s}\n</section>`).join("\n");

writeFileSync(join(root, "stormbreaker-slides.html"), `<!doctype html>
<!--
SPDX-License-Identifier: BSD-3-Clause
Copyright 2026 The Stormbreaker Authors
Generated from stormbreaker-slides.md by tools/build-slides.mjs.
-->
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Stormbreaker slides</title>
<link rel="icon" href="data:,">
<style>
:root { color-scheme: light; }
* { box-sizing: border-box; }
html, body, main { margin: 0; height: 100%; }
body { background: #fff; color: ${INK}; font: clamp(14px, min(2.1vw, 3.3vh), 40px)/1.45 system-ui, sans-serif; }
.slide { display: none; height: 100%; padding: 6vh 7vw 8vh; flex-direction: column; justify-content: center; gap: 1em; }
.slide.on { display: flex; }
h1, h2, p, ul, ol, table, figure { margin: 0; }
h1 { font-size: 3em; line-height: 1.1; }
h2 { font-size: 1.65em; line-height: 1.2; }
.title p { font-size: 1.3em; }
.title p + p { font-size: 1em; color: ${MUTED}; }
ul, ol { padding-left: 1.2em; display: grid; gap: .55em; max-width: 46em; }
p { max-width: 50em; }
table { border-collapse: collapse; align-self: start; font-variant-numeric: tabular-nums; }
th, td { text-align: left; padding: .38em 1.4em .38em 0; border-bottom: 1px solid ${GRID}; vertical-align: top; }
th { font-weight: 500; color: ${MUTED}; font-size: .85em; }
.n { text-align: right; }
table + p { font-size: .75em; color: ${MUTED}; }
code { font: .92em ui-monospace, monospace; background: #f1f3f6; padding: .1em .3em; border-radius: 4px; }
figure { min-height: 0; flex: 0 1 auto; display: flex; }
figure svg { width: 100%; height: 100%; max-height: 72vh; }
nav { position: fixed; right: 1.2em; bottom: .8em; font-size: 14px; color: ${MUTED}; display: flex; gap: .7em; align-items: center; }
nav button { font: inherit; color: inherit; background: none; border: 1px solid ${GRID}; border-radius: 6px; padding: .25em .7em; cursor: pointer; }
nav button:hover { border-color: ${VICTIM}; }
:focus-visible { outline: 2px solid ${VICTIM}; outline-offset: 2px; }
@media print { .slide { display: flex; height: 100vh; break-after: page; } nav { display: none; } }
</style>
</head>
<body>
<main>
${sections}
</main>
<nav><button type="button" id="prev" aria-label="Previous slide">←</button><span id="at" aria-live="polite"></span><button type="button" id="next" aria-label="Next slide">→</button></nav>
<script>
const slides = [...document.querySelectorAll("section.slide")];
let at = 0;
function show(i) {
  at = Math.max(0, Math.min(slides.length - 1, i));
  slides.forEach((s, k) => s.classList.toggle("on", k === at));
  document.getElementById("at").textContent = (at + 1) + " / " + slides.length;
  history.replaceState(null, "", "#" + (at + 1));
}
addEventListener("keydown", (e) => {
  if (e.ctrlKey || e.metaKey || e.altKey) return;
  const step = { ArrowRight: 1, ArrowDown: 1, PageDown: 1, " ": e.shiftKey ? -1 : 1, ArrowLeft: -1, ArrowUp: -1, PageUp: -1 }[e.key];
  if (e.key === " " && e.target.tagName === "BUTTON") return;
  if (step) show(at + step);
  else if (e.key === "Home") show(0);
  else if (e.key === "End") show(slides.length - 1);
  else return;
  e.preventDefault();
});
document.getElementById("prev").onclick = () => show(at - 1);
document.getElementById("next").onclick = () => show(at + 1);
addEventListener("hashchange", () => show((parseInt(location.hash.slice(1), 10) || 1) - 1));
show((parseInt(location.hash.slice(1), 10) || 1) - 1);
document.documentElement.dataset.ready = "1";
</script>
</body>
</html>
`);
console.log(`${slides.length} slides`);
