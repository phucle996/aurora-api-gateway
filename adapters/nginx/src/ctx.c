#include "gateway.h"

#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L && defined(__LP64__)
_Static_assert(offsetof(ngx_http_gateway_ctx_t, req_body) == 64,
               "Hot ctx fields must fit inside a single 64-byte cache line");
_Static_assert(sizeof(ngx_http_gateway_ctx_t) == 88,
               "ngx_http_gateway_ctx_t size regression");
#endif

static uint64_t g_mono_to_unix_delta = 0;
static uint64_t g_clock_min_mono     = 0;
static uint8_t  g_clock_synced       = 0;
static uint64_t g_req_seq            = 0;

uint64_t ngx_http_gateway_next_request_id(void) {
  uint64_t w = ((uint64_t)(uint16_t)ngx_worker ^ 0x517cc1b727220a95ULL);
  w          = (w << 17) | (w >> (64 - 17));
  uint64_t z = (++g_req_seq) + w + 0x9e3779b97f4a7c15ULL;
  z          = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9ULL;
  z          = (z ^ (z >> 27)) * 0x94d049bb133111ebULL;
  return z ^ (z >> 31);
}

AURORA_COLD void ngx_http_gateway_sync_clock(void) {
  uint64_t rt = aurora_realtime_ns();
  uint64_t mt = aurora_monotonic_ns();
  if (rt != 0ULL) {
    g_mono_to_unix_delta = rt - mt;
    g_clock_min_mono     = (mt > rt) ? (mt - rt) : 0ULL;
    g_clock_synced       = 1;
  }
}

uint64_t ngx_http_gateway_mono_to_unix_ns(uint64_t mono_ns) {
  if (AURORA_UNLIKELY(g_clock_synced == 0)) {
    ngx_http_gateway_sync_clock();
  }
  if (AURORA_UNLIKELY(mono_ns < g_clock_min_mono)) {
    return 0ULL;
  }
  return mono_ns + g_mono_to_unix_delta;
}

void *ngx_http_gateway_pool_alloc(void *alloc_ctx, size_t len) {
  if (AURORA_UNLIKELY(alloc_ctx == NULL || len == 0)) {
    return NULL;
  }
  return ngx_pnalloc((ngx_pool_t *)alloc_ctx, len);
}

static void pool_cleanup_handler(void *data) {
  ngx_http_gateway_ctx_t *ctx = data;
  if (AURORA_UNLIKELY(ctx == NULL)) {
    return;
  }
  if (AURORA_UNLIKELY(ctx->state_flags & (AURORA_CTX_ASYNC_PENDING | AURORA_CTX_ASYNC_READY))) {
    ctx->state_flags &= (uint16_t)~(AURORA_CTX_ASYNC_PENDING | AURORA_CTX_ASYNC_READY);
    if (ctx->pending_id != 0ULL) {
      ngx_http_gateway_async_cancel(ctx->pending_id);
      ctx->pending_id = 0ULL;
    }
  }
  if (ctx->state_flags & AURORA_CTX_IN_FLIGHT) {
    ctx->state_flags &= (uint16_t)~AURORA_CTX_IN_FLIGHT;
    aurora_in_flight_leave();
  }
}

static AURORA_COLD ngx_http_gateway_ctx_t *alloc_gateway_ctx(ngx_http_request_t *r) {
  ngx_http_gateway_ctx_t *ctx = ngx_pcalloc(r->pool, sizeof(ngx_http_gateway_ctx_t));
  if (AURORA_UNLIKELY(ctx == NULL)) {
    return NULL;
  }

  ngx_pool_cleanup_t *cln = ngx_pool_cleanup_add(r->pool, 0);
  if (AURORA_UNLIKELY(cln == NULL)) {
    return NULL;
  }
  cln->handler = pool_cleanup_handler;
  cln->data    = ctx;

  ctx->plan_id  = UINT32_MAX;
  ctx->start_ns = aurora_monotonic_ns();
  ngx_http_set_ctx(r, ctx, ngx_http_gateway_module);
  return ctx;
}

ngx_http_gateway_ctx_t *ngx_http_gateway_ensure_ctx(ngx_http_request_t *r) {
  ngx_http_gateway_ctx_t *ctx = ngx_http_get_module_ctx(r, ngx_http_gateway_module);
  if (AURORA_LIKELY(ctx != NULL)) {
    return ctx;
  }
  return alloc_gateway_ctx(r);
}

AURORA_COLD aurora_req_body_t *ngx_http_gateway_ensure_req_body(ngx_http_request_t *r,
                                                                ngx_http_gateway_ctx_t *ctx) {
  if (ctx->req_body != NULL) {
    return ctx->req_body;
  }
  aurora_req_body_t *rb = ngx_pcalloc(r->pool, sizeof(aurora_req_body_t));
  if (AURORA_UNLIKELY(rb == NULL)) {
    return NULL;
  }
  ctx->req_body = rb;
  return rb;
}

AURORA_COLD aurora_egress_buf_t *ngx_http_gateway_ensure_egress_buf(ngx_http_request_t *r,
                                                                    ngx_http_gateway_ctx_t *ctx) {
  if (ctx->egress_buf != NULL) {
    return ctx->egress_buf;
  }
  aurora_egress_buf_t *eb = ngx_pcalloc(r->pool, sizeof(aurora_egress_buf_t));
  if (AURORA_UNLIKELY(eb == NULL)) {
    return NULL;
  }
  ctx->egress_buf = eb;
  return eb;
}

ngx_str_t ngx_http_gateway_extract_host(const ngx_http_request_t *r) {
  if (AURORA_LIKELY(r->headers_in.server.len > 0)) {
    return r->headers_in.server;
  }
  if (r->headers_in.host != NULL) {
    return r->headers_in.host->value;
  }
  ngx_str_t empty = {0, NULL};
  return empty;
}

void ngx_http_gateway_extract_ip16(const ngx_connection_t *c, uint8_t out[16]) {
  if (AURORA_UNLIKELY(c == NULL || c->sockaddr == NULL)) {
    ngx_memzero(out, 16);
    return;
  }
  if (AURORA_LIKELY(c->sockaddr->sa_family == AF_INET)) {
    const struct sockaddr_in *sin = (const struct sockaddr_in *)c->sockaddr;
    ngx_memzero(out, 10);
    out[10] = 0xffU;
    out[11] = 0xffU;
    ngx_memcpy(out + 12, &sin->sin_addr, 4);
    return;
  }
#if (NGX_HAVE_INET6)
  if (c->sockaddr->sa_family == AF_INET6) {
    const struct sockaddr_in6 *sin6 = (const struct sockaddr_in6 *)c->sockaddr;
    ngx_memcpy(out, &sin6->sin6_addr, 16);
    return;
  }
#endif
  ngx_memzero(out, 16);
}
