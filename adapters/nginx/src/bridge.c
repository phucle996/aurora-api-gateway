/*
 *  [Ownership: r->pool]
 *    ensure_ctx(r) ---> ctx [152B] + ngx_pool_cleanup_t
 *                                          |
 *                                  (on r->pool free / abort)
 *                                          +--> in_flight_leave()
 *                                          +--> release_conn_token()
 *                                          +--> release_cache_pin()
 *
 *  [Zero-Free Return Strings/Body]
 *    Rust FFI --[ngx_http_gateway_pool_alloc]--> ngx_pnalloc(r->pool, len)
 *
 *  [Anti-Smuggling Header List Mutation]
 *    SET/REMOVE "X" : [X:1] -> [Y:2] -> [X:3]  ===>  [X:hash=0] -> [Y:2] -> [X:hash=0] -> [+X:new]
 *    ADD        "X" : [X:1]                     ===>  [X:1] -> [+X:new]
 */

#include "gateway.h"

void *ngx_http_gateway_pool_alloc(void *alloc_ctx, size_t len) {
  if (alloc_ctx == NULL || len == 0) {
    return NULL;
  }
  /*
   * Use ngx_pnalloc rather than ngx_palloc so Rust handles exact-byte buffers
   * (strings, header values, compressed payloads) without hidden padding wasted in r->pool.
   */
  return ngx_pnalloc((ngx_pool_t *)alloc_ctx, len);
}

static void ngx_http_gateway_pool_cleanup(void *data) {
  ngx_http_gateway_ctx_t *ctx = data;
  if (ctx == NULL) {
    return;
  }

  /*
   * Release FFI-owned synchronization tokens here rather than LOG_PHASE so
   * connection drops, client resets, and nginx internal errors never leak leases.
   */
  if (ctx->in_flight_active) {
    ctx->in_flight_active = 0;
    aurora_in_flight_leave();
  }
  if (ctx->conn_token != 0) {
    aurora_release_conn_token(ctx->conn_token);
    ctx->conn_token = 0;
  }
  if (ctx->cache_pin_ptr != NULL) {
    aurora_release_cache_pin(ctx->cache_pin_ptr);
    ctx->cache_pin_ptr = NULL;
  }
}

ngx_http_gateway_ctx_t *ngx_http_gateway_ensure_ctx(ngx_http_request_t *r) {
  ngx_http_gateway_ctx_t *ctx = ngx_http_get_module_ctx(r, ngx_http_gateway_module);
  if (ctx != NULL) {
    return ctx;
  }

  ctx = ngx_pcalloc(r->pool, sizeof(ngx_http_gateway_ctx_t));
  if (ctx == NULL) {
    return NULL;
  }

  ngx_pool_cleanup_t *cln = ngx_pool_cleanup_add(r->pool, 0);
  if (cln == NULL) {
    return NULL;
  }
  cln->handler = ngx_http_gateway_pool_cleanup;
  cln->data    = ctx;

  ctx->start_msec = ngx_current_msec;
  ngx_http_set_ctx(r, ctx, ngx_http_gateway_module);
  return ctx;
}

ngx_str_t ngx_http_gateway_extract_host(const ngx_http_request_t *r) {
  /* Prefer matched server_name over raw Host header so routing and telemetry agree on vhost identity. */
  if (r->headers_in.server.len > 0) {
    return r->headers_in.server;
  }
  if (r->headers_in.host != NULL) {
    return r->headers_in.host->value;
  }
  ngx_str_t empty = {0, NULL};
  return empty;
}

void ngx_http_gateway_collect_headers(const ngx_list_t *list,
                                      AuroraHeader *out,
                                      uint32_t *out_count) {
  uint32_t              n    = 0;
  const ngx_list_part_t *part = &list->part;
  const ngx_table_elt_t *elts = part->elts;

  for (ngx_uint_t i = 0; /* void */; i++) {
    /* Loop until a non-empty part is found so third-party empty ngx_list_part_t nodes cannot index elts[0]. */
    while (i >= part->nelts) {
      if (part->next == NULL) {
        *out_count = n;
        return;
      }
      part = part->next;
      elts = part->elts;
      i    = 0;
    }
    /* hash == 0 marks headers logically deleted by earlier NGINX modules or mutations. */
    if (elts[i].hash == 0) {
      continue;
    }
    /* Bound marshaling to fixed stack capacity to avoid dynamic C heap arrays on the hot path. */
    if (n >= AURORA_MAX_HEADERS) {
      break;
    }
    out[n].name         = elts[i].key.data;
    out[n].name_len     = (uint32_t)elts[i].key.len;
    out[n].value        = elts[i].value.data;
    out[n].value_len    = (uint32_t)elts[i].value.len;
    out[n].lowcase_name = elts[i].lowcase_key;
    out[n].op           = AURORA_HEADER_OP_SET;
    n++;
  }
  *out_count = n;
}

void ngx_http_gateway_apply_header_mutations(ngx_pool_t *pool,
                                              ngx_list_t *list,
                                              const AuroraHeader *hdrs,
                                              uint32_t count) {
  for (uint32_t k = 0; k < count; k++) {
    const AuroraHeader *m = &hdrs[k];
    if (m->name == NULL || m->name_len == 0) {
      continue;
    }
    /* Reject partial OOM mutations from Rust before constructing invalid NGINX ngx_str_t slices. */
    if (m->op != AURORA_HEADER_OP_REMOVE && m->value == NULL && m->value_len > 0) {
      continue;
    }

    /*
     * Invalidate ALL existing case-insensitive matches on SET or REMOVE rather
     * than stopping at the first node so duplicate client headers cannot survive for smuggling.
     */
    if (m->op == AURORA_HEADER_OP_REMOVE || m->op == AURORA_HEADER_OP_SET) {
      ngx_list_part_t *part = &list->part;
      ngx_table_elt_t *elts = part->elts;
      for (ngx_uint_t i = 0; /* void */; i++) {
        while (i >= part->nelts) {
          if (part->next == NULL) {
            goto done_invalidate;
          }
          part = part->next;
          elts = part->elts;
          i    = 0;
        }
        if (elts[i].hash != 0 && elts[i].key.len == m->name_len
            && ngx_strncasecmp(elts[i].key.data, (u_char *)m->name, m->name_len) == 0) {
          elts[i].hash = 0;
        }
      }
    }
done_invalidate:

    if (m->op == AURORA_HEADER_OP_REMOVE) {
      continue;
    }

    ngx_table_elt_t *h = ngx_list_push(list);
    if (h == NULL) {
      return;
    }
    ngx_memzero(h, sizeof(*h));
    /* proxy_pass and downstream modules inspect non-zero hash + lowcase_key for header matching. */
    h->hash        = 1;
    h->key.len     = m->name_len;
    h->key.data    = (u_char *)m->name;
    h->value.len   = m->value_len;
    h->value.data  = (u_char *)m->value;
    h->lowcase_key = ngx_pnalloc(pool, m->name_len);
    if (h->lowcase_key != NULL) {
      ngx_strlow(h->lowcase_key, h->key.data, m->name_len);
    }
  }
}
