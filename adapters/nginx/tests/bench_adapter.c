/*
 * Tier-1 C Adapter Microbenchmark Harness (adapters/nginx/tests/bench_adapter.c)
 *
 * Links directly against the compiled NGINX dynamic module object files
 * (module.o, ctx.o, headers.o, phase_ingress.o, phase_egress.o, phase_log.o) and
 * NGINX core pool/list/string/buf primitives so timings reflect exact
 * emitted instructions without virtual-NIC or TCP noise.
 *
 * Build modes:
 *   -DBENCH_STUB_FFI : binds noop C FFI stubs (isolates pure C adapter cost)
 *   (default)        : binds real release libaurora_ffi.a (end-to-end C + Rust)
 */

#define _GNU_SOURCE
#include <malloc.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <x86intrin.h>

#include "gateway.h"
#include "shm_bundle_encode.h"

/* Minimal NGINX host globals satisfied directly for standalone linking. */
volatile ngx_msec_t   ngx_current_msec = 1700000000000ULL;
ngx_uint_t            ngx_pagesize     = 4096;
volatile ngx_cycle_t *ngx_cycle        = NULL;
sig_atomic_t          ngx_terminate    = 0;
ngx_uint_t            ngx_exiting      = 0;
ngx_uint_t           ngx_worker       = 0;
ngx_rbtree_t         ngx_event_timer_rbtree;
ngx_module_t         ngx_core_module;
ngx_module_t         ngx_http_core_module;
static ngx_time_t    bench_cached_time_val = {1700000000, 0, 0};
volatile ngx_time_t *ngx_cached_time       = &bench_cached_time_val;

ngx_http_output_header_filter_pt ngx_http_top_header_filter       = NULL;
ngx_http_output_body_filter_pt   ngx_http_top_body_filter         = NULL;
ngx_http_request_body_filter_pt  ngx_http_top_request_body_filter = NULL;

ngx_int_t ngx_http_read_client_request_body(ngx_http_request_t *r,
                                            ngx_http_client_body_handler_pt post_handler) {
  if (post_handler != NULL) {
    post_handler(r);
  }
  return NGX_OK;
}

void ngx_http_core_run_phases(ngx_http_request_t *r) {
  (void)r;
}

void *ngx_alloc(size_t size, ngx_log_t *log) {
  (void)log;
  return malloc(size);
}

void *ngx_memalign(size_t alignment, size_t size, ngx_log_t *log) {
  void *p = NULL;
  (void)log;
  if (posix_memalign(&p, alignment, size) != 0) {
    return NULL;
  }
  return p;
}

void ngx_log_error_core(ngx_uint_t level, ngx_log_t *log, ngx_err_t err, const char *fmt, ...) {
  (void)level;
  (void)log;
  (void)err;
  (void)fmt;
}

void *ngx_array_push(ngx_array_t *a) {
  (void)a;
  return NULL;
}

char *ngx_conf_set_flag_slot(ngx_conf_t *cf, ngx_command_t *cmd, void *conf) {
  (void)cf;
  (void)cmd;
  (void)conf;
  return NGX_CONF_OK;
}

char *ngx_conf_set_str_slot(ngx_conf_t *cf, ngx_command_t *cmd, void *conf) {
  (void)cf;
  (void)cmd;
  (void)conf;
  return NGX_CONF_OK;
}

ngx_http_variable_t *ngx_http_add_variable(ngx_conf_t *cf, ngx_str_t *name, ngx_uint_t flags) {
  (void)cf;
  (void)name;
  (void)flags;
  return NULL;
}

void ngx_rbtree_insert(ngx_rbtree_t *tree, ngx_rbtree_node_t *node) {
  (void)tree;
  (void)node;
}

void ngx_rbtree_delete(ngx_rbtree_t *tree, ngx_rbtree_node_t *node) {
  (void)tree;
  (void)node;
}

ngx_int_t ngx_http_send_header(ngx_http_request_t *r) {
  r->header_sent = 1;
  return NGX_OK;
}

ngx_int_t ngx_http_output_filter(ngx_http_request_t *r, ngx_chain_t *in) {
  (void)r;
  (void)in;
  return NGX_OK;
}

ngx_int_t ngx_http_send_special(ngx_http_request_t *r, ngx_uint_t flags) {
  (void)r;
  (void)flags;
  return NGX_OK;
}

void ngx_http_finalize_request(ngx_http_request_t *r, ngx_int_t rc) {
  r->done = 1;
  (void)rc;
}

static ngx_int_t noop_next_header_filter(ngx_http_request_t *r) {
  (void)r;
  return NGX_OK;
}

