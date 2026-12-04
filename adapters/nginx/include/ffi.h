#ifndef AURORA_FFI_H
#define AURORA_FFI_H

#include <stddef.h>
#include <stdint.h>

#define AURORA_ABI_VERSION 12
#define AURORA_MAX_HEADERS 64

#define AURORA_INGRESS_ALLOW 0
#define AURORA_INGRESS_RESPOND 1
#define AURORA_INGRESS_PENDING 2

#define AURORA_ASYNC_MAX_PENDING 4096U

#define AURORA_RESPOND_STATUS 0
#define AURORA_RESPOND_REDIRECT 1
#define AURORA_RESPOND_CACHE_HIT 2

#define AURORA_EGRESS_STAGE_HEAD 0
#define AURORA_EGRESS_STAGE_BODY 1

#define AURORA_EGRESS_PASSTHROUGH 0
#define AURORA_EGRESS_MUTATED 1

#define AURORA_EGRESS_IN_WEBSOCKET (1U << 0)
#define AURORA_EGRESS_IN_HAS_CONTENT_ENCODING (1U << 1)
#define AURORA_EGRESS_IN_HTTPS (1U << 2)

#define AURORA_HEADER_OP_SET 0
#define AURORA_HEADER_OP_ADD 1
#define AURORA_HEADER_OP_REMOVE 2

#define AURORA_INGRESS_FLAG_BODY (1U << 0)
#define AURORA_INGRESS_FLAG_BODY_SHA256 (1U << 1)
#define AURORA_INGRESS_FLAG_REQUIRE_CONTENT_LENGTH (1U << 2)
#define AURORA_INGRESS_FLAG_BODY_LIMIT (1U << 3)
#define AURORA_INGRESS_FLAG_BODY_FULL (1U << 4)
#define AURORA_INGRESS_IN_BODY_TRUNCATED (1U << 0)
#define AURORA_INGRESS_IN_HTTPS (1U << 1)
#define AURORA_INGRESS_IN_HTTP_VER_SHIFT 2U
#define AURORA_INGRESS_IN_HTTP_11 (1U << AURORA_INGRESS_IN_HTTP_VER_SHIFT)
#define AURORA_INGRESS_IN_HTTP_2 (2U << AURORA_INGRESS_IN_HTTP_VER_SHIFT)
#define AURORA_INGRESS_IN_HTTP_3 (3U << AURORA_INGRESS_IN_HTTP_VER_SHIFT)
#define AURORA_INGRESS_IN_CHUNKED (1U << 4)
#define AURORA_INGRESS_MAX_BODY_BYTES (32U * 1024U)

#define AURORA_TLS_VER_NONE 0U
#define AURORA_TLS_VER_LEGACY 1U
#define AURORA_TLS_VER_12 2U
#define AURORA_TLS_VER_13 3U
#define AURORA_TLS_ALPN_SHIFT 3U
#define AURORA_TLS_ALPN_NONE 0U
#define AURORA_TLS_ALPN_H1 1U
#define AURORA_TLS_ALPN_H2 2U
#define AURORA_TLS_ALPN_H3 3U
#define AURORA_TLS_ALPN_OTHER 4U
#define AURORA_TLS_FLAG_HAS_SNI (1U << 6)
#define AURORA_TLS_FLAG_HAS_GREASE (1U << 7)
#define AURORA_TLS_FLAG_HAS_PSK (1U << 8)
#define AURORA_TLS_FLAG_HAS_CERT_COMPRESS (1U << 9)
#define AURORA_TLS_FLAG_HAS_ALPS (1U << 10)
#define AURORA_TLS_FLAG_HAS_SESSION_TICKET (1U << 11)
#define AURORA_TLS_CIPHER_BUCKET_SHIFT 12U
#define AURORA_TLS_EXT_BUCKET_SHIFT 14U

#define AURORA_WIRE_PSEUDO_OTHER 0U
#define AURORA_WIRE_PSEUDO_MASP 1U
#define AURORA_WIRE_PSEUDO_MPAS 2U
#define AURORA_WIRE_PSEUDO_MSPA 3U
#define AURORA_WIRE_PSEUDO_MSAP 4U
#define AURORA_WIRE_PSEUDO_MAPS 5U
#define AURORA_WIRE_FLAG_ODD_SETTINGS (1U << 3)
#define AURORA_WIRE_FLAG_NO_RFC7540_PRIORITIES (1U << 4)
#define AURORA_WIRE_FLAG_OBSERVED (1U << 5)
#define AURORA_WIRE_INIT_WIN_SHIFT 8U
#define AURORA_WIRE_CONN_WIN_SHIFT 12U
#define AURORA_LOG_FLAG_GATEWAY_RESPONSE (1U << 0)
#define AURORA_LOG_FLAG_TLS (1U << 1)
#define AURORA_LOG_FLAGS_RETRY_SHIFT 8U
#define AURORA_LOG_FLAGS_RETRY_MAX 255U

