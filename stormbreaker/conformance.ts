// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

/**
 * Replays a trace recorded by `stormbreaker-sim --record FILE` and requires identical output.
 *
 *   node conformance.ts trace.txt
 */
import { createReadStream } from "node:fs";
import { createInterface } from "node:readline";
import { NativePacer, StormbreakerGroup, type Priority, type ScheduledTask } from "./stormbreaker.ts";

const path = process.argv[2];
if (!path) throw new Error("usage: node conformance.ts TRACE");

let cell = "";
let group = new StormbreakerGroup(64);
let pacer = new NativePacer(8);
let task: ScheduledTask | null = null;
let line = 0;
let checks = 0;
const states = new Set<string>();
const verdicts = new Set<string>();

const show = (v: number | null): string => (v === null ? "-" : String(v));

function expect(actual: string, expected: string): void {
  checks += 1;
  if (actual !== expected) {
    throw new Error(`${cell}, line ${line}\n  expected ${expected}\n  actual   ${actual}`);
  }
}

for await (const text of createInterface({ input: createReadStream(path) })) {
  line += 1;
  const [op, ...f] = text.split(" ");
  const n = (i: number): number => Number(f[i]);
  switch (op) {
    case "#": // new cell
      cell = f.join(" ");
      group = new StormbreakerGroup(64);
      pacer = new NativePacer(8);
      task = null;
      break;
    case "N":
      group.addFlow(n(0), n(1));
      break;
    case "S":
      group.onSend(n(0), n(1), n(2));
      break;
    case "A":
      group.breaker.onAck(n(0), {
        sentAtUs: n(1),
        wireBytes: n(2),
        ect1: f[3] === "1",
        ce: f[4] === "1",
      });
      break;
    case "L":
      group.breaker.onLoss(n(0), n(1));
      break;
    case "P":
      group.breaker.onPathChange(n(0));
      break;
    case "F":
      group.breaker.onForgedAck(n(0));
      break;
    case "T": {
      if (!task) throw new Error(`${cell}, line ${line}: no task was scheduled`);
      const due: ScheduledTask = task;
      task = null;
      group.breaker.runTask(n(0), due);
      break;
    }
    case "=": {
      const g = group.breaker;
      const l = g.limits();
      const own = group.flowLimits(1, n(0));
      states.add(g.state());
      verdicts.add(g.lastVerdict() ?? "-");
      expect(
        [
          g.state(),
          g.lastVerdict() ?? "-",
          show(g.minRttUs()),
          l.rateBps,
          show(l.maxInflightBytes),
          Number(l.bleachEct1),
          Number(g.isLimiting()),
          own.rateBps,
          show(own.maxInflightBytes),
          own.smallPacketPps,
          own.maxPps,
        ].join(" "),
        f.slice(1).join(" "),
      );
      break;
    }
    case "E":
      expect(
        String(
          Number(
            pacer.enqueue({
              token: n(0),
              payloadBytes: n(1),
              priority: f[2] as Priority,
              expiresAtUs: n(3),
            }),
          ),
        ),
        f[4]!,
      );
      break;
    case "D": {
      const d = pacer.pop(n(0), { rateBps: n(1), smallPacketPps: n(2), maxPps: n(3) });
      expect(
        `${show(d && d.token)} ${show(pacer.nextReleaseUs(n(0)))} ${pacer.expired}`,
        f.slice(4).join(" "),
      );
      break;
    }
    default:
      throw new Error(`line ${line}: unknown operation ${op}`);
  }
  if ("SALPFT".includes(op!)) {
    task = group.breaker.pollTask() ?? task;
  }
}

if (checks === 0) throw new Error("the trace contains no checks");
console.log(
  `conformant: ${checks} checks over ${line} lines; states ${[...states].sort().join(", ")}; ` +
    `verdicts ${[...verdicts].sort().join(", ")}`,
);
