#ifndef AURORA_TEST_SHM_BUNDLE_ENCODE_H
#define AURORA_TEST_SHM_BUNDLE_ENCODE_H

#include <stddef.h>
#include <stdint.h>
#include <string.h>

#define AURORA_TEST_BUNDLE_MAGIC 0x41555242U
#define AURORA_TEST_BUNDLE_VER   5U
#define AURORA_TEST_ETP_MAGIC    0x45545053U
#define AURORA_TEST_ETP_VER      1U
#define AURORA_TEST_WIRE_HDR_LEN 24U
#define AURORA_TEST_ETP_HDR_LEN  32U

typedef struct {
  uint8_t *buf;
  size_t   cap;
  size_t   len;
  int      overflow;
} aurora_test_buf_t;

static inline void aurora_tb_init(aurora_test_buf_t *b, uint8_t *buf, size_t cap) {
  b->buf      = buf;
  b->cap      = cap;
  b->len      = 0;
  b->overflow = 0;
}

static inline void aurora_tb_bytes(aurora_test_buf_t *b, const void *src, size_t n) {
  if (b->overflow || n > b->cap - b->len) {
    b->overflow = 1;
    return;
  }
  if (n > 0) {
    memcpy(b->buf + b->len, src, n);
    b->len += n;
  }
}

static inline void aurora_tb_u16(aurora_test_buf_t *b, uint16_t v) {
  uint8_t le[2] = {(uint8_t)(v & 0xFFU), (uint8_t)((v >> 8) & 0xFFU)};
  aurora_tb_bytes(b, le, 2);
}

static inline void aurora_tb_u32(aurora_test_buf_t *b, uint32_t v) {
  uint8_t le[4] = {
      (uint8_t)(v & 0xFFU),
      (uint8_t)((v >> 8) & 0xFFU),
      (uint8_t)((v >> 16) & 0xFFU),
      (uint8_t)((v >> 24) & 0xFFU),
  };
  aurora_tb_bytes(b, le, 4);
}

static inline void aurora_tb_u64(aurora_test_buf_t *b, uint64_t v) {
  uint8_t le[8];
  for (unsigned i = 0; i < 8; i++) {
    le[i] = (uint8_t)((v >> (i * 8U)) & 0xFFU);
  }
  aurora_tb_bytes(b, le, 8);
}

static inline void aurora_tb_str(aurora_test_buf_t *b, const char *s) {
  size_t n = strlen(s);
  aurora_tb_u64(b, (uint64_t)n);
  aurora_tb_bytes(b, s, n);
}

static inline void aurora_tb_plugin(aurora_test_buf_t *b,
                                    const char *id,
                                    const char *kind,
                                    const char *config_json) {
  aurora_tb_str(b, id);
  aurora_tb_str(b, kind);
  aurora_tb_str(b, config_json);
}

static inline void aurora_tb_route(aurora_test_buf_t *b,
                                   const char *name,
                                   const char *host,
                                   const char *path_prefix,
                                   const uint16_t *ingress_ids,
                                   size_t ingress_cnt,
                                   const uint16_t *egress_ids,
                                   size_t egress_cnt,
                                   const char *const *upstreams,
                                   size_t upstream_cnt,
                                   uint32_t max_compress_bytes) {
  aurora_tb_str(b, name);
  aurora_tb_str(b, host);
  aurora_tb_str(b, path_prefix);
  aurora_tb_u64(b, (uint64_t)ingress_cnt);
  for (size_t i = 0; i < ingress_cnt; i++) {
    aurora_tb_u16(b, ingress_ids[i]);
  }
  aurora_tb_u64(b, (uint64_t)egress_cnt);
  for (size_t i = 0; i < egress_cnt; i++) {
    aurora_tb_u16(b, egress_ids[i]);
  }
  aurora_tb_u64(b, (uint64_t)upstream_cnt);
  for (size_t i = 0; i < upstream_cnt; i++) {
    aurora_tb_str(b, upstreams[i]);
  }
  aurora_tb_u32(b, max_compress_bytes);
}

static inline void aurora_tb_begin_bundle(aurora_test_buf_t *b, uint64_t generation) {
  aurora_tb_u32(b, AURORA_TEST_BUNDLE_MAGIC);
  aurora_tb_u32(b, AURORA_TEST_BUNDLE_VER);
  aurora_tb_u64(b, generation);
  aurora_tb_u32(b, AURORA_TEST_ETP_HDR_LEN);
  aurora_tb_u32(b, 0U);

  aurora_tb_u32(b, AURORA_TEST_ETP_MAGIC);
  aurora_tb_u32(b, AURORA_TEST_ETP_VER);
  aurora_tb_u32(b, 0U);
  aurora_tb_u32(b, 0U);
  aurora_tb_u32(b, AURORA_TEST_ETP_HDR_LEN);
  aurora_tb_u32(b, AURORA_TEST_ETP_HDR_LEN);
  aurora_tb_u32(b, AURORA_TEST_ETP_HDR_LEN);
  aurora_tb_u32(b, AURORA_TEST_ETP_HDR_LEN);
}

static inline size_t aurora_tb_finish_bundle(aurora_test_buf_t *b) {
  size_t prefix = AURORA_TEST_WIRE_HDR_LEN + AURORA_TEST_ETP_HDR_LEN;
  if (b->overflow || b->len < prefix) {
    return 0;
  }
  uint32_t payload_len = (uint32_t)(b->len - prefix);
  b->buf[20]           = (uint8_t)(payload_len & 0xFFU);
  b->buf[21]           = (uint8_t)((payload_len >> 8) & 0xFFU);
  b->buf[22]           = (uint8_t)((payload_len >> 16) & 0xFFU);
  b->buf[23]           = (uint8_t)((payload_len >> 24) & 0xFFU);
  return b->len;
}

#endif
