// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

// Checks the built playground and slides in headless Chrome, with no dependencies:
//   CHROME=/path/to/chrome node tools/check-pages.mjs playground.html slides.html [SCREENSHOT_DIR]
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const [playground, slides, shots] = process.argv.slice(2);
const profile = mkdtempSync(join(tmpdir(), "stormbreaker-chrome-"));
const chrome = spawn(process.env.CHROME ?? "google-chrome", [
  "--headless=new", "--remote-debugging-port=0", `--user-data-dir=${profile}`, "--no-first-run",
  "--no-default-browser-check", "--disable-gpu", "--disable-background-networking",
  "--disable-sync", "--mute-audio", "--use-mock-keychain", "--password-store=basic",
  "--window-size=1280,1000", "about:blank",
], { stdio: ["ignore", "ignore", "pipe"] });

const endpoint = await new Promise((ok, fail) => {
  let text = "";
  chrome.stderr.on("data", (d) => {
    text += d;
    const m = text.match(/ws:\/\/\S+/);
    if (m) ok(m[0]);
  });
  chrome.on("exit", () => fail(new Error(`Chrome exited: ${text}`)));
});
const socket = new WebSocket(endpoint);
await new Promise((ok) => (socket.onopen = ok));
let id = 0;
const waiting = new Map();
let problems = [];
let requests = [];
socket.onmessage = ({ data }) => {
  const m = JSON.parse(data);
  if (m.id) {
    const { ok, fail } = waiting.get(m.id);
    waiting.delete(m.id);
    if (m.error) fail(new Error(m.error.message));
    else ok(m.result);
  } else if (m.method === "Runtime.exceptionThrown") {
    problems.push(m.params.exceptionDetails.exception?.description ?? "exception");
  } else if (m.method === "Runtime.consoleAPICalled" && ["error", "warning"].includes(m.params.type)) {
    problems.push(m.params.args.map((a) => a.value ?? a.description).join(" "));
  } else if (m.method === "Log.entryAdded" && ["error", "warning"].includes(m.params.entry.level)) {
    problems.push(m.params.entry.text);
  } else if (m.method === "Network.requestWillBeSent") {
    requests.push(m.params.request.url);
  }
};
const send = (method, params = {}, sessionId) =>
  new Promise((ok, fail) => {
    id += 1;
    waiting.set(id, { ok, fail });
    socket.send(JSON.stringify({ id, method, params, sessionId }));
  });
const { targetId } = await send("Target.createTarget", { url: "about:blank" });
const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
const page = (method, params) => send(method, params, sessionId);
for (const domain of ["Page", "Runtime", "Log", "Network"]) await page(`${domain}.enable`);

