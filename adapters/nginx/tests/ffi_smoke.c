#include "../include/ffi.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

_Static_assert(sizeof(AuroraHeader) == 40, "AuroraHeader ABI mismatch");
_Static_assert(sizeof(AuroraSha256Ctx) == 256, "AuroraSha256Ctx ABI mismatch");
_Static_assert(sizeof(AuroraIngressInput) == 168, "AuroraIngressInput ABI mismatch");
_Static_assert(sizeof(AuroraIngressOutcome) == 2696, "AuroraIngressOutcome ABI mismatch");
_Static_assert(sizeof(AuroraEgressInput) == 216, "AuroraEgressInput ABI mismatch");
_Static_assert(sizeof(AuroraEgressOutcome) == 2600, "AuroraEgressOutcome ABI mismatch");
_Static_assert(sizeof(AuroraLogInput) == 136, "AuroraLogInput ABI mismatch");
_Static_assert(offsetof(AuroraIngressInput, req_body) == 136, "ingress req_body offset mismatch");
_Static_assert(offsetof(AuroraIngressInput, req_body_sha256) == 152, "ingress req_body_sha256 offset mismatch");
_Static_assert(offsetof(AuroraIngressInput, now_unix_nanos) == 160, "ingress now_unix_nanos offset mismatch");
_Static_assert(offsetof(AuroraIngressOutcome, request_id) == 56, "request_id offset mismatch");
_Static_assert(offsetof(AuroraIngressOutcome, ingress_time_nanos) == 64, "ingress_time_nanos offset mismatch");
_Static_assert(offsetof(AuroraIngressOutcome, headers) == 136, "ingress headers offset mismatch");
_Static_assert(offsetof(AuroraEgressInput, body) == 168, "egress body offset mismatch");
_Static_assert(offsetof(AuroraEgressInput, now_unix_nanos) == 208, "egress now_unix_nanos offset mismatch");
_Static_assert(offsetof(AuroraEgressOutcome, headers) == 24, "egress headers offset mismatch");
_Static_assert(offsetof(AuroraLogInput, request_id) == 104, "log request_id offset mismatch");
_Static_assert(offsetof(AuroraLogInput, ingress_time_nanos) == 112, "log ingress_time_nanos offset mismatch");
_Static_assert(offsetof(AuroraLogInput, upstream_duration_ns) == 120, "log upstream_duration_ns offset mismatch");
_Static_assert(offsetof(AuroraLogInput, gateway_duration_ns) == 128, "log gateway_duration_ns offset mismatch");

static void *smoke_alloc(void *ctx, size_t len) {
  (void)ctx;
  return calloc(1, len ? len : 1);
}

