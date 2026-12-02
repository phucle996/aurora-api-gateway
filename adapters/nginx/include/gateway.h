/*
 *                         +-----------+
 *                         | module.c  |  config, hooks, 50ms timer
 *                         +-----+-----+
 *                               |
 *          +--------------------+--------------------+
 *          v                    v                    v
 *   +-------------+      +-------------+      +-----------+
 *   |phase_ingress|      |phase_egress |      | phase_log |
 *   +------+------+      +------+------+      +-----+-----+
 *          |                    |                   |
 *          v                    v                   v
 *   aurora_phase_        aurora_phase_       aurora_phase_
 *     ingress()            egress()            log() / sync()
 *          \                    |                  /
 *           +-------------------+-----------------+
 *                               v
 *                         +-----------+
 *                         | bridge.c  |  r->pool, ctx [152B], headers, cleanup
 *                         +-----------+
 */

#ifndef AURORA_GATEWAY_H
#define AURORA_GATEWAY_H

#include <ngx_config.h>
#include <ngx_core.h>
#include <ngx_http.h>
#include <time.h>

#include "ffi.h"

static ngx_inline uint64_t aurora_monotonic_ns(void) {
  struct timespec ts;
  if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
    return 0;
  }
  return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

static ngx_inline uint64_t aurora_realtime_ns(void) {
  struct timespec ts;
  if (clock_gettime(CLOCK_REALTIME, &ts) != 0) {
    return 0;
  }
  return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

/* Keep heavy multi-kilobyte FFI stack frames out of pass-through fast paths. */
#if defined(__GNUC__) || defined(__clang__)
#define AURORA_NOINLINE __attribute__((noinline))
#define AURORA_LIKELY(x) __builtin_expect(!!(x), 1)
#define AURORA_UNLIKELY(x) __builtin_expect(!!(x), 0)
#else
#define AURORA_NOINLINE
#define AURORA_LIKELY(x) (x)
#define AURORA_UNLIKELY(x) (x)
#endif

typedef struct {
  ngx_flag_t enabled;
  ngx_str_t  default_upstream;
} ngx_http_gateway_loc_conf_t;

/*
 * Per-request state anchored on r->pool so early aborts, subrequests, and
 * cross-phase metadata survive without heap allocations or global tables.
 */
typedef struct {
  ngx_flag_t  ingress_done;
  ngx_flag_t  ingress_responded;
  ngx_flag_t  in_flight_active;
  ngx_flag_t  need_body_filter;
  ngx_flag_t  headers_delayed;
  ngx_flag_t  body_done;
  ngx_flag_t  capture_body_prefix;
  ngx_flag_t  body_prefix_truncated;
  ngx_flag_t  capture_body_sha256;
  ngx_flag_t  has_body_sha256;
  ngx_flag_t  sha256_aborted;
  ngx_flag_t  body_read_done;
  ngx_flag_t  body_wait_pending;

  uint32_t    plan_id;
  uint16_t    egress_flags;
  uint64_t    generation;
  uint64_t    request_id;
  uint64_t    ingress_time_nanos;

  uint32_t    compression_algo;
  uint32_t    max_compress_body_bytes;

  uint8_t    *body_prefix;
  size_t      body_prefix_len;
  size_t      body_prefix_cap;
  uint64_t    max_sha256_bytes;
  uint64_t    sha256_bytes_seen;
  AuroraSha256Ctx sha256_ctx;
  uint8_t     body_sha256[32];

  ngx_str_t   upstream_target;
  ngx_chain_t *buffered_head;
  ngx_chain_t *buffered_tail;
  size_t      buffered_bytes;

  uint64_t    start_ns;
  uint64_t    gateway_ns;
} ngx_http_gateway_ctx_t;

extern ngx_module_t                    ngx_http_gateway_module;
extern ngx_http_output_header_filter_pt ngx_http_next_header_filter;
extern ngx_http_output_body_filter_pt   ngx_http_next_body_filter;
extern ngx_http_request_body_filter_pt  ngx_http_next_request_body_filter;

/* Bridge primitives shared across phase translation units (bridge.c) */
void                    ngx_http_gateway_sync_clock(void);
uint64_t                ngx_http_gateway_mono_to_unix_ns(uint64_t mono_ns);
void                   *ngx_http_gateway_pool_alloc(void *alloc_ctx, size_t len);
ngx_http_gateway_ctx_t *ngx_http_gateway_ensure_ctx(ngx_http_request_t *r);
ngx_str_t               ngx_http_gateway_extract_host(const ngx_http_request_t *r);
void                    ngx_http_gateway_collect_headers(ngx_pool_t *pool,
                                                         const ngx_list_t *list,
                                                         AuroraHeader *stack_out,
                                                         uint32_t stack_cap,
                                                         const AuroraHeader **out_ptr,
                                                         uint32_t *out_count);
void                    ngx_http_gateway_apply_header_mutations(ngx_pool_t *pool,
                                                                 ngx_list_t *list,
                                                                 const AuroraHeader *hdrs,
                                                                 uint32_t count);
void                    ngx_http_gateway_apply_response_header_mutations(ngx_http_request_t *r,
                                                                          const AuroraHeader *hdrs,
                                                                          uint32_t count);

/* Phase 1: Ingress access checks, optional body prefix filter, & upstream variable (phase_ingress.c) */
ngx_int_t ngx_http_gateway_ingress_handler(ngx_http_request_t *r);
ngx_int_t ngx_http_gateway_request_body_filter(ngx_http_request_t *r, ngx_chain_t *in);
ngx_int_t ngx_http_gateway_variable_upstream(ngx_http_request_t *r,
                                             ngx_http_variable_value_t *v,
                                             uintptr_t data);

/* Phase 2: Egress header/body filters (phase_egress.c) */
ngx_int_t ngx_http_gateway_header_filter(ngx_http_request_t *r);
ngx_int_t ngx_http_gateway_body_filter(ngx_http_request_t *r, ngx_chain_t *in);

/* Phase 3 & background worker policy sync (phase_log.c) */
ngx_int_t ngx_http_gateway_log_handler(ngx_http_request_t *r);
void      ngx_http_gateway_policy_sync_timer_handler(ngx_event_t *ev);

#endif
