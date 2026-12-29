// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

// Drives the raw WebAssembly build of the C ABI from Node.js: node wasm.mjs stormbreaker_ffi.wasm
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const { instance } = await WebAssembly.instantiate(readFileSync(process.argv[2]), {});
const api = instance.exports;
const WIRE = 1248n;

function limits(group, flow, now) {
  const at = api.stormbreaker_group_flow_limits(group, flow, now);
  const view = new DataView(api.memory.buffer, at, 40);
  return { rate: view.getBigUint64(0, true), inflight: view.getBigUint64(8, true) };
}

assert.equal(api.stormbreaker_group_flow_limits(0, 1n, 0n), 0, "null group");
const group = api.stormbreaker_group_new(1n, 1n);
assert.equal(api.stormbreaker_group_add_flow(group, 1n, 0n), 1);

const flight = [];
let outstanding = 0n, freeAt = 0n, nextSend = 0n, clampedAt = null;
const pages = api.memory.buffer.byteLength;
for (let now = 0n; now < 5_000_000n; now += 100n) {
  while (flight.length && flight[0].due <= now) {
    const p = flight.shift();
    if (p.lost) api.stormbreaker_group_on_loss(group, p.sent, WIRE);
    else api.stormbreaker_group_on_ack(group, now, p.sent, WIRE, 0, 0);
    outstanding -= WIRE;
  }
  if (BigInt.asUintN(64, api.stormbreaker_group_next_task_us(group)) <= now) {
    assert.equal(api.stormbreaker_group_run_task(group, now), 1);
  }
  const l = limits(group, 1n, now);
  if (now >= nextSend && outstanding < l.inflight) {
    const rate = l.rate < 100_000_000n ? l.rate : 100_000_000n;
    nextSend = now + (WIRE * 8_000_000n) / rate;
    api.stormbreaker_group_on_send(group, 1n, now, WIRE);
    const lost = freeAt > now + 500_000n;
    if (!lost) freeAt = (freeAt > now ? freeAt : now) + 1_000n;
    flight.push({ due: freeAt + 50_000n, sent: now, lost });
    outstanding += WIRE;
  }
  if (clampedAt === null && api.stormbreaker_group_state(group) === 2) clampedAt = now;
}
const { rate } = limits(group, 1n, 5_000_000n);
assert.ok(clampedAt > 0n && clampedAt < 3_000_000n);
assert.ok(rate > 2_000_000n && rate < 8_000_000n);
assert.equal(api.memory.buffer.byteLength, pages, "no memory growth");
api.stormbreaker_group_free(group);
console.log(`wasm ABI: flood clamped after ${Number(clampedAt) / 1e6} s to ${Number(rate) / 1e6} Mbps`);
