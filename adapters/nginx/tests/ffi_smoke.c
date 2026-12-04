#include "../include/ffi.h"
#include "shm_bundle_encode.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

_Static_assert(sizeof(AuroraHeader) == 40, "AuroraHeader ABI mismatch");
_Static_assert(sizeof(AuroraSha256Ctx) == 256, "AuroraSha256Ctx ABI mismatch");
_Static_assert(sizeof(AuroraIngressInput) == 176, "AuroraIngressInput ABI mismatch");
_Static_assert(sizeof(AuroraIngressOutcome) == 2680, "AuroraIngressOutcome ABI mismatch");
_Static_assert(sizeof(AuroraEgressInput) == 168, "AuroraEgressInput ABI mismatch");
_Static_assert(sizeof(AuroraEgressOutcome) == 2592, "AuroraEgressOutcome ABI mismatch");
_Static_assert(sizeof(AuroraLogInput) == 128, "AuroraLogInput ABI mismatch");
_Static_assert(offsetof(AuroraIngressInput, req_body) == 120, "ingress req_body offset mismatch");
_Static_assert(offsetof(AuroraIngressInput, req_body_sha256) == 136, "ingress req_body_sha256 offset mismatch");
_Static_assert(offsetof(AuroraIngressInput, now_unix_nanos) == 144, "ingress now_unix_nanos offset mismatch");
_Static_assert(offsetof(AuroraIngressInput, request_id) == 152, "ingress request_id offset mismatch");
_Static_assert(offsetof(AuroraIngressInput, ja4) == 160, "ingress ja4 offset mismatch");
_Static_assert(offsetof(AuroraIngressInput, tls_traits) == 168, "ingress tls_traits offset mismatch");
_Static_assert(offsetof(AuroraIngressInput, wire_traits) == 170, "ingress wire_traits offset mismatch");
_Static_assert(offsetof(AuroraIngressOutcome, headers) == 120, "ingress headers offset mismatch");
_Static_assert(offsetof(AuroraEgressInput, body) == 128, "egress body offset mismatch");
_Static_assert(offsetof(AuroraEgressInput, now_unix_nanos) == 160, "egress now_unix_nanos offset mismatch");
_Static_assert(offsetof(AuroraEgressOutcome, headers) == 16, "egress headers offset mismatch");
_Static_assert(offsetof(AuroraEgressOutcome, out_body) == 2576, "egress out_body offset mismatch");
_Static_assert(offsetof(AuroraLogInput, request_id) == 96, "log request_id offset mismatch");
_Static_assert(offsetof(AuroraLogInput, ingress_time_nanos) == 104, "log ingress_time_nanos offset mismatch");
_Static_assert(offsetof(AuroraLogInput, upstream_duration_ns) == 112, "log upstream_duration_ns offset mismatch");
_Static_assert(offsetof(AuroraLogInput, gateway_duration_ns) == 120, "log gateway_duration_ns offset mismatch");

static void *smoke_alloc(void *ctx, size_t len) {
  (void)ctx;
  return calloc(1, len ? len : 1);
}

