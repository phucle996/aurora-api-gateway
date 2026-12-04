#ifndef AURORA_GATEWAY_H
#define AURORA_GATEWAY_H

#include <ngx_config.h>
#include <ngx_core.h>
#include <ngx_http.h>
#include <time.h>

#include "ffi.h"

#if defined(__GNUC__) || defined(__clang__)
#define AURORA_NOINLINE __attribute__((noinline))
#define AURORA_COLD __attribute__((cold, noinline))
#define AURORA_LIKELY(x) __builtin_expect(!!(x), 1)
#define AURORA_UNLIKELY(x) __builtin_expect(!!(x), 0)
#else
#define AURORA_NOINLINE
#define AURORA_COLD
#define AURORA_LIKELY(x) (x)
#define AURORA_UNLIKELY(x) (x)
#endif

#define AURORA_NS_PER_SEC 1000000000ULL
#define AURORA_MAX_TIMESPEC_SEC ((UINT64_MAX - 999999999ULL) / AURORA_NS_PER_SEC)

static ngx_inline uint64_t aurora_timespec_to_ns(const struct timespec *ts) {
  if (AURORA_UNLIKELY(ts->tv_sec < 0 || ts->tv_nsec < 0)) {
    return 0ULL;
  }
  uint64_t sec = (uint64_t)ts->tv_sec;
  if (AURORA_UNLIKELY(sec > AURORA_MAX_TIMESPEC_SEC)) {
    return UINT64_MAX;
  }
  return sec * AURORA_NS_PER_SEC + (uint64_t)ts->tv_nsec;
}

static ngx_inline uint64_t aurora_monotonic_ns(void) {
  struct timespec ts;
  if (AURORA_UNLIKELY(clock_gettime(CLOCK_MONOTONIC, &ts) != 0)) {
    return 0ULL;
  }
  return aurora_timespec_to_ns(&ts);
}

static ngx_inline uint64_t aurora_realtime_ns(void) {
  struct timespec ts;
  if (AURORA_UNLIKELY(clock_gettime(CLOCK_REALTIME, &ts) != 0)) {
    return 0ULL;
  }
  return aurora_timespec_to_ns(&ts);
}

static ngx_inline void aurora_add_elapsed_ns(uint64_t *acc, uint64_t t0) {
  uint64_t t1 = aurora_monotonic_ns();
  if (AURORA_LIKELY(t1 > t0)) {
    uint64_t dt = t1 - t0;
    *acc        = (*acc > UINT64_MAX - dt) ? UINT64_MAX : (*acc + dt);
  }
}

#define AURORA_CTX_INGRESS_DONE      ((uint16_t)(1U << 0))
#define AURORA_CTX_INGRESS_RESPONDED ((uint16_t)(1U << 1))
#define AURORA_CTX_IN_FLIGHT         ((uint16_t)(1U << 2))
#define AURORA_CTX_HEADERS_DELAYED   ((uint16_t)(1U << 3))
#define AURORA_CTX_BODY_DONE         ((uint16_t)(1U << 4))
#define AURORA_CTX_BODY_READ_DONE    ((uint16_t)(1U << 5))
#define AURORA_CTX_BODY_WAIT_PENDING ((uint16_t)(1U << 6))
#define AURORA_CTX_BODY_NEED_PREFIX  ((uint16_t)(1U << 7))
#define AURORA_CTX_BODY_NEED_FULL    ((uint16_t)(1U << 8))
#define AURORA_CTX_ASYNC_PENDING     ((uint16_t)(1U << 9))
#define AURORA_CTX_ASYNC_READY       ((uint16_t)(1U << 10))
#define AURORA_CTX_HDRS_SPLIT        ((uint16_t)(1U << 11))

#define AURORA_BODY_CAPTURE_SHA256   ((uint8_t)(1U << 0))
#define AURORA_BODY_HAS_SHA256       ((uint8_t)(1U << 1))
#define AURORA_BODY_SHA256_ABORTED   ((uint8_t)(1U << 2))
#define AURORA_BODY_ENFORCE_LIMIT    ((uint8_t)(1U << 3))
#define AURORA_BODY_LIMIT_EXCEEDED   ((uint8_t)(1U << 4))

typedef struct {
  ngx_flag_t enabled;
  ngx_str_t  default_upstream;
} ngx_http_gateway_loc_conf_t;

