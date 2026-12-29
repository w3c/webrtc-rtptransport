/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright 2026 The Stormbreaker Authors
 *
 * Drives the C ABI with a 100 Mbps flood into a 10 Mbps, 50 ms path with 500 ms of buffer.
 */
#include <assert.h>
#include <stdio.h>
#include <string.h>

#include "stormbreaker.h"

#define WIRE 1248
#define IN_FLIGHT 4096

int main(void) {
  static struct {
    uint64_t due, sent;
    bool lost;
  } ring[IN_FLIGHT];
  unsigned head = 0, tail = 0;
  uint64_t free_at = 0, next_send = 0, clamped_at = 0;

  assert(sizeof(stormbreaker_limits) == 40);
  assert(stormbreaker_group_flow_limits(NULL, 1, 0) == NULL);
  assert(!stormbreaker_group_add_flow(NULL, 1, 0));
  stormbreaker_group_free(NULL);

  stormbreaker_group* g = stormbreaker_group_new(1, 1);
  for (uint64_t f = 1; f <= STORMBREAKER_MAX_FLOWS; f++) {
    assert(stormbreaker_group_add_flow(g, f, 0));
  }
  assert(!stormbreaker_group_add_flow(g, 1000, 0));
  for (uint64_t f = 2; f <= STORMBREAKER_MAX_FLOWS; f++) stormbreaker_group_remove_flow(g, f);
  assert(stormbreaker_group_next_task_us(g) == UINT64_MAX);

  uint64_t outstanding = 0;
  for (uint64_t now = 0; now < 5000000; now += 100) {
    while (head != tail && ring[head].due <= now) {
      if (ring[head].lost) {
        stormbreaker_group_on_loss(g, ring[head].sent, WIRE);
      } else {
        stormbreaker_group_on_ack(g, now, ring[head].sent, WIRE, false, false);
      }
      outstanding -= WIRE;
      head = (head + 1) % IN_FLIGHT;
    }
    if (stormbreaker_group_next_task_us(g) <= now) assert(stormbreaker_group_run_task(g, now));
    const stormbreaker_limits* l = stormbreaker_group_flow_limits(g, 1, now);
    if (now >= next_send && outstanding < l->max_inflight_bytes && (tail + 1) % IN_FLIGHT != head) {
      uint64_t rate = l->rate_bps < 100000000 ? l->rate_bps : 100000000;
      next_send = now + WIRE * 8000000ull / rate;
      stormbreaker_group_on_send(g, 1, now, WIRE);
      bool lost = free_at > now + 500000;
      if (!lost) free_at = (free_at > now ? free_at : now) + 1000;
      ring[tail].due = free_at + 50000;
      ring[tail].sent = now;
      ring[tail].lost = lost;
      tail = (tail + 1) % IN_FLIGHT;
      outstanding += WIRE;
    }
    if (clamped_at == 0 && stormbreaker_group_state(g) == STORMBREAKER_CLAMPED) clamped_at = now;
  }
  assert(clamped_at > 0 && clamped_at < 3000000);
  assert(stormbreaker_group_is_limiting(g));
  uint64_t rate = stormbreaker_group_flow_limits(g, 1, 5000000)->rate_bps;
  assert(rate > 2000000 && rate < 8000000);
  stormbreaker_group_on_forged_ack(g, 5000000);
  assert(stormbreaker_group_flow_limits(g, 1, 5000000)->rate_bps == 64000);
  stormbreaker_group_free(g);
  printf("C ABI: flood clamped after %.2f s to %.2f Mbps\n", clamped_at / 1e6, rate / 1e6);
  return 0;
}
