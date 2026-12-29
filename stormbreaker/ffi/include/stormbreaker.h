/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright 2026 The Stormbreaker Authors
 *
 * Stormbreaker: a congestion circuit breaker beneath application-supplied congestion control.
 *
 * A group is one breaker shared by all transports of a (site, network interface) pair. The library
 * has no clock, sockets, or threads. All times are microseconds from one monotonic clock.
 *
 * Calling pattern, on one thread per group:
 *   1. Report every send, acknowledgement, and loss.
 *   2. After any call, schedule stormbreaker_group_run_task() for
 *      stormbreaker_group_next_task_us().
 *   3. Before every send, apply stormbreaker_group_flow_limits().
 *
 * Only stormbreaker_group_new() allocates. Every function accepts a null group.
 */
#ifndef STORMBREAKER_H_
#define STORMBREAKER_H_

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Flows that one group accepts. */
#define STORMBREAKER_MAX_FLOWS 64

typedef struct stormbreaker_group stormbreaker_group;

typedef struct stormbreaker_limits {
  /* Wire-rate ceiling in bits per second. */
  uint64_t rate_bps;
  /* Bytes-in-flight ceiling, or UINT64_MAX for none. */
  uint64_t max_inflight_bytes;
  /* Ceiling on datagrams with a payload below 300 bytes, per second. */
  uint64_t small_packet_pps;
  /* Ceiling on all datagrams, per second. */
  uint64_t max_pps;
  /* Send Not-ECT instead of ECT(1). */
  bool bleach_ect1;
} stormbreaker_limits;

enum {
  STORMBREAKER_OPEN = 0,
  STORMBREAKER_PROBING = 1,
  STORMBREAKER_CLAMPED = 2,
  STORMBREAKER_BLEACHED = 3,
  STORMBREAKER_BLACKHOLE = 4
};

/* `site` identifies the registrable domain and `interface_id` the local network interface. Never
 * returns null. */
stormbreaker_group* stormbreaker_group_new(uint64_t site, uint64_t interface_id);
void stormbreaker_group_free(stormbreaker_group* group);

/* Returns false if the group is full. The transport must then be refused. */
bool stormbreaker_group_add_flow(stormbreaker_group* group, uint64_t flow, uint64_t now_us);
/* Congestion state stays with the group, so reconnecting does not clear it. */
void stormbreaker_group_remove_flow(stormbreaker_group* group, uint64_t flow);

/* `wire_bytes` is the payload plus 48 bytes of IP, UDP, and QUIC headers. */
void stormbreaker_group_on_send(stormbreaker_group* group, uint64_t flow, uint64_t now_us,
                                uint64_t wire_bytes);
void stormbreaker_group_on_ack(stormbreaker_group* group, uint64_t now_us, uint64_t sent_at_us,
                               uint64_t wire_bytes, bool ect1, bool ce);
void stormbreaker_group_on_loss(stormbreaker_group* group, uint64_t sent_at_us,
                                uint64_t wire_bytes);
void stormbreaker_group_on_path_change(stormbreaker_group* group, uint64_t now_us);
/* The peer acknowledged a packet number that the transport had skipped. */
void stormbreaker_group_on_forged_ack(stormbreaker_group* group, uint64_t now_us);

/* When to call stormbreaker_group_run_task() next, or UINT64_MAX for never. */
uint64_t stormbreaker_group_next_task_us(const stormbreaker_group* group);
/* Runs the task if it is due, and returns whether it ran. */
bool stormbreaker_group_run_task(stormbreaker_group* group, uint64_t now_us);

/* The result stays valid until the next call with this group. Null only for a null group. */
const stormbreaker_limits* stormbreaker_group_flow_limits(stormbreaker_group* group, uint64_t flow,
                                                          uint64_t now_us);
/* One of the STORMBREAKER_* states. Do not expose it to the application, which could calibrate an
 * attack against it. */
uint32_t stormbreaker_group_state(const stormbreaker_group* group);
bool stormbreaker_group_is_limiting(const stormbreaker_group* group);

#ifdef __cplusplus
}
#endif

#endif /* STORMBREAKER_H_ */