int main(void) {
  unlink("/dev/shm/aurora_bundle.shm");

  assert(aurora_abi_version() == AURORA_ABI_VERSION);
  assert(aurora_process_init(0) == 0);

  uint8_t           bundle_raw[4096];
  aurora_test_buf_t tb;
  aurora_tb_init(&tb, bundle_raw, sizeof(bundle_raw));
  aurora_tb_begin_bundle(&tb, 99);

  aurora_tb_u64(&tb, 2);
  aurora_tb_plugin(&tb, "hm0", "header_mutation", "{\"set_headers\":{\"x-smoke\":\"v6\"}}");
  aurora_tb_plugin(
      &tb,
      "term1",
      "request_termination",
      "{\"status_code\":403,\"content_type\":\"text/plain\",\"body\":\"denied\",\"headers\":{}}");

  aurora_tb_u64(&tb, 2);
  aurora_tb_plugin(
      &tb,
      "rhm0",
      "response_header_mutation",
      "{\"remove_headers\":[],\"set_headers\":{\"x-served-by\":\"aurora-v6\"},\"append_headers\":{},\"set_if_missing\":{}}");
  aurora_tb_plugin(
      &tb,
      "comp1",
      "response_compression",
      "{\"algorithms\":[\"gzip\"],\"min_length_bytes\":64,\"gzip_level\":6,\"brotli_level\":2,\"zstd_level\":1,\"zstd_dict\":null,\"content_types\":[\"application/json\",\"text/\"]}");

  aurora_tb_u64(&tb, 0);

  const uint16_t    ok_in[]   = {0};
  const uint16_t    ok_eg[]   = {0, 1};
  const char *const ok_up[]   = {"up-a"};
  const uint16_t    deny_in[] = {1};
  aurora_tb_u64(&tb, 2);
  aurora_tb_route(&tb, "ok-route", "*", "/ok", ok_in, 1, ok_eg, 2, ok_up, 1, 2U * 1024U * 1024U);
  aurora_tb_route(&tb, "deny-route", "*", "/deny", deny_in, 1, NULL, 0, NULL, 0, 2U * 1024U * 1024U);

  size_t bundle_len = aurora_tb_finish_bundle(&tb);
  assert(bundle_len > 0);
  assert(aurora_shm_publish_bundle(99, bundle_raw, bundle_len) == 0);
  aurora_policy_sync();
  assert(aurora_policy_generation() == 99);

  AuroraIngressInput   in;
  AuroraIngressOutcome out;
  memset(&in, 0, sizeof(in));
  in.alloc_fn      = smoke_alloc;
  in.in_flags      = AURORA_INGRESS_IN_HTTPS;
  in.client_ip[10] = 0xff;
  in.client_ip[11] = 0xff;
  in.client_ip[12] = 127;
  in.client_ip[15] = 1;
  in.host          = (const uint8_t *)"demo.local";
  in.host_len      = 10;
  in.path          = (const uint8_t *)"/ok";
  in.path_len      = 3;
  in.method        = (const uint8_t *)"GET";
  in.method_len    = 3;

  uint64_t saved_req_id     = 0xfeedfacecafebeefULL;
  uint64_t saved_ingress_ns = 1750000123456789012ULL;
  in.now_unix_nanos         = saved_ingress_ns;
  in.request_id             = saved_req_id;

  assert(aurora_phase_ingress(&in, &out) == 0);
  assert(out.action == AURORA_INGRESS_ALLOW);
  assert(out.plan_id == 0);
  assert(out.headers_count >= 2);
  int      saw_req_id_hdr   = 0;
  for (uint32_t i = 0; i < out.headers_count; i++) {
    if (out.headers[i].name_len == 12
        && memcmp(out.headers[i].name, "x-request-id", 12) == 0
        && out.headers[i].value_len == 32) {
      saw_req_id_hdr = 1;
    }
  }
  assert(saw_req_id_hdr == 1);

  in.path     = (const uint8_t *)"/deny";
  in.path_len = 5;
  assert(aurora_phase_ingress(&in, &out) == 0);
  assert(out.action == AURORA_INGRESS_RESPOND);
  assert(out.respond_status == 403);
  for (uint32_t i = 0; i < out.headers_count; i++) {
    assert(!(out.headers[i].name_len == 14
             && strncasecmp((const char *)out.headers[i].name, "content-length", 14) == 0));
    assert(!(out.headers[i].name_len == 12
             && strncasecmp((const char *)out.headers[i].name, "content-type", 12) == 0));
  }

  AuroraEgressInput   ein;
  AuroraEgressOutcome eout;
  memset(&ein, 0, sizeof(ein));
  const char *raw_body =
      "{\"hello\":\"aurora v6 compressed response body payload repeated repeated aurora v6 compressed response body payload\"}";
  ein.generation          = 99;
  ein.plan_id             = 0;
  ein.upstream_status     = 200;
  ein.stage               = AURORA_EGRESS_STAGE_HEAD;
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

  ein.stage    = AURORA_EGRESS_STAGE_BODY;
  ein.body     = (const uint8_t *)raw_body;
  ein.body_len = strlen(raw_body);
  assert(aurora_phase_egress(&ein, &eout) == 0);
  assert(eout.action == AURORA_EGRESS_MUTATED);
  assert(eout.out_body != NULL && eout.out_body_len > 0 && eout.out_body_len < strlen(raw_body));
  for (uint32_t i = 0; i < eout.headers_count; i++) {
    assert(!(eout.headers[i].name_len == 14
             && strncasecmp((const char *)eout.headers[i].name, "content-length", 14) == 0));
  }

  aurora_in_flight_enter();
  assert(aurora_in_flight_count() == 1);
  aurora_in_flight_leave();
  assert(aurora_in_flight_count() == 0);

  AuroraLogInput lin;
  memset(&lin, 0, sizeof(lin));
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
  lin.client_ip[10]        = 0xff;
  lin.client_ip[11]        = 0xff;
  lin.client_ip[12]        = 127;
  lin.client_ip[15]        = 1;
  lin.request_id           = saved_req_id;
  lin.ingress_time_nanos   = saved_ingress_ns;
  assert(aurora_phase_log(&lin) == 0);

  aurora_process_exit();
  unlink("/dev/shm/aurora_bundle.shm");
  printf("ffi_smoke_v9 PASS\n");
  return 0;
}