static ngx_int_t noop_next_body_filter(ngx_http_request_t *r, ngx_chain_t *in) {
  (void)r;
  (void)in;
  return NGX_OK;
}

#ifdef BENCH_STUB_FFI
uint32_t aurora_abi_version(void) { return AURORA_ABI_VERSION; }
uint32_t aurora_master_init(uint32_t worker_count) { (void)worker_count; return 0; }
void     aurora_master_exit(void) {}
uint32_t aurora_process_init(uint32_t worker_id) { (void)worker_id; return 0; }
void     aurora_process_begin_shutdown(void) {}
void     aurora_process_exit(void) {}
void     aurora_policy_sync(void) {}
uint64_t aurora_policy_generation(void) { return 77; }
uint32_t aurora_shm_publish_bundle(uint64_t g, const uint8_t *d, size_t l) { (void)g; (void)d; (void)l; return 0; }
uint32_t aurora_ingress_body_policy(const uint8_t *h, size_t hl, const uint8_t *p, size_t pl, uint64_t *m, uint64_t *b) {
  (void)h; (void)hl; (void)p; (void)pl;
  if (m != NULL) { *m = 0; }
  if (b != NULL) { *b = 0; }
  return 0;
}
void     aurora_sha256_init(AuroraSha256Ctx *ctx) { (void)ctx; }
void     aurora_sha256_update(AuroraSha256Ctx *ctx, const uint8_t *d, size_t l) { (void)ctx; (void)d; (void)l; }
void     aurora_sha256_finish(AuroraSha256Ctx *ctx, uint8_t out32[32]) { (void)ctx; memset(out32, 0, 32); }
uint32_t aurora_phase_ingress(const AuroraIngressInput *in, AuroraIngressOutcome *out) {
  (void)in;
  memset(out, 0, sizeof(*out));
  out->action     = AURORA_INGRESS_ALLOW;
  out->generation = 77;
  out->plan_id    = 0;
  return 0;
}
uint32_t aurora_phase_egress(const AuroraEgressInput *in, AuroraEgressOutcome *out) {
  (void)in;
  memset(out, 0, sizeof(*out));
  out->action = AURORA_EGRESS_PASSTHROUGH;
  return 0;
}
uint32_t aurora_phase_log(const AuroraLogInput *in) { (void)in; return 0; }
void     aurora_in_flight_enter(void) {}
void     aurora_in_flight_leave(void) {}
uint64_t aurora_in_flight_count(void) { return 0; }
#endif

