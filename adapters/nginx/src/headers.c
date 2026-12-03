#include "gateway.h"

static ngx_inline void fill_aurora_header(AuroraHeader *dst, const ngx_table_elt_t *elt) {
  dst->name         = elt->key.data;
  dst->name_len     = (elt->key.len > UINT32_MAX) ? UINT32_MAX : (uint32_t)elt->key.len;
  dst->value        = elt->value.data;
  dst->value_len    = (elt->value.len > UINT32_MAX) ? UINT32_MAX : (uint32_t)elt->value.len;
  dst->lowcase_name = elt->lowcase_key;
  dst->op           = AURORA_HEADER_OP_SET;
  dst->_pad[0]      = 0;
  dst->_pad[1]      = 0;
  dst->_pad[2]      = 0;
}

static AURORA_COLD const AuroraHeader *collect_headers_overflow(ngx_pool_t *pool,
                                                                const ngx_list_t *list,
                                                                const AuroraHeader *stack_prefix,
                                                                uint32_t stack_len,
                                                                uint32_t *out_count) {
  size_t                 total = 0;
  const ngx_list_part_t *part  = &list->part;
  const ngx_table_elt_t *elts  = part->elts;

  for (ngx_uint_t i = 0;; i++) {
    while (i >= part->nelts) {
      if (part->next == NULL) {
        goto done_count;
      }
      part = part->next;
      elts = part->elts;
      i    = 0;
    }
    if (elts[i].hash != 0) {
      if (AURORA_UNLIKELY(total == UINT32_MAX)) {
        *out_count = stack_len;
        return stack_prefix;
      }
      total++;
    }
  }
done_count:

  if (total <= (size_t)stack_len || pool == NULL || total > SIZE_MAX / sizeof(AuroraHeader)) {
    *out_count = stack_len;
    return stack_prefix;
  }

  /* QUIRK: Must use aligned ngx_palloc because Rust reads &[AuroraHeader] (8-byte aligned). */
  AuroraHeader *heap = ngx_palloc(pool, total * sizeof(AuroraHeader));
  if (AURORA_UNLIKELY(heap == NULL)) {
    *out_count = stack_len;
    return stack_prefix;
  }

  uint32_t k = 0;
  part       = &list->part;
  elts       = part->elts;
  for (ngx_uint_t i = 0;; i++) {
    while (i >= part->nelts) {
      if (part->next == NULL) {
        *out_count = k;
        return heap;
      }
      part = part->next;
      elts = part->elts;
      i    = 0;
    }
    if (elts[i].hash == 0) {
      continue;
    }
    if ((size_t)k < total) {
      fill_aurora_header(&heap[k++], &elts[i]);
    }
  }
  *out_count = k;
  return heap;
}

void ngx_http_gateway_collect_headers(ngx_pool_t *pool,
                                      const ngx_list_t *list,
                                      AuroraHeader *stack_out,
                                      uint32_t stack_cap,
                                      const AuroraHeader **out_ptr,
                                      uint32_t *out_count) {
  uint32_t               n    = 0;
  const ngx_list_part_t *part = &list->part;
  const ngx_table_elt_t *elts = part->elts;

  for (ngx_uint_t i = 0;; i++) {
    /* QUIRK: Empty ngx_list_part_t nodes from third-party modules require while-skipping. */
    while (i >= part->nelts) {
      if (part->next == NULL) {
        *out_ptr   = stack_out;
        *out_count = n;
        return;
      }
      part = part->next;
      elts = part->elts;
      i    = 0;
    }
    if (elts[i].hash == 0) {
      continue;
    }
    if (AURORA_UNLIKELY(n >= stack_cap)) {
      *out_ptr = collect_headers_overflow(pool, list, stack_out, n, out_count);
      return;
    }
    fill_aurora_header(&stack_out[n++], &elts[i]);
  }
}

static void invalidate_header_matches(ngx_list_t *list, const u_char *name, uint32_t name_len) {
  ngx_list_part_t *part = &list->part;
  ngx_table_elt_t *elts = part->elts;
  for (ngx_uint_t i = 0;; i++) {
    while (i >= part->nelts) {
      if (part->next == NULL) {
        return;
      }
      part = part->next;
      elts = part->elts;
      i    = 0;
    }
    if (elts[i].hash != 0 && elts[i].key.len == name_len
        && ngx_strncasecmp(elts[i].key.data, (u_char *)name, name_len) == 0) {
      elts[i].hash = 0;
    }
  }
}

static ngx_table_elt_t *push_mutated_header(ngx_pool_t *pool,
                                            ngx_list_t *list,
                                            const AuroraHeader *m) {
  u_char *lc = ngx_pnalloc(pool, m->name_len);
  if (AURORA_UNLIKELY(lc == NULL)) {
    return NULL;
  }
  ngx_strlow(lc, (u_char *)m->name, m->name_len);

  ngx_table_elt_t *h = ngx_list_push(list);
  if (AURORA_UNLIKELY(h == NULL)) {
    return NULL;
  }
  ngx_memzero(h, sizeof(*h));
  h->hash        = 1;
  h->key.len     = m->name_len;
  h->key.data    = (u_char *)m->name;
  h->value.len   = m->value_len;
  h->value.data  = (u_char *)m->value;
  h->lowcase_key = lc;
  return h;
}

