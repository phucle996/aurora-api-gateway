#include "gateway.h"

#if (NGX_HTTP_V2)
#include <ngx_http_v2.h>
#endif

static const char HEX_DIGITS[17] = "0123456789abcdef";

static ngx_inline uint16_t encode_pseudo_order(const uint8_t seq[4], uint8_t len) {
  if (len != 4) {
    return AURORA_WIRE_PSEUDO_OTHER;
  }
  uint32_t packed = ((uint32_t)seq[0] << 24) | ((uint32_t)seq[1] << 16)
                    | ((uint32_t)seq[2] << 8) | (uint32_t)seq[3];
  switch (packed) {
  case 0x00010203U:
    return AURORA_WIRE_PSEUDO_MASP;
  case 0x00030102U:
    return AURORA_WIRE_PSEUDO_MPAS;
  case 0x00020301U:
    return AURORA_WIRE_PSEUDO_MSPA;
  case 0x00020103U:
    return AURORA_WIRE_PSEUDO_MSAP;
  case 0x00010302U:
    return AURORA_WIRE_PSEUDO_MAPS;
  default:
    return AURORA_WIRE_PSEUDO_OTHER;
  }
}

uint16_t ngx_http_gateway_read_wire_traits(const ngx_http_request_t *r) {
#if (NGX_HTTP_V2) && defined(AURORA_NGX_H2_FINGERPRINT)
  if (r != NULL && r->stream != NULL && r->stream->connection != NULL) {
    uint16_t pseudo = encode_pseudo_order(r->stream->aurora_pseudo_seq,
                                          r->stream->aurora_pseudo_len);
    return (uint16_t)((r->stream->connection->aurora_wire_conn & ~0x0007U) | pseudo);
  }
#else
  (void)r;
#endif
  return 0U;
}

#if (NGX_HTTP_SSL) && defined(AURORA_NGX_FINGERPRINT) && defined(SSL_CLIENT_HELLO_SUCCESS)

static ngx_inline int is_grease_u16(uint16_t v) {
  return ((v & 0x0f0fU) == 0x0a0aU) && ((v >> 8) == (v & 0xffU));
}

static ngx_inline int is_ascii_alnum(uint8_t c) {
  return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z');
}

static void sort_u16(uint16_t *arr, size_t n) {
  for (size_t i = 1; i < n; i++) {
    uint16_t key = arr[i];
    size_t   j   = i;
    while (j > 0 && arr[j - 1] > key) {
      arr[j] = arr[j - 1];
      j--;
    }
    arr[j] = key;
  }
}

static uint64_t fnv1a_64(const uint8_t *p, size_t n) {
  uint64_t h = 0xcbf29ce484222325ULL;
  for (size_t i = 0; i < n; i++) {
    h ^= (uint64_t)p[i];
    h *= 0x0100000001b3ULL;
  }
  return (h == 0ULL) ? 1ULL : h;
}

static void sha256_update_u16_csv(AuroraSha256Ctx *ctx, const uint16_t *vals, size_t count) {
  uint8_t chunk[5];
  for (size_t i = 0; i < count; i++) {
    uint16_t v   = vals[i];
    size_t   off = 0;
    if (i > 0) {
      chunk[off++] = ',';
    }
    chunk[off++] = (uint8_t)HEX_DIGITS[(v >> 12) & 0x0fU];
    chunk[off++] = (uint8_t)HEX_DIGITS[(v >> 8) & 0x0fU];
    chunk[off++] = (uint8_t)HEX_DIGITS[(v >> 4) & 0x0fU];
    chunk[off++] = (uint8_t)HEX_DIGITS[v & 0x0fU];
    aurora_sha256_update(ctx, chunk, off);
  }
}