static inline uint64_t now_ns(void) {
  struct timespec ts;
  clock_gettime(CLOCK_MONOTONIC_RAW, &ts);
  return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

static void reset_req_pool(ngx_pool_t *pool) {
  /*
   * ngx_reset_pool reclaims p->d.last without clearing pool->cleanup; invoke and
   * unlink cleanups first so ngx_pool_cleanup_t nodes cannot recycle into a cycle.
   */
  for (ngx_pool_cleanup_t *c = pool->cleanup; c != NULL; c = c->next) {
    if (c->handler != NULL) {
      c->handler(c->data);
    }
  }
  pool->cleanup = NULL;
  ngx_reset_pool(pool);
}

static void populate_request(ngx_http_request_t *r,
                             ngx_pool_t *pool,
                             ngx_connection_t *c,
                             void **loc_conf,
                             void **ctx_arr,
                             const char *path_str,
                             size_t header_count) {
  static u_char host_buf[]   = "bench.local";
  static u_char method_buf[] = "GET";
  static u_char ct_buf[]     = "application/json";
  static u_char ae_buf[]     = "gzip";
  static u_char hdr_vals[]   = "aurora-bench-header-value-0123456789";

  memset(r, 0, sizeof(*r));
  memset(ctx_arr, 0, sizeof(void *) * 2);
  r->pool     = pool;
  r->connection = c;
  r->main     = r;
  r->loc_conf = loc_conf;
  r->ctx      = ctx_arr;

  r->uri.data         = (u_char *)path_str;
  r->uri.len          = strlen(path_str);
  r->method_name.data = method_buf;
  r->method_name.len  = 3;
  r->request_length   = 256;
  r->headers_in.server.data       = host_buf;
  r->headers_in.server.len        = sizeof(host_buf) - 1;
  r->headers_in.content_length_n  = -1;

  ngx_list_init(&r->headers_in.headers, pool, 64, sizeof(ngx_table_elt_t));
  ngx_list_init(&r->headers_out.headers, pool, 16, sizeof(ngx_table_elt_t));

  for (size_t i = 0; i < header_count; i++) {
    ngx_table_elt_t *h = ngx_list_push(&r->headers_in.headers);
    h->hash            = 1;
    u_char *k          = ngx_pnalloc(pool, 16);
    snprintf((char *)k, 16, "x-hdr-%02u", (unsigned)(i & 63U));
    h->key.data     = k;
    h->key.len      = 8;
    h->value.data   = hdr_vals;
    h->value.len    = 16;
    h->lowcase_key  = k;
  }

  static ngx_table_elt_t ae_hdr;
  memset(&ae_hdr, 0, sizeof(ae_hdr));
  ae_hdr.hash                    = 1;
  ngx_str_set(&ae_hdr.key, "Accept-Encoding");
  ae_hdr.value.data              = ae_buf;
  ae_hdr.value.len               = 4;
  r->headers_in.accept_encoding  = &ae_hdr;

  r->headers_out.status           = 200;
  r->headers_out.content_type.data = ct_buf;
  r->headers_out.content_type.len  = sizeof(ct_buf) - 1;
  r->headers_out.content_length_n = 256;
}

static void print_row(const char *name, uint64_t iters, uint64_t dt_ns, uint64_t dt_cycles, size_t heap_delta) {
  double ns_op  = (double)dt_ns / (double)iters;
  double cyc_op = (double)dt_cycles / (double)iters;
  printf("| %-46s | %10lu | %8.2f ns | %9.1f | %6zu B |\n", name, iters, ns_op, cyc_op, heap_delta);
}

int main(void) {
  cpu_set_t set;
  CPU_ZERO(&set);
  CPU_SET(0, &set);
  sched_setaffinity(0, sizeof(set), &set);

  ngx_http_gateway_module.ctx_index = 0;
  ngx_http_next_header_filter       = noop_next_header_filter;
  ngx_http_next_body_filter         = noop_next_body_filter;

  ngx_log_t        log;
  ngx_cycle_t      cycle;
  ngx_connection_t conn;
  memset(&log, 0, sizeof(log));
  memset(&cycle, 0, sizeof(cycle));
  memset(&conn, 0, sizeof(conn));
  cycle.log            = &log;
  ngx_cycle            = &cycle;
  static u_char ip[]   = "127.0.0.1";
  conn.addr_text.data  = ip;
  conn.addr_text.len   = sizeof(ip) - 1;
  conn.sent            = 512;

#ifndef BENCH_STUB_FFI
  unlink("/dev/shm/aurora_bundle.shm");
  if (aurora_process_init(0) != 0) {
    fprintf(stderr, "aurora_process_init failed\n");
    return 1;
  }
  uint8_t           bundle_raw[4096];
  aurora_test_buf_t tb;
  aurora_tb_init(&tb, bundle_raw, sizeof(bundle_raw));
  aurora_tb_begin_bundle(&tb, 77);

  aurora_tb_u64(&tb, 1);
  aurora_tb_plugin(&tb, "hm0", "header_mutation", "{\"set_headers\":{\"x-gateway\":\"aurora-v5\"}}");

  aurora_tb_u64(&tb, 2);
  aurora_tb_plugin(
      &tb,
      "rhm0",
      "response_header_mutation",
      "{\"remove_headers\":[],\"set_headers\":{\"x-served-by\":\"aurora-v5\"},\"append_headers\":{},\"set_if_missing\":{}}");
  aurora_tb_plugin(
      &tb,
      "comp1",
      "response_compression",
      "{\"algorithms\":[\"gzip\"],\"min_length_bytes\":64,\"gzip_level\":6,\"brotli_level\":2,\"zstd_level\":1,\"zstd_dict\":null,\"content_types\":[\"application/json\"]}");

  aurora_tb_u64(&tb, 0);

  const uint16_t    allow_in[] = {0};
  const uint16_t    allow_eg[] = {0, 1};
  const char *const up_a[]     = {"up-a"};
  aurora_tb_u64(&tb, 2);
  aurora_tb_route(&tb, "pass-route", "*", "/pass", NULL, 0, NULL, 0, up_a, 1, 2U * 1024U * 1024U);
  aurora_tb_route(&tb, "allow-route", "*", "/allow", allow_in, 1, allow_eg, 2, up_a, 1, 2U * 1024U * 1024U);

  size_t bundle_len = aurora_tb_finish_bundle(&tb);
  if (bundle_len == 0 || aurora_shm_publish_bundle(77, bundle_raw, bundle_len) != 0) {
    fprintf(stderr, "aurora_shm_publish_bundle failed\n");
    return 1;
  }
  aurora_policy_sync();
  if (aurora_policy_generation() != 77) {
    fprintf(stderr, "aurora_policy_sync failed (gen=%lu)\n", (unsigned long)aurora_policy_generation());
    return 1;
  }
#endif

  ngx_http_gateway_loc_conf_t lcf_off = {0, ngx_null_string};
  ngx_http_gateway_loc_conf_t lcf_on  = {1, ngx_string("live_pool")};
  void                       *loc_off[2] = {&lcf_off, NULL};
  void                       *loc_on[2]  = {&lcf_on, NULL};
  void                       *ctx_arr[2] = {NULL, NULL};

  ngx_pool_t        *pool = ngx_create_pool(65536, &log);
  ngx_http_request_t r;

  printf("| Benchmark Case (%s) | Iterations | Time / op | Cycles/op | Heap Delta |\n",
#ifdef BENCH_STUB_FFI
         "Pure C Stub"
#else
         "Real Rust FFI"
#endif
  );
  printf("|---|---:|---:|---:|---:|\n");

  /* 1. Fast-path guards (0B stack probe) */
  populate_request(&r, pool, &conn, loc_off, ctx_arr, "/pass/ping", 8);
  volatile ngx_int_t sink = 0;
  uint64_t t0, t1, c0, c1;

  for (int w = 0; w < 10000; w++) {
    sink ^= ngx_http_gateway_header_filter(&r);
    sink ^= ngx_http_gateway_ingress_handler(&r);
  }

  struct mallinfo2 m0 = mallinfo2();
  c0 = __rdtsc();
  t0 = now_ns();
  for (uint64_t i = 0; i < 2000000ULL; i++) {
    sink ^= ngx_http_gateway_header_filter(&r);
  }
  t1 = now_ns();
  c1 = __rdtsc();
  struct mallinfo2 m1 = mallinfo2();
  print_row("header_filter fast-skip (gateway off)", 2000000ULL, t1 - t0, c1 - c0, m1.uordblks - m0.uordblks);

  c0 = __rdtsc();
  t0 = now_ns();
  for (uint64_t i = 0; i < 2000000ULL; i++) {
    sink ^= ngx_http_gateway_ingress_handler(&r);
  }
  t1 = now_ns();
  c1 = __rdtsc();
  print_row("ingress_handler fast-skip (gateway off)", 2000000ULL, t1 - t0, c1 - c0, 0);

  static u_char       body_payload[512];
  ngx_buf_t           chunk_buf;
  ngx_chain_t         chunk_chain;
  ngx_http_gateway_ctx_t passthrough_ctx;
  memset(&passthrough_ctx, 0, sizeof(passthrough_ctx));
  memset(body_payload, 'A', sizeof(body_payload));
  memset(&chunk_buf, 0, sizeof(chunk_buf));
  chunk_buf.pos      = body_payload;
  chunk_buf.last     = body_payload + sizeof(body_payload);
  chunk_buf.memory   = 1;
  chunk_buf.last_buf = 1;
  chunk_chain.buf    = &chunk_buf;
  chunk_chain.next   = NULL;

  populate_request(&r, pool, &conn, loc_on, ctx_arr, "/pass/ping", 0);
  ctx_arr[0] = &passthrough_ctx;
  c0 = __rdtsc();
  t0 = now_ns();
  for (uint64_t i = 0; i < 2000000ULL; i++) {
    sink ^= ngx_http_gateway_body_filter(&r, &chunk_chain);
  }
  t1 = now_ns();
  c1 = __rdtsc();
  print_row("body_filter streaming passthrough (!need_body)", 2000000ULL, t1 - t0, c1 - c0, 0);

  /* 2. Header collection scaling N = 8, 32, 64 */
  const size_t        n_hdrs[] = {8, 32, 64};
  AuroraHeader        marshaled[AURORA_MAX_HEADERS];
  const AuroraHeader *mptr = marshaled;
  uint32_t            mcnt = 0;
  for (size_t idx = 0; idx < 3; idx++) {
    reset_req_pool(pool);
    populate_request(&r, pool, &conn, loc_on, ctx_arr, "/pass/ping", n_hdrs[idx]);
    c0 = __rdtsc();
    t0 = now_ns();
    for (uint64_t i = 0; i < 1000000ULL; i++) {
      ngx_http_gateway_collect_headers(
          pool, &r.headers_in.headers, marshaled, AURORA_MAX_HEADERS, &mptr, &mcnt);
    }
    t1 = now_ns();
    c1 = __rdtsc();
    char label[64];
    snprintf(label, sizeof(label), "collect_headers (N=%zu)", n_hdrs[idx]);
    print_row(label, 1000000ULL, t1 - t0, c1 - c0, 0);
  }

  /* 3. apply_header_mutations (K=4 SET mutations across N headers) */
  AuroraHeader muts[4];
  memset(muts, 0, sizeof(muts));
  for (int k = 0; k < 4; k++) {
    muts[k].name     = (const uint8_t *)"x-gateway";
    muts[k].name_len = 9;
    muts[k].value    = (const uint8_t *)"aurora-v5";
    muts[k].value_len = 9;
    muts[k].op       = AURORA_HEADER_OP_SET;
  }
  for (size_t idx = 0; idx < 3; idx++) {
    reset_req_pool(pool);
    populate_request(&r, pool, &conn, loc_on, ctx_arr, "/pass/ping", n_hdrs[idx]);
    m0 = mallinfo2();
    c0 = __rdtsc();
    t0 = now_ns();
    for (uint64_t i = 0; i < 200000ULL; i++) {
      if ((i & 63ULL) == 0) {
        reset_req_pool(pool);
        ngx_list_init(&r.headers_in.headers, pool, 64, sizeof(ngx_table_elt_t));
        for (size_t j = 0; j < n_hdrs[idx]; j++) {
          ngx_table_elt_t *h = ngx_list_push(&r.headers_in.headers);
          h->hash            = 1;
          h->key.data        = (u_char *)"x-hdr-xx";
          h->key.len         = 8;
        }
      }
      ngx_http_gateway_apply_header_mutations(pool, &r.headers_in.headers, muts, 4);
    }
    t1 = now_ns();
    c1 = __rdtsc();
    m1 = mallinfo2();
    char label[64];
    snprintf(label, sizeof(label), "apply_header_mutations (K=4 SET, N=%zu)", n_hdrs[idx]);
    print_row(label, 200000ULL, t1 - t0, c1 - c0, m1.uordblks - m0.uordblks);
  }

  /* 4. Harness baseline (reset_req_pool + populate_request) + Full 3-phase request cycle */
  uint64_t setup_iters = 50000ULL;
  uint64_t setup_ns    = 0;
  uint64_t setup_cyc   = 0;
  c0 = __rdtsc();
  t0 = now_ns();
  for (uint64_t i = 0; i < setup_iters; i++) {
    reset_req_pool(pool);
    populate_request(&r, pool, &conn, loc_on, ctx_arr, "/pass/ping", 8);
  }
  t1        = now_ns();
  c1        = __rdtsc();
  setup_ns  = t1 - t0;
  setup_cyc = c1 - c0;
  print_row("harness baseline (reset_pool + setup, N=8)", setup_iters, setup_ns, setup_cyc, 0);

  const char *routes[2] = {"/pass/ping", "/allow/hello"};
#ifndef BENCH_STUB_FFI
  const char *rnames[2] = {
      "full 3-phase net (0-plugin Rust FFI, N=8)",
      "full 3-phase net (hm + rhm + gzip 512B, N=8)"
  };
#endif
  for (int ridx = 0; ridx < 2; ridx++) {
#ifdef BENCH_STUB_FFI
    if (ridx == 1) {
      break;
    }
    const char *lbl = "full 3-phase net (pure C + stub FFI, N=8)";
#else
    const char *lbl = rnames[ridx];
#endif
    uint64_t iters = 50000ULL;
    reset_req_pool(pool);
    m0 = mallinfo2();
    c0 = __rdtsc();
    t0 = now_ns();
    for (uint64_t i = 0; i < iters; i++) {
      reset_req_pool(pool);
      populate_request(&r, pool, &conn, loc_on, ctx_arr, routes[ridx], 8);
      sink ^= ngx_http_gateway_ingress_handler(&r);
      sink ^= ngx_http_gateway_header_filter(&r);
      if (ridx == 1) {
        sink ^= ngx_http_gateway_body_filter(&r, &chunk_chain);
      }
      sink ^= ngx_http_gateway_log_handler(&r);
    }
    t1 = now_ns();
    c1 = __rdtsc();
    m1 = mallinfo2();
    uint64_t net_ns  = ((t1 - t0) > setup_ns) ? ((t1 - t0) - setup_ns) : 0;
    uint64_t net_cyc = ((c1 - c0) > setup_cyc) ? ((c1 - c0) - setup_cyc) : 0;
    print_row(lbl, iters, net_ns, net_cyc, m1.uordblks - m0.uordblks);
  }

  reset_req_pool(pool);
  ngx_destroy_pool(pool);
#ifndef BENCH_STUB_FFI
  aurora_process_exit();
  unlink("/dev/shm/aurora_bundle.shm");
#endif
  return sink == 0x12345678 ? 1 : 0;
}