int main(void) {
  unlink("/dev/shm/aurora_bundle.shm");

  assert(aurora_abi_version() == AURORA_ABI_VERSION);
  assert(aurora_process_init(0) == 0);

  const char *bundle =
      "{"
      "\"version\":5,"
      "\"generation\":99,"
      "\"etps\":[],"
      "\"ingress_plugins\":["
      "  {\"id\":\"hm0\",\"kind\":\"header_mutation\",\"config\":{\"set_headers\":{\"x-smoke\":\"v5\"}}},"
      "  {\"id\":\"term1\",\"kind\":\"request_termination\",\"config\":{\"status_code\":403,\"content_type\":\"text/plain\",\"body\":\"denied\",\"headers\":{}}}"
      "],"
      "\"egress_plugins\":["
      "  {\"id\":\"rhm0\",\"kind\":\"response_header_mutation\",\"config\":{\"remove_headers\":[],\"set_headers\":{\"x-served-by\":\"aurora-v5\"},\"append_headers\":{},\"set_if_missing\":{}}},"
      "  {\"id\":\"comp1\",\"kind\":\"response_compression\",\"config\":{\"algorithms\":[\"gzip\"],\"min_length_bytes\":64,\"gzip_level\":6,\"brotli_level\":2,\"zstd_level\":1,\"zstd_dict\":null,\"content_types\":[\"application/json\",\"text/\"]}}"
      "],"
      "\"background_plugins\":[],"
      "\"routes\":["
      "  {\"host\":\"*\",\"path_prefix\":\"/ok\",\"ingress_ids\":[0],\"egress_ids\":[0,1],\"upstreams\":[\"up-a\"]},"
      "  {\"host\":\"*\",\"path_prefix\":\"/deny\",\"ingress_ids\":[1],\"egress_ids\":[],\"upstreams\":[]}"
      "]"
      "}";

  assert(aurora_shm_publish_bundle(99, (const uint8_t *)bundle, strlen(bundle)) == 0);
  aurora_policy_sync();
  assert(aurora_policy_generation() == 99);

  /* Phase 1 ALLOW */
  AuroraIngressInput in;
  AuroraIngressOutcome out;
  memset(&in, 0, sizeof(in));
  in.alloc_fn      = smoke_alloc;
  in.client_ip     = (const uint8_t *)"127.0.0.1";
  in.client_ip_len = 9;
  in.host          = (const uint8_t *)"demo.local";
  in.host_len      = 10;
  in.path          = (const uint8_t *)"/ok";
  in.path_len      = 3;
  in.method        = (const uint8_t *)"GET";
  in.method_len    = 3;
  in.is_https      = 1;

  assert(aurora_phase_ingress(&in, &out) == 0);
  assert(out.action == AURORA_INGRESS_ALLOW);
  assert(out.plan_id == 0);
  assert(out.request_id != 0);
  assert(out.ingress_time_nanos != 0);
  assert(out.headers_count >= 2);
  uint64_t saved_req_id = out.request_id;
  uint64_t saved_ingress_ns = out.ingress_time_nanos;
  int saw_req_id_hdr = 0;
  for (uint32_t i = 0; i < out.headers_count; i++) {
    if (out.headers[i].name_len == 12 &&
        memcmp(out.headers[i].name, "x-request-id", 12) == 0 &&
        out.headers[i].value_len == 32) {
      saw_req_id_hdr = 1;
    }
  }
  assert(saw_req_id_hdr == 1);

  /* Phase 1 RESPOND */
  in.path     = (const uint8_t *)"/deny";
  in.path_len = 5;
  assert(aurora_phase_ingress(&in, &out) == 0);
  assert(out.action == AURORA_INGRESS_RESPOND);
  assert(out.respond_status == 403);
  for (uint32_t i = 0; i < out.headers_count; i++) {
    assert(!(out.headers[i].name_len == 14 && strncasecmp((const char *)out.headers[i].name, "content-length", 14) == 0));
    assert(!(out.headers[i].name_len == 12 && strncasecmp((const char *)out.headers[i].name, "content-type", 12) == 0));
  }

  /* Phase 2 Egress HEAD + BODY */
  AuroraEgressInput  ein;
  AuroraEgressOutcome eout;
  memset(&ein, 0, sizeof(ein));
  const char *raw_body = "{\"hello\":\"aurora v5 compressed response body payload repeated repeated aurora v5 compressed response body payload\"}";
  ein.stage               = AURORA_EGRESS_STAGE_HEAD;
  ein.plan_id             = 0;
  ein.generation          = 99;
  ein.upstream_status     = 200;
  ein.host                = (const uint8_t *)"demo.local";
  ein.host_len            = 10;
  ein.path                = (const uint8_t *)"/ok";
  ein.path_len            = 3;
  ein.method              = (const uint8_t *)"GET";
  ein.method_len          = 3;
  ein.content_type        = (const uint8_t *)"application/json";
  ein.content_type_len    = 16;
  ein.content_length      = strlen(raw_body);
  ein.accept_encoding     = (const uint8_t *)"gzip";
  ein.accept_encoding_len = 4;
  ein.alloc_fn            = smoke_alloc;

  assert(aurora_phase_egress(&ein, &eout) == 0);
  assert(eout.action == AURORA_EGRESS_MUTATED);
  assert(eout.need_body_filter == 1);

  ein.stage            = AURORA_EGRESS_STAGE_BODY;
  ein.body             = (const uint8_t *)raw_body;
  ein.body_len         = strlen(raw_body);
  ein.compression_algo = eout.compression_algo;
  assert(aurora_phase_egress(&ein, &eout) == 0);
  assert(eout.action == AURORA_EGRESS_MUTATED);
  assert(eout.out_body != NULL && eout.out_body_len > 0 && eout.out_body_len < strlen(raw_body));
  for (uint32_t i = 0; i < eout.headers_count; i++) {
    assert(!(eout.headers[i].name_len == 14 && strncasecmp((const char *)eout.headers[i].name, "content-length", 14) == 0));
  }

  /* Phase 3 Log */
  aurora_in_flight_enter();
  assert(aurora_in_flight_count() == 1);
  aurora_in_flight_leave();
  assert(aurora_in_flight_count() == 0);

  AuroraLogInput lin;
  memset(&lin, 0, sizeof(lin));
  lin.generation           = 99;
  lin.plan_id              = 0;
  lin.status               = 200;
  lin.flags                = 0;
  lin.duration_ns          = 500000;
  lin.upstream_duration_ns = 350000;
  lin.gateway_duration_ns  = 150000;
  lin.bytes_in             = 100;
  lin.bytes_out            = eout.out_body_len;
  lin.method               = (const uint8_t *)"GET";
  lin.method_len           = 3;
  lin.host                 = (const uint8_t *)"demo.local";
  lin.host_len             = 10;
  lin.path                 = (const uint8_t *)"/ok";
  lin.path_len             = 3;
  lin.client_ip            = (const uint8_t *)"127.0.0.1";
  lin.client_ip_len        = 9;
  lin.request_id           = saved_req_id;
  lin.ingress_time_nanos   = saved_ingress_ns;
  assert(aurora_phase_log(&lin) == 0);

  aurora_process_exit();
  unlink("/dev/shm/aurora_bundle.shm");
  printf("ffi_smoke_v5 PASS\n");
  return 0;
}
