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

static void sync_request_shortcut_remove(ngx_http_request_t *r,
                                         const u_char *name,
                                         uint32_t name_len) {
  if (name_len == sizeof("authorization") - 1
      && ngx_strncasecmp((u_char *)name, (u_char *)"authorization", name_len) == 0) {
    r->headers_in.authorization = NULL;
  } else if (name_len == sizeof("cookie") - 1
             && ngx_strncasecmp((u_char *)name, (u_char *)"cookie", name_len) == 0) {
    r->headers_in.cookie = NULL;
  }
}

/* QUIRK: ngx_http_proxy_create_request ignores header[i].hash == 0 on r->headers_in.headers
 * and assumes every linked ngx_list_part_t after the head has nelts >= 1. Physically unlink
 * removed slots without moving surviving ngx_table_elt_t entries and never append empty parts. */
static void remove_request_header_matches(ngx_http_request_t *r,
                                          ngx_http_gateway_ctx_t *ctx,
                                          const u_char *name,
                                          uint32_t name_len) {
  ngx_list_t      *list = &r->headers_in.headers;
  ngx_list_part_t *prev = NULL;
  ngx_list_part_t *part = &list->part;
  ngx_uint_t       i    = 0;

  while (part != NULL) {
    if (i >= part->nelts) {
      prev = part;
      part = part->next;
      i    = 0;
      continue;
    }

    ngx_table_elt_t *elts = part->elts;
    if (elts[i].hash == 0 || elts[i].key.len != name_len
        || ngx_strncasecmp(elts[i].key.data, (u_char *)name, name_len) != 0) {
      i++;
      continue;
    }

    elts[i].hash = 0;
    if (part->nelts == 1) {
      if (prev != NULL) {
        prev->next = part->next;
        if (list->last == part) {
          list->last = prev;
          if (ctx != NULL) {
            ctx->state_flags |= AURORA_CTX_HDRS_SPLIT;
          }
        }
        part = part->next;
        i    = 0;
      } else if (part->next != NULL) {
        ngx_list_part_t *nxt = part->next;
        *part                = *nxt;
        if (list->last == nxt) {
          list->last = part;
        }
        i = 0;
      } else {
        part->nelts = 0;
        if (ctx != NULL) {
          ctx->state_flags |= AURORA_CTX_HDRS_SPLIT;
        }
        break;
      }
    } else if (i == part->nelts - 1) {
      part->nelts--;
      prev = part;
      part = part->next;
      i    = 0;
    } else if (i == 0) {
      part->elts = elts + 1;
      part->nelts--;
      if (list->last == part && ctx != NULL) {
        ctx->state_flags |= AURORA_CTX_HDRS_SPLIT;
      }
    } else {
      ngx_list_part_t *tail = ngx_palloc(r->pool, sizeof(ngx_list_part_t));
      if (AURORA_UNLIKELY(tail == NULL)) {
        return;
      }
      tail->elts  = &elts[i + 1];
      tail->nelts = part->nelts - i - 1;
      tail->next  = part->next;
      part->nelts = i;
      part->next  = tail;
      if (list->last == part) {
        list->last = tail;
        if (ctx != NULL) {
          ctx->state_flags |= AURORA_CTX_HDRS_SPLIT;
        }
      }
      prev = part;
      part = tail;
      i    = 0;
    }
  }

  sync_request_shortcut_remove(r, name, name_len);
}

static ngx_table_elt_t *push_request_header_slot(ngx_http_request_t *r,
                                                 ngx_http_gateway_ctx_t *ctx) {
  ngx_list_t *list = &r->headers_in.headers;
  if (AURORA_UNLIKELY(ctx != NULL && (ctx->state_flags & AURORA_CTX_HDRS_SPLIT))) {
    ctx->state_flags &= (uint16_t)~AURORA_CTX_HDRS_SPLIT;
    if (list->part.nelts == 0 && list->part.next == NULL) {
      void *elts = ngx_palloc(r->pool, list->nalloc * list->size);
      if (AURORA_UNLIKELY(elts == NULL)) {
        return NULL;
      }
      list->part.elts  = elts;
      list->part.nelts = 1;
      list->last       = &list->part;
      return (ngx_table_elt_t *)elts;
    }
    ngx_list_part_t *fresh = ngx_palloc(r->pool, sizeof(ngx_list_part_t));
    if (AURORA_UNLIKELY(fresh == NULL)) {
      return NULL;
    }
    fresh->elts = ngx_palloc(r->pool, list->nalloc * list->size);
    if (AURORA_UNLIKELY(fresh->elts == NULL)) {
      return NULL;
    }
    fresh->nelts     = 1;
    fresh->next      = NULL;
    list->last->next = fresh;
    list->last       = fresh;
    return (ngx_table_elt_t *)fresh->elts;
  }
  return ngx_list_push(list);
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

static ngx_table_elt_t *fill_mutated_header(ngx_pool_t *pool,
                                            ngx_table_elt_t *h,
                                            const AuroraHeader *m) {
  u_char *lc = ngx_pnalloc(pool, m->name_len);
  if (AURORA_UNLIKELY(lc == NULL)) {
    return NULL;
  }
  ngx_strlow(lc, (u_char *)m->name, m->name_len);

  ngx_memzero(h, sizeof(*h));
  h->hash        = ngx_hash_key(lc, m->name_len);
  h->key.len     = m->name_len;
  h->key.data    = (u_char *)m->name;
  h->value.len   = m->value_len;
  h->value.data  = (u_char *)m->value;
  h->lowcase_key = lc;
  return h;
}

static ngx_table_elt_t *push_mutated_header(ngx_pool_t *pool,
                                            ngx_list_t *list,
                                            const AuroraHeader *m) {
  ngx_table_elt_t *h = ngx_list_push(list);
  if (AURORA_UNLIKELY(h == NULL)) {
    return NULL;
  }
  return fill_mutated_header(pool, h, m);
}

void ngx_http_gateway_apply_header_mutations(ngx_http_request_t *r,
                                             const AuroraHeader *hdrs,
                                             uint32_t count) {
  ngx_http_gateway_ctx_t *ctx = ngx_http_get_module_ctx(r, ngx_http_gateway_module);
  for (uint32_t k = 0; k < count; k++) {
    const AuroraHeader *m = &hdrs[k];
    if (AURORA_UNLIKELY(m->name == NULL || m->name_len == 0)) {
      continue;
    }
    if (AURORA_UNLIKELY(m->op != AURORA_HEADER_OP_REMOVE && m->value == NULL && m->value_len > 0)) {
      continue;
    }

    if (m->op == AURORA_HEADER_OP_REMOVE || m->op == AURORA_HEADER_OP_SET) {
      remove_request_header_matches(r, ctx, m->name, m->name_len);
    }
    if (m->op == AURORA_HEADER_OP_REMOVE) {
      continue;
    }
    ngx_table_elt_t *slot = push_request_header_slot(r, ctx);
    if (AURORA_UNLIKELY(slot == NULL)) {
      return;
    }
    ngx_table_elt_t *h = fill_mutated_header(r->pool, slot, m);
    if (AURORA_UNLIKELY(h == NULL)) {
      return;
    }
    if (m->name_len == sizeof("cookie") - 1
        && ngx_strncasecmp((u_char *)m->name, (u_char *)"cookie", m->name_len) == 0) {
      r->headers_in.cookie = h;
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