typedef struct {
  uint64_t words[32];
} AuroraSha256Ctx;

#define AURORA_DEFAULT_MAX_COMPRESS_BYTES (2U * 1024U * 1024U)

typedef void *(*aurora_alloc_fn)(void *ctx, size_t len);

typedef struct {
  const uint8_t *name;
  const uint8_t *value;
  const uint8_t *lowcase_name;
  uint32_t       name_len;
  uint32_t       value_len;
  uint8_t        op;
  uint8_t        _pad[3];
} AuroraHeader;

typedef struct {
  aurora_alloc_fn     alloc_fn;
  void               *alloc_ctx;
  const AuroraHeader *in_headers;
  uint32_t            in_headers_count;
  uint32_t            in_flags;

  uint8_t             client_ip[16];
  const uint8_t      *host;
  size_t              host_len;
  const uint8_t      *path;
  size_t              path_len;
  const uint8_t      *method;
  size_t              method_len;
  const uint8_t      *query;
  size_t              query_len;
  uint64_t            content_length;
  const uint8_t      *req_body;
  size_t              req_body_len;
  const uint8_t      *req_body_sha256;
  uint64_t            now_unix_nanos;
  uint64_t            request_id;
  uint64_t            ja4;
  uint16_t            tls_traits;
  uint16_t            wire_traits;
  uint32_t            _pad_fp;
  uint64_t            resume_token;
} AuroraIngressInput;

typedef struct {
  uint32_t       action;
  uint32_t       respond_kind;
  uint32_t       plan_id;
  uint32_t       headers_count;
  uint64_t       generation;

  const uint8_t *target_upstream;
  size_t         target_upstream_len;
  const uint8_t *rewrite_uri;
  size_t         rewrite_path_len;
  size_t         rewrite_uri_len;

  uint32_t       respond_status;
  uint16_t       egress_flags;
  uint8_t        www_authenticate;
  uint8_t        _pad0;
  const uint8_t *content_type;
  size_t         content_type_len;
  const uint8_t *respond_body;
  size_t         respond_body_len;
  const uint8_t *location;
  size_t         location_len;

  AuroraHeader   headers[AURORA_MAX_HEADERS];
  uint64_t       pending_id;
} AuroraIngressOutcome;

typedef struct {
  uint64_t            generation;
  uint32_t            plan_id;
  uint16_t            upstream_status;
  uint8_t             stage;
  uint8_t             flags;

  const AuroraHeader *req_headers;
  const AuroraHeader *resp_headers;
  uint32_t            req_headers_count;
  uint32_t            resp_headers_count;

  const uint8_t      *host;
  size_t              host_len;
  const uint8_t      *path;
  size_t              path_len;
  const uint8_t      *method;
  size_t              method_len;

  const uint8_t      *content_type;
  size_t              content_type_len;
  size_t              content_length;
  const uint8_t      *accept_encoding;
  size_t              accept_encoding_len;

  const uint8_t      *body;
  size_t              body_len;
  void               *alloc_ctx;
  aurora_alloc_fn     alloc_fn;
  uint64_t            now_unix_nanos;
} AuroraEgressInput;

typedef struct {
  uint32_t       action;
  uint32_t       need_body_filter;
  uint32_t       max_compress_body_bytes;
  uint32_t       headers_count;
  AuroraHeader   headers[AURORA_MAX_HEADERS];
  uint8_t       *out_body;
  size_t         out_body_len;
} AuroraEgressOutcome;

typedef struct {
  uint32_t       plan_id;
  uint16_t       status;
  uint16_t       flags;
  uint64_t       duration_ns;
  uint64_t       bytes_in;
  uint64_t       bytes_out;
  const uint8_t *method;
  size_t         method_len;
  const uint8_t *host;
  size_t         host_len;
  const uint8_t *path;
  size_t         path_len;
  uint8_t        client_ip[16];
  uint64_t       request_id;
  uint64_t       ingress_time_nanos;
  uint64_t       upstream_duration_ns;
  uint64_t       gateway_duration_ns;
} AuroraLogInput;