static void sha256_finish_hex12(AuroraSha256Ctx *ctx, uint8_t out12[12]) {
  uint8_t digest[32];
  aurora_sha256_finish(ctx, digest);
  for (size_t i = 0; i < 6; i++) {
    out12[i * 2]     = (uint8_t)HEX_DIGITS[(digest[i] >> 4) & 0x0fU];
    out12[i * 2 + 1] = (uint8_t)HEX_DIGITS[digest[i] & 0x0fU];
  }
}

static int sni_looks_like_ip(const uint8_t *host, size_t len) {
  int has_colon = 0;
  int all_v4    = 1;
  for (size_t i = 0; i < len; i++) {
    uint8_t c = host[i];
    if (c == ':') {
      has_colon = 1;
    }
    if (!((c >= '0' && c <= '9') || c == '.')) {
      all_v4 = 0;
    }
  }
  return has_colon || (len > 0 && all_v4);
}

static uint16_t count_bucket_ciphers(size_t n) {
  if (n <= 4) {
    return 0U;
  }
  if (n <= 10) {
    return 1U;
  }
  if (n <= 18) {
    return 2U;
  }
  return 3U;
}

static uint16_t count_bucket_exts(size_t n) {
  if (n <= 6) {
    return 0U;
  }
  if (n <= 12) {
    return 1U;
  }
  if (n <= 17) {
    return 2U;
  }
  return 3U;
}