async function run(expression) {
  const r = await page("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description);
  return r.result.value;
}
async function open(file) {
  problems = [];
  requests = [];
  await page("Page.navigate", { url: pathToFileURL(resolve(file)).href });
  for (let i = 0; i < 200; i++) {
    if (await run(`document.documentElement.dataset.ready === "1"`)) return;
    await new Promise((ok) => setTimeout(ok, 50));
  }
  throw new Error(`${file} did not become ready: ${problems.join("; ")}`);
}
async function shoot(name) {
  if (!shots) return;
  const { data } = await page("Page.captureScreenshot", { format: "png" });
  writeFileSync(join(shots, `${name}.png`), Buffer.from(data, "base64"));
}
function clean(file) {
  assert.deepEqual(problems, [], `${file}: console or page errors`);
  const outside = requests.filter((u) => !u.startsWith("file:") && !u.startsWith("data:"));
  assert.deepEqual(outside, [], `${file}: network requests`);
}

try {
  if (playground) {
    await open(playground);
    const result = await run(`(async () => {
      const { catalog, senders, results, finish } = window.playground;
      const $ = (id) => document.getElementById(id);
      const painted = (c) => {
        // Copy first, so that reading back does not change how the page's own canvas behaves.
        const copy = new OffscreenCanvas(c.width, c.height).getContext("2d", { willReadFrequently: true });
        copy.drawImage(c, 0, 0);
        const d = copy.getImageData(0, 0, c.width, c.height).data;
        const colours = new Set();
        for (let i = 0; i < d.length; i += 4) if (d[i + 3]) colours.add((d[i] << 16) | (d[i + 1] << 8) | d[i + 2]);
        return colours.size;
      };
      let runs = 0;
      const bad = [];
      for (let s = 0; s < senders.length; s++) for (let n = 0; n < catalog.networks.length; n++) {
        $("sender").value = s; $("network").value = n;
        $("breaker").value = (s + n) % catalog.breakers.length;
        $("sender").onchange();
        runs += catalog.breakers.length;
        const { shown } = results();
        if (!(shown.bins.length >= catalog.duration * 10 - 1)) bad.push(senders[s] + " / " + catalog.networks[n]);
      }
      $("breaker").value = catalog.breakers.length - 1;
      const presets = [...$("presets").children].map((b) => {
        b.click(); finish();
        return { name: b.textContent, charts: ["rate", "queue", "loss", "state"].map((c) => painted($(c))), rows: $("table").rows.length };
      });
      return { runs, bad, presets, senders: senders.length, breakers: catalog.breakers, networks: catalog.networks };
    })()`);
    assert.deepEqual(result.bad, []);
    for (const p of result.presets) {
      assert.ok(p.charts.every((n) => n >= 3), `${p.name}: blank chart ${p.charts}`);
      assert.equal(p.rows, result.breakers.length);
    }
    await run(`document.getElementById("presets").children[1].click(); window.playground.finish()`);
    await shoot("playground");
    clean(playground);
    console.log(`playground: ${result.runs} runs over ${result.senders} senders, ${result.networks.length} networks, ` +
      `${result.breakers.length} breakers; ${result.presets.length} presets drawn; 0 errors, 0 network requests`);
  }
  if (slides) {
    await open(slides);
    const count = await run(`document.querySelectorAll("section.slide").length`);
    const key = async (k) => {
      for (const type of ["keyDown", "keyUp"]) await page("Input.dispatchKeyEvent", { type, key: k, code: k });
    };
    const visible = () => run(`(() => {
      const on = [...document.querySelectorAll("section.slide")].filter((s) => getComputedStyle(s).display !== "none");
      const s = on[0], box = s.getBoundingClientRect();
      const spill = [...s.querySelectorAll("*")].filter((e) => {
        const b = e.getBoundingClientRect();
        return b.width && (b.right > box.right + 1 || b.bottom > box.bottom + 1 || b.left < box.left - 1 || b.top < box.top - 1);
      }).map((e) => e.tagName + ":" + e.textContent.trim().slice(0, 40));
      return { shown: on.length, title: s.querySelector("h1,h2").textContent, spill };
    })()`);
    const titles = [];
    for (let i = 0; i < count; i++) {
      const v = await visible();
      assert.equal(v.shown, 1);
      assert.deepEqual(v.spill, [], `slide ${i + 1} overflows`);
      titles.push(v.title);
      await shoot(`slide-${String(i + 1).padStart(2, "0")}`);
      await key("ArrowRight");
    }
    assert.equal(new Set(titles).size, count, "ArrowRight visits every slide");
    await key("Home");
    assert.equal((await visible()).title, titles[0]);
    await key("End");
    assert.equal((await visible()).title, titles[count - 1]);
    await key("ArrowLeft");
    assert.equal((await visible()).title, titles[count - 2]);
    clean(slides);
    console.log(`slides: ${count} slides, keyboard navigation works, nothing overflows; 0 errors, 0 network requests`);
  }
} finally {
  await send("Browser.close").catch(() => {});
  await new Promise((ok) => (chrome.exitCode === null ? chrome.on("exit", ok) : ok()));
  rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
}
