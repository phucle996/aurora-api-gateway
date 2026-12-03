#ifndef AURORA_FFI_H
#define AURORA_FFI_H

#include <stddef.h>
#include <stdint.h>

#define AURORA_ABI_VERSION 5
#define AURORA_MAX_HEADERS 64

#define AURORA_INGRESS_ALLOW 0
#define AURORA_INGRESS_RESPOND 1

#define AURORA_RESPOND_STATUS 0
#define AURORA_RESPOND_REDIRECT 1
#define AURORA_RESPOND_CACHE_HIT 2

#define AURORA_EGRESS_STAGE_HEAD 0
#define AURORA_EGRESS_STAGE_BODY 1

#define AURORA_EGRESS_PASSTHROUGH 0
#define AURORA_EGRESS_MUTATED 1

#define AURORA_COMP_NONE 0
#define AURORA_COMP_ZSTD 1
#define AURORA_COMP_BR 2
#define AURORA_COMP_GZIP 3

#define AURORA_HEADER_OP_SET 0
#define AURORA_HEADER_OP_ADD 1
#define AURORA_HEADER_OP_REMOVE 2

#define AURORA_INGRESS_FLAG_BODY (1U << 0)
#define AURORA_INGRESS_FLAG_BODY_SHA256 (1U << 1)
#define AURORA_INGRESS_IN_BODY_TRUNCATED (1U << 0)
#define AURORA_INGRESS_MAX_BODY_BYTES (32U * 1024U)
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

  const uint8_t      *client_ip;
  size_t              client_ip_len;
  const uint8_t      *host;
  size_t              host_len;
  const uint8_t      *path;
  size_t              path_len;
  const uint8_t      *method;
  size_t              method_len;
  const uint8_t      *query;
  size_t              query_len;
  uint64_t            content_length;
  uint64_t            header_length;
  uint32_t            is_https;
  uint32_t            is_websocket;
  const uint8_t      *req_body;
  size_t              req_body_len;
  const uint8_t      *req_body_sha256;
  uint64_t            now_unix_nanos;
} AuroraIngressInput;

typedef struct {
  uint32_t       action;
  uint32_t       respond_kind;
  uint32_t       plan_id;
  uint16_t       egress_flags;
  uint16_t       _pad0;
  uint64_t       generation;

  const uint8_t *target_upstream;
  size_t         target_upstream_len;
  const uint8_t *rewrite_uri;
  size_t         rewrite_uri_len;
  uint64_t       request_id;
  uint64_t       ingress_time_nanos;

  uint32_t       respond_status;
  uint32_t       www_authenticate;
  const uint8_t *content_type;
  size_t         content_type_len;
  const uint8_t *respond_body;
  size_t         respond_body_len;
  const uint8_t *location;
  size_t         location_len;

  uint32_t       headers_count;
  uint32_t       _pad1;
  AuroraHeader   headers[AURORA_MAX_HEADERS];
} AuroraIngressOutcome;

typedef struct {
  uint32_t            stage;
  uint32_t            plan_id;
  uint64_t            generation;
  uint32_t            upstream_status;
  uint32_t            is_websocket;
  uint32_t            has_content_encoding;
  uint32_t            _pad0;

  const AuroraHeader *req_headers;
  uint32_t            req_headers_count;
  uint32_t            _pad1;
  const AuroraHeader *resp_headers;
  uint32_t            resp_headers_count;
  uint32_t            _pad2;

  const uint8_t      *host;
  size_t              host_len;
  const uint8_t      *path;
  size_t              path_len;
  const uint8_t      *method;
  size_t              method_len;
  const uint8_t      *query;
  size_t              query_len;

  const uint8_t      *content_type;
  size_t              content_type_len;
  size_t              content_length;
  const uint8_t      *accept_encoding;
  size_t              accept_encoding_len;

  const uint8_t      *body;
  size_t              body_len;
  uint32_t            compression_algo;
  uint32_t            _pad3;
  void               *alloc_ctx;
  aurora_alloc_fn     alloc_fn;
  uint64_t            now_unix_nanos;
} AuroraEgressInput;

typedef struct {
  uint32_t       action;
  uint32_t       compression_algo;
  uint32_t       need_body_filter;
  uint32_t       max_compress_body_bytes;
  uint32_t       headers_count;
  uint32_t       _pad0;
  AuroraHeader   headers[AURORA_MAX_HEADERS];
  uint8_t       *out_body;
  size_t         out_body_len;
} AuroraEgressOutcome;

typedef struct {
  uint64_t       generation;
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
  const uint8_t *client_ip;
  size_t         client_ip_len;
  uint64_t       request_id;
  uint64_t       ingress_time_nanos;
  uint64_t       upstream_duration_ns;
  uint64_t       gateway_duration_ns;
} AuroraLogInput;

#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L && defined(__LP64__)
_Static_assert(sizeof(AuroraHeader) == 40, "AuroraHeader ABI size mismatch");
_Static_assert(sizeof(AuroraSha256Ctx) == 256, "AuroraSha256Ctx ABI size mismatch");
_Static_assert(sizeof(AuroraIngressInput) == 168, "AuroraIngressInput ABI size mismatch");
_Static_assert(sizeof(AuroraIngressOutcome) == 2696, "AuroraIngressOutcome ABI size mismatch");
_Static_assert(sizeof(AuroraEgressInput) == 216, "AuroraEgressInput ABI size mismatch");
_Static_assert(sizeof(AuroraEgressOutcome) == 2600, "AuroraEgressOutcome ABI size mismatch");
_Static_assert(sizeof(AuroraLogInput) == 136, "AuroraLogInput ABI size mismatch");
_Static_assert(offsetof(AuroraIngressInput, now_unix_nanos) == 160, "AuroraIngressInput offset mismatch");
_Static_assert(offsetof(AuroraIngressOutcome, headers) == 136, "AuroraIngressOutcome offset mismatch");
_Static_assert(offsetof(AuroraEgressInput, now_unix_nanos) == 208, "AuroraEgressInput offset mismatch");
_Static_assert(offsetof(AuroraEgressOutcome, headers) == 24, "AuroraEgressOutcome offset mismatch");
_Static_assert(offsetof(AuroraLogInput, gateway_duration_ns) == 128, "AuroraLogInput offset mismatch");
#endif

uint32_t aurora_abi_version(void);
uint32_t aurora_master_init(uint32_t worker_count);
void     aurora_master_exit(void);
uint32_t aurora_process_init(uint32_t worker_id);
void     aurora_process_exit(void);
void     aurora_policy_sync(void);
uint64_t aurora_policy_generation(void);

uint32_t aurora_shm_publish_bundle(uint64_t generation, const uint8_t *data, size_t len);

uint32_t aurora_ingress_body_policy(const uint8_t *host,
                                    size_t         host_len,
                                    const uint8_t *path,
                                    size_t         path_len,
                                    uint64_t      *out_max_sha256_bytes);
void     aurora_sha256_init(AuroraSha256Ctx *ctx);
void     aurora_sha256_update(AuroraSha256Ctx *ctx, const uint8_t *data, size_t len);
void     aurora_sha256_finish(AuroraSha256Ctx *ctx, uint8_t out32[32]);
uint32_t aurora_phase_ingress(const AuroraIngressInput *in, AuroraIngressOutcome *out);
uint32_t aurora_phase_egress(const AuroraEgressInput *in, AuroraEgressOutcome *out);
uint32_t aurora_phase_log(const AuroraLogInput *in);

void     aurora_in_flight_enter(void);
void     aurora_in_flight_leave(void);
uint64_t aurora_in_flight_count(void);

#endif