AURORA_NOINLINE void ngx_http_gateway_capture_client_hello(ngx_connection_t *c,
                                                           ngx_ssl_conn_t *ssl_conn) {
  if (AURORA_UNLIKELY(c == NULL || c->ssl == NULL || ssl_conn == NULL)) {
    return;
  }

  uint16_t traits     = 0U;
  int      has_grease = 0;

  uint16_t             ciphers[128];
  size_t               ciphers_kept  = 0;
  size_t               ciphers_total = 0;
  const unsigned char *raw_ciphers   = NULL;
  size_t               raw_ciphers_n = SSL_client_hello_get0_ciphers(ssl_conn, &raw_ciphers);
  if (raw_ciphers != NULL && raw_ciphers_n >= 2) {
    for (size_t i = 0; i + 1 < raw_ciphers_n; i += 2) {
      uint16_t cs = (uint16_t)(((uint16_t)raw_ciphers[i] << 8) | raw_ciphers[i + 1]);
      if (is_grease_u16(cs)) {
        has_grease = 1;
        continue;
      }
      ciphers_total++;
      if (ciphers_kept < 128) {
        ciphers[ciphers_kept++] = cs;
      }
    }
  }

  uint16_t exts_ja4[128];
  size_t   exts_ja4_n = 0;
  size_t   exts_total = 0;
  int     *exts_raw   = NULL;
  size_t   exts_raw_n = 0;
  if (SSL_client_hello_get1_extensions_present(ssl_conn, &exts_raw, &exts_raw_n) == 1
      && exts_raw != NULL) {
    for (size_t i = 0; i < exts_raw_n; i++) {
      uint16_t ext = (uint16_t)exts_raw[i];
      if (is_grease_u16(ext)) {
        has_grease = 1;
        continue;
      }
      exts_total++;
      switch (ext) {
      case 0x0000U:
        traits |= AURORA_TLS_FLAG_HAS_SNI;
        break;
      case 0x0029U:
        traits |= AURORA_TLS_FLAG_HAS_PSK;
        break;
      case 0x001bU:
        traits |= AURORA_TLS_FLAG_HAS_CERT_COMPRESS;
        break;
      case 0x4469U:
      case 0x44cdU:
        traits |= AURORA_TLS_FLAG_HAS_ALPS;
        break;
      case 0x0023U:
        traits |= AURORA_TLS_FLAG_HAS_SESSION_TICKET;
        break;
      default:
        break;
      }
      if (ext != 0x0000U && ext != 0x0010U && exts_ja4_n < 128) {
        exts_ja4[exts_ja4_n++] = ext;
      }
    }
    OPENSSL_free(exts_raw);
  }

  if (has_grease) {
    traits |= AURORA_TLS_FLAG_HAS_GREASE;
  }

  uint16_t             best_ver = (uint16_t)SSL_client_hello_get0_legacy_version(ssl_conn);
  const unsigned char *sv_ptr   = NULL;
  size_t               sv_len   = 0;
  if (SSL_client_hello_get0_ext(ssl_conn, 0x002bU, &sv_ptr, &sv_len) == 1 && sv_ptr != NULL
      && sv_len >= 3) {
    size_t   list_len = sv_ptr[0];
    uint16_t max_v    = 0;
    if (1 + list_len <= sv_len) {
      for (size_t i = 1; i + 1 < 1 + list_len; i += 2) {
        uint16_t v = (uint16_t)(((uint16_t)sv_ptr[i] << 8) | sv_ptr[i + 1]);
        if (is_grease_u16(v)) {
          has_grease = 1;
          traits    |= AURORA_TLS_FLAG_HAS_GREASE;
          continue;
        }
        if (v > max_v) {
          max_v = v;
        }
      }
    }
    if (max_v != 0) {
      best_ver = max_v;
    }
  }

  uint8_t ver_c0 = '0', ver_c1 = '0';
  if (best_ver == 0x0304U) {
    ver_c0 = '1';
    ver_c1 = '3';
    traits |= AURORA_TLS_VER_13;
  } else if (best_ver == 0x0303U) {
    ver_c0 = '1';
    ver_c1 = '2';
    traits |= AURORA_TLS_VER_12;
  } else if (best_ver == 0x0302U) {
    ver_c0 = '1';
    ver_c1 = '1';
    traits |= AURORA_TLS_VER_LEGACY;
  } else if (best_ver == 0x0301U) {
    ver_c0 = '1';
    ver_c1 = '0';
    traits |= AURORA_TLS_VER_LEGACY;
  } else if (best_ver == 0x0300U) {
    ver_c0 = 's';
    ver_c1 = '3';
    traits |= AURORA_TLS_VER_LEGACY;
  }

  uint8_t              sni_char = 'i';
  const unsigned char *sni_ptr  = NULL;
  size_t               sni_len  = 0;
  if (SSL_client_hello_get0_ext(ssl_conn, 0x0000U, &sni_ptr, &sni_len) == 1 && sni_ptr != NULL
      && sni_len >= 5 && sni_ptr[2] == 0x00U) {
    size_t host_len = ((size_t)sni_ptr[3] << 8) | sni_ptr[4];
    if (host_len > 0 && 5 + host_len <= sni_len && !sni_looks_like_ip(sni_ptr + 5, host_len)) {
      sni_char = 'd';
    }
  }

  uint8_t              alpn_c0   = '0', alpn_c1 = '0';
  uint16_t             alpn_code = AURORA_TLS_ALPN_NONE;
  const unsigned char *alpn_ptr  = NULL;
  size_t               alpn_len  = 0;
  if (SSL_client_hello_get0_ext(ssl_conn, 0x0010U, &alpn_ptr, &alpn_len) == 1 && alpn_ptr != NULL
      && alpn_len >= 4) {
    size_t list_len = ((size_t)alpn_ptr[0] << 8) | alpn_ptr[1];
    if (2 + list_len <= alpn_len && list_len >= 2) {
      size_t p_len = alpn_ptr[2];
      if (p_len > 0 && 3 + p_len <= 2 + list_len) {
        const uint8_t *proto = alpn_ptr + 3;
        if (p_len == 2 && proto[0] == 'h' && proto[1] == '2') {
          alpn_code = AURORA_TLS_ALPN_H2;
        } else if (p_len == 8 && ngx_memcmp(proto, "http/1.1", 8) == 0) {
          alpn_code = AURORA_TLS_ALPN_H1;
        } else if (p_len == 2 && proto[0] == 'h' && proto[1] == '3') {
          alpn_code = AURORA_TLS_ALPN_H3;
        } else {
          alpn_code = AURORA_TLS_ALPN_OTHER;
        }
        uint8_t first = proto[0];
        uint8_t last  = proto[p_len - 1];
        if (is_ascii_alnum(first) && is_ascii_alnum(last)) {
          alpn_c0 = first;
          alpn_c1 = last;
        } else {
          alpn_c0 = (uint8_t)HEX_DIGITS[(first >> 4) & 0x0fU];
          alpn_c1 = (uint8_t)HEX_DIGITS[last & 0x0fU];
        }
      }
    }
  }
  traits |= (uint16_t)(alpn_code << AURORA_TLS_ALPN_SHIFT);
  traits |= (uint16_t)(count_bucket_ciphers(ciphers_total) << AURORA_TLS_CIPHER_BUCKET_SHIFT);
  traits |= (uint16_t)(count_bucket_exts(exts_total) << AURORA_TLS_EXT_BUCKET_SHIFT);

  uint16_t             sigalgs[64];
  size_t               sigalgs_n = 0;
  const unsigned char *sa_ptr    = NULL;
  size_t               sa_len    = 0;
  if (SSL_client_hello_get0_ext(ssl_conn, 0x000dU, &sa_ptr, &sa_len) == 1 && sa_ptr != NULL
      && sa_len >= 4) {
    size_t list_len = ((size_t)sa_ptr[0] << 8) | sa_ptr[1];
    if (2 + list_len <= sa_len) {
      for (size_t i = 2; i + 1 < 2 + list_len; i += 2) {
        uint16_t sa = (uint16_t)(((uint16_t)sa_ptr[i] << 8) | sa_ptr[i + 1]);
        if (!is_grease_u16(sa) && sigalgs_n < 64) {
          sigalgs[sigalgs_n++] = sa;
        }
      }
    }
  }

  uint8_t ja4_str[36];
  size_t  cc = (ciphers_total > 99) ? 99 : ciphers_total;
  size_t  ec = (exts_total > 99) ? 99 : exts_total;

  ja4_str[0]  = 't';
  ja4_str[1]  = ver_c0;
  ja4_str[2]  = ver_c1;
  ja4_str[3]  = sni_char;
  ja4_str[4]  = (uint8_t)('0' + (cc / 10));
  ja4_str[5]  = (uint8_t)('0' + (cc % 10));
  ja4_str[6]  = (uint8_t)('0' + (ec / 10));
  ja4_str[7]  = (uint8_t)('0' + (ec % 10));
  ja4_str[8]  = alpn_c0;
  ja4_str[9]  = alpn_c1;
  ja4_str[10] = '_';

  if (ciphers_kept == 0) {
    ngx_memcpy(ja4_str + 11, "000000000000", 12);
  } else {
    sort_u16(ciphers, ciphers_kept);
    AuroraSha256Ctx sha;
    aurora_sha256_init(&sha);
    sha256_update_u16_csv(&sha, ciphers, ciphers_kept);
    sha256_finish_hex12(&sha, ja4_str + 11);
  }

  ja4_str[23] = '_';

  if (exts_ja4_n == 0 && sigalgs_n == 0) {
    ngx_memcpy(ja4_str + 24, "000000000000", 12);
  } else {
    if (exts_ja4_n > 1) {
      sort_u16(exts_ja4, exts_ja4_n);
    }
    AuroraSha256Ctx sha;
    aurora_sha256_init(&sha);
    sha256_update_u16_csv(&sha, exts_ja4, exts_ja4_n);
    if (sigalgs_n > 0) {
      const uint8_t sep = '_';
      aurora_sha256_update(&sha, &sep, 1);
      sha256_update_u16_csv(&sha, sigalgs, sigalgs_n);
    }
    sha256_finish_hex12(&sha, ja4_str + 24);
  }

  c->ssl->aurora_ja4        = fnv1a_64(ja4_str, sizeof(ja4_str));
  c->ssl->aurora_tls_traits = traits;
}

#endif