#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L && defined(__LP64__)
_Static_assert(sizeof(AuroraHeader) == 40, "AuroraHeader ABI size mismatch");
_Static_assert(sizeof(AuroraSha256Ctx) == 256, "AuroraSha256Ctx ABI size mismatch");
_Static_assert(sizeof(AuroraIngressInput) == 184, "AuroraIngressInput ABI size mismatch");
_Static_assert(sizeof(AuroraIngressOutcome) == 2688, "AuroraIngressOutcome ABI size mismatch");
_Static_assert(sizeof(AuroraEgressInput) == 168, "AuroraEgressInput ABI size mismatch");
_Static_assert(sizeof(AuroraEgressOutcome) == 2592, "AuroraEgressOutcome ABI size mismatch");
_Static_assert(sizeof(AuroraLogInput) == 128, "AuroraLogInput ABI size mismatch");
_Static_assert(offsetof(AuroraIngressInput, req_body) == 120, "AuroraIngressInput req_body offset mismatch");
_Static_assert(offsetof(AuroraIngressInput, now_unix_nanos) == 144, "AuroraIngressInput offset mismatch");
_Static_assert(offsetof(AuroraIngressInput, request_id) == 152, "AuroraIngressInput request_id offset mismatch");
_Static_assert(offsetof(AuroraIngressInput, ja4) == 160, "AuroraIngressInput ja4 offset mismatch");
_Static_assert(offsetof(AuroraIngressInput, tls_traits) == 168, "AuroraIngressInput tls_traits offset mismatch");
_Static_assert(offsetof(AuroraIngressInput, wire_traits) == 170, "AuroraIngressInput wire_traits offset mismatch");
_Static_assert(offsetof(AuroraIngressInput, resume_token) == 176, "AuroraIngressInput resume_token offset mismatch");
_Static_assert(offsetof(AuroraIngressOutcome, headers) == 120, "AuroraIngressOutcome offset mismatch");
_Static_assert(offsetof(AuroraIngressOutcome, pending_id) == 2680, "AuroraIngressOutcome pending_id offset mismatch");
_Static_assert(offsetof(AuroraEgressInput, body) == 128, "AuroraEgressInput body offset mismatch");
_Static_assert(offsetof(AuroraEgressInput, now_unix_nanos) == 160, "AuroraEgressInput offset mismatch");
_Static_assert(offsetof(AuroraEgressOutcome, headers) == 16, "AuroraEgressOutcome headers offset mismatch");
_Static_assert(offsetof(AuroraEgressOutcome, out_body) == 2576, "AuroraEgressOutcome out_body offset mismatch");
_Static_assert(offsetof(AuroraLogInput, gateway_duration_ns) == 120, "AuroraLogInput offset mismatch");
#endif

uint32_t aurora_abi_version(void);
uint32_t aurora_master_init(uint32_t worker_count);
void     aurora_master_exit(void);
uint32_t aurora_process_init(uint32_t worker_id);
void     aurora_process_begin_shutdown(void);
void     aurora_process_exit(void);
void     aurora_policy_sync(void);
uint64_t aurora_policy_generation(void);

uint32_t aurora_shm_publish_bundle(uint64_t generation, const uint8_t *data, size_t len);

uint32_t aurora_ingress_body_policy(const uint8_t *host,
                                    size_t         host_len,
                                    const uint8_t *path,
                                    size_t         path_len,
                                    uint64_t      *out_max_sha256_bytes,
                                    uint64_t      *out_max_body_bytes);
void     aurora_sha256_init(AuroraSha256Ctx *ctx);
void     aurora_sha256_update(AuroraSha256Ctx *ctx, const uint8_t *data, size_t len);
void     aurora_sha256_finish(AuroraSha256Ctx *ctx, uint8_t out32[32]);
uint32_t aurora_phase_ingress(const AuroraIngressInput *in, AuroraIngressOutcome *out);
uint32_t aurora_phase_egress(const AuroraEgressInput *in, AuroraEgressOutcome *out);
uint32_t aurora_phase_log(const AuroraLogInput *in);

int32_t  aurora_async_eventfd(void);
uint32_t aurora_async_poll_ready(uint64_t *out_ids, uint32_t cap);
void     aurora_async_cancel(uint64_t pending_id);

void     aurora_in_flight_enter(void);
void     aurora_in_flight_leave(void);
uint64_t aurora_in_flight_count(void);

#endif