typedef struct {
  uint64_t        max_body_bytes;
  uint64_t        body_bytes_seen;
  uint64_t        max_sha256_bytes;
  uint64_t        sha256_bytes_seen;
  AuroraSha256Ctx sha256_ctx;
  uint8_t         sha256[32];
  uint8_t         flags;
} aurora_req_body_t;

typedef struct {
  ngx_chain_t *head;
  ngx_chain_t *tail;
  size_t       buffered_bytes;
  uint32_t     max_compress_body_bytes;
} aurora_egress_buf_t;

typedef struct {
  uint64_t             generation;
  uint64_t             request_id;
  uint64_t             ingress_time_nanos;
  uint64_t             start_ns;
  uint64_t             gateway_ns;
  ngx_str_t            upstream_target;
  uint32_t             plan_id;
  uint16_t             egress_flags;
  uint16_t             state_flags;
  aurora_req_body_t   *req_body;
  aurora_egress_buf_t *egress_buf;
  uint64_t             pending_id;
} ngx_http_gateway_ctx_t;

extern ngx_module_t                    ngx_http_gateway_module;
extern ngx_http_output_header_filter_pt ngx_http_next_header_filter;
extern ngx_http_output_body_filter_pt   ngx_http_next_body_filter;
extern ngx_http_request_body_filter_pt  ngx_http_next_request_body_filter;

void                    ngx_http_gateway_sync_clock(void);
uint64_t                ngx_http_gateway_mono_to_unix_ns(uint64_t mono_ns);
uint64_t                ngx_http_gateway_next_request_id(void);
uint16_t                ngx_http_gateway_read_wire_traits(const ngx_http_request_t *r);
#if (NGX_HTTP_SSL) && defined(AURORA_NGX_FINGERPRINT) && defined(SSL_CLIENT_HELLO_SUCCESS)
void                    ngx_http_gateway_capture_client_hello(ngx_connection_t *c,
                                                              ngx_ssl_conn_t *ssl_conn);
#endif
void                   *ngx_http_gateway_pool_alloc(void *alloc_ctx, size_t len);
ngx_http_gateway_ctx_t *ngx_http_gateway_ensure_ctx(ngx_http_request_t *r);
aurora_req_body_t      *ngx_http_gateway_ensure_req_body(ngx_http_request_t *r,
                                                         ngx_http_gateway_ctx_t *ctx);
aurora_egress_buf_t    *ngx_http_gateway_ensure_egress_buf(ngx_http_request_t *r,
                                                           ngx_http_gateway_ctx_t *ctx);
ngx_str_t               ngx_http_gateway_extract_host(const ngx_http_request_t *r);
void                    ngx_http_gateway_extract_ip16(const ngx_connection_t *c, uint8_t out[16]);

void ngx_http_gateway_collect_headers(ngx_pool_t *pool,
                                      const ngx_list_t *list,
                                      AuroraHeader *stack_out,
                                      uint32_t stack_cap,
                                      const AuroraHeader **out_ptr,
                                      uint32_t *out_count);
void ngx_http_gateway_apply_header_mutations(ngx_http_request_t *r,
                                             const AuroraHeader *hdrs,
                                             uint32_t count);
void ngx_http_gateway_apply_response_header_mutations(ngx_http_request_t *r,
                                                      const AuroraHeader *hdrs,
                                                      uint32_t count);

ngx_int_t ngx_http_gateway_async_init(ngx_cycle_t *cycle, int32_t efd);
void      ngx_http_gateway_async_exit(void);
void      ngx_http_gateway_async_cancel(uint64_t pending_id);

ngx_int_t ngx_http_gateway_ingress_handler(ngx_http_request_t *r);
ngx_int_t ngx_http_gateway_request_body_filter(ngx_http_request_t *r, ngx_chain_t *in);
ngx_int_t ngx_http_gateway_variable_upstream(ngx_http_request_t *r,
                                             ngx_http_variable_value_t *v,
                                             uintptr_t data);

ngx_int_t ngx_http_gateway_header_filter(ngx_http_request_t *r);
ngx_int_t ngx_http_gateway_body_filter(ngx_http_request_t *r, ngx_chain_t *in);

ngx_int_t ngx_http_gateway_log_handler(ngx_http_request_t *r);

#endif