void ngx_http_gateway_apply_header_mutations(ngx_pool_t *pool,
                                             ngx_list_t *list,
                                             const AuroraHeader *hdrs,
                                             uint32_t count) {
  for (uint32_t k = 0; k < count; k++) {
    const AuroraHeader *m = &hdrs[k];
    if (AURORA_UNLIKELY(m->name == NULL || m->name_len == 0)) {
      continue;
    }
    if (AURORA_UNLIKELY(m->op != AURORA_HEADER_OP_REMOVE && m->value == NULL && m->value_len > 0)) {
      continue;
    }

    if (m->op == AURORA_HEADER_OP_REMOVE || m->op == AURORA_HEADER_OP_SET) {
      invalidate_header_matches(list, m->name, m->name_len);
    }
    if (m->op == AURORA_HEADER_OP_REMOVE) {
      continue;
    }
    if (AURORA_UNLIKELY(push_mutated_header(pool, list, m) == NULL)) {
      return;
    }
  }
}

static ngx_inline void sync_response_shortcut(ngx_http_request_t *r,
                                              const u_char *name,
                                              uint32_t name_len,
                                              ngx_table_elt_t *h) {
  switch (name_len) {
    case 4:
      if (ngx_strncasecmp((u_char *)name, (u_char *)"date", 4) == 0) {
        r->headers_out.date = h;
      } else if (ngx_strncasecmp((u_char *)name, (u_char *)"etag", 4) == 0) {
        if (h != NULL) {
          r->headers_out.etag = h;
        } else {
          ngx_http_clear_etag(r);
        }
      }
      break;
    case 6:
      if (ngx_strncasecmp((u_char *)name, (u_char *)"server", 6) == 0) {
        r->headers_out.server = h;
      }
      break;
    case 8:
      if (ngx_strncasecmp((u_char *)name, (u_char *)"location", 8) == 0) {
        if (h != NULL) {
          r->headers_out.location = h;
        } else {
          ngx_http_clear_location(r);
        }
      }
      break;
    case 13:
      if (ngx_strncasecmp((u_char *)name, (u_char *)"last-modified", 13) == 0) {
        if (h != NULL) {
          r->headers_out.last_modified = h;
        } else {
          ngx_http_clear_last_modified(r);
        }
      }
      break;
    case 16:
      if (ngx_strncasecmp((u_char *)name, (u_char *)"content-encoding", 16) == 0) {
        r->headers_out.content_encoding = h;
      } else if (ngx_strncasecmp((u_char *)name, (u_char *)"www-authenticate", 16) == 0) {
        r->headers_out.www_authenticate = h;
      }
      break;
    default:
      break;
  }
}

void ngx_http_gateway_apply_response_header_mutations(ngx_http_request_t *r,
                                                      const AuroraHeader *hdrs,
                                                      uint32_t count) {
  ngx_list_t *list = &r->headers_out.headers;
  for (uint32_t k = 0; k < count; k++) {
    const AuroraHeader *m = &hdrs[k];
    if (AURORA_UNLIKELY(m->name == NULL || m->name_len == 0)) {
      continue;
    }
    if (AURORA_UNLIKELY(m->op != AURORA_HEADER_OP_REMOVE && m->value == NULL && m->value_len > 0)) {
      continue;
    }

    if (m->name_len == 14
        && ngx_strncasecmp((u_char *)m->name, (u_char *)"content-length", 14) == 0) {
      continue;
    }
    if (m->name_len == 17
        && ngx_strncasecmp((u_char *)m->name, (u_char *)"transfer-encoding", 17) == 0) {
      continue;
    }

    /* QUIRK: NGINX emits Content-Type from r->headers_out.content_type instead of headers_out.headers. */
    if (m->name_len == 12
        && ngx_strncasecmp((u_char *)m->name, (u_char *)"content-type", 12) == 0) {
      invalidate_header_matches(list, m->name, 12);
      if (m->op == AURORA_HEADER_OP_REMOVE) {
        ngx_str_null(&r->headers_out.content_type);
        r->headers_out.content_type_len = 0;
      } else {
        r->headers_out.content_type.len  = m->value_len;
        r->headers_out.content_type.data = (u_char *)m->value;
        r->headers_out.content_type_len  = m->value_len;
      }
      r->headers_out.content_type_lowcase = NULL;
      r->headers_out.content_type_hash    = 0;
      continue;
    }

    if (m->op == AURORA_HEADER_OP_REMOVE || m->op == AURORA_HEADER_OP_SET) {
      invalidate_header_matches(list, m->name, m->name_len);
    }

    ngx_table_elt_t *h = NULL;
    if (m->op != AURORA_HEADER_OP_REMOVE) {
      h = push_mutated_header(r->pool, list, m);
      if (AURORA_UNLIKELY(h == NULL)) {
        return;
      }
    }

    sync_response_shortcut(r, m->name, m->name_len, h);
  }
}
