#include "gateway.h"

#define AURORA_VAR_MAX_LEN ((1U << 28) - 1U)

/* QUIRK: NGINX workers are single-threaded and aurora_phase_ingress() borrows req_body
 * synchronously, so coalescing multi-chain/file body prefixes here avoids per-request mmap. */
static uint8_t g_body_scratch[AURORA_INGRESS_MAX_BODY_BYTES];

static void extract_request_body_prefix(const ngx_http_request_t *r,
                                        const uint8_t **out_ptr,
                                        size_t *out_len,
                                        ngx_flag_t *out_truncated) {
  *out_ptr       = NULL;
  *out_len       = 0;
  *out_truncated = 0;

  if (r->request_body == NULL || r->request_body->bufs == NULL) {
    return;
  }

  ngx_chain_t *cl = r->request_body->bufs;
  if (AURORA_LIKELY(cl->next == NULL && cl->buf != NULL && ngx_buf_in_memory(cl->buf)
                    && cl->buf->last > cl->buf->pos)) {
    size_t blen = (size_t)(cl->buf->last - cl->buf->pos);
    if (blen > AURORA_INGRESS_MAX_BODY_BYTES) {
      *out_len       = AURORA_INGRESS_MAX_BODY_BYTES;
      *out_truncated = 1;
    } else {
      *out_len = blen;
    }
    *out_ptr = cl->buf->pos;
    return;
  }

  size_t copied = 0;
  for (; cl != NULL; cl = cl->next) {
    ngx_buf_t *b = cl->buf;
    if (b == NULL) {
      continue;
    }
    if (ngx_buf_in_memory(b) && b->last > b->pos) {
      size_t blen   = (size_t)(b->last - b->pos);
      size_t remain = AURORA_INGRESS_MAX_BODY_BYTES - copied;
      size_t take   = (blen < remain) ? blen : remain;
      if (take > 0) {
        ngx_memcpy(g_body_scratch + copied, b->pos, take);
        copied += take;
      }
      if (take < blen) {
        *out_truncated = 1;
        break;
      }
    } else if (b->in_file && b->file != NULL && b->file_last > b->file_pos) {
      off_t  fdiff  = b->file_last - b->file_pos;
      size_t remain = AURORA_INGRESS_MAX_BODY_BYTES - copied;
      size_t take   = ((uint64_t)fdiff < (uint64_t)remain) ? (size_t)fdiff : remain;
      if (take > 0) {
        ssize_t n = ngx_read_file(b->file, g_body_scratch + copied, take, b->file_pos);
        if (n > 0) {
          copied += (size_t)n;
        }
      }
      if ((uint64_t)fdiff > (uint64_t)remain) {
        *out_truncated = 1;
        break;
      }
    }
  }

  if (copied > 0) {
    *out_ptr = g_body_scratch;
    *out_len = copied;
  }
}

static AURORA_COLD void extract_request_body_full(ngx_http_request_t *r,
                                                  const uint8_t **out_ptr,
                                                  size_t *out_len,
                                                  ngx_flag_t *out_truncated) {
  *out_ptr       = NULL;
  *out_len       = 0;
  *out_truncated = 0;

  if (r->request_body == NULL || r->request_body->bufs == NULL) {
    return;
  }

  ngx_chain_t *cl = r->request_body->bufs;
  if (AURORA_LIKELY(cl->next == NULL && cl->buf != NULL && ngx_buf_in_memory(cl->buf)
                    && cl->buf->last > cl->buf->pos)) {
    *out_ptr = cl->buf->pos;
    *out_len = (size_t)(cl->buf->last - cl->buf->pos);
    return;
  }

  size_t total = 0;
  for (ngx_chain_t *c = cl; c != NULL; c = c->next) {
    if (c->buf == NULL) {
      continue;
    }
    off_t sz = ngx_buf_size(c->buf);
    if (sz > 0) {
      if ((uint64_t)sz > (uint64_t)(SIZE_MAX - total)) {
        *out_truncated = 1;
        return;
      }
      total += (size_t)sz;
    }
  }
  if (total == 0) {
    return;
  }

  uint8_t *dst = ngx_pnalloc(r->pool, total);
  if (AURORA_UNLIKELY(dst == NULL)) {
    *out_truncated = 1;
    return;
  }

  size_t copied = 0;
  for (; cl != NULL; cl = cl->next) {
    ngx_buf_t *b = cl->buf;
    if (b == NULL) {
      continue;
    }
    if (ngx_buf_in_memory(b) && b->last > b->pos) {
      size_t blen = (size_t)(b->last - b->pos);
      if (blen > total - copied) {
        blen = total - copied;
      }
      if (blen > 0) {
        ngx_memcpy(dst + copied, b->pos, blen);
        copied += blen;
      }
    } else if (b->in_file && b->file != NULL && b->file_last > b->file_pos) {
      size_t flen = (size_t)(b->file_last - b->file_pos);
      if (flen > total - copied) {
        flen = total - copied;
      }
      if (flen > 0) {
        ssize_t n = ngx_read_file(b->file, dst + copied, flen, b->file_pos);
        if (n > 0) {
          copied += (size_t)n;
        } else {
          *out_truncated = 1;
        }
      }
    }
  }

  if (copied > 0) {
    *out_ptr = dst;
    *out_len = copied;
  }
}

static AURORA_COLD ngx_int_t send_ingress_response(ngx_http_request_t *r,
                                                   ngx_http_gateway_ctx_t *ctx,
                                                   const AuroraIngressOutcome *out) {
  ngx_int_t status = (ngx_int_t)(out->respond_status ? out->respond_status : NGX_HTTP_FORBIDDEN);
  ctx->state_flags |= AURORA_CTX_INGRESS_RESPONDED;

  r->headers_out.status = (ngx_uint_t)status;
  ngx_http_gateway_apply_response_header_mutations(r, out->headers, out->headers_count);

  if (out->respond_kind == AURORA_RESPOND_REDIRECT && out->location != NULL
      && out->location_len > 0) {
    ngx_table_elt_t *loc = ngx_list_push(&r->headers_out.headers);
    if (loc != NULL) {
      ngx_memzero(loc, sizeof(*loc));
      loc->hash               = 1;
      ngx_str_set(&loc->key, "Location");
      loc->value.len          = out->location_len;
      loc->value.data         = (u_char *)out->location;
      r->headers_out.location = loc;
    }
  }

  if (out->www_authenticate && status == NGX_HTTP_UNAUTHORIZED) {
    ngx_table_elt_t *wa = ngx_list_push(&r->headers_out.headers);
    if (wa != NULL) {
      ngx_memzero(wa, sizeof(*wa));
      wa->hash = 1;
      ngx_str_set(&wa->key, "WWW-Authenticate");
      ngx_str_set(&wa->value, "Bearer");
      r->headers_out.www_authenticate = wa;
    }
  }

  if (out->content_type != NULL && out->content_type_len > 0) {
    r->headers_out.content_type.len     = out->content_type_len;
    r->headers_out.content_type.data    = (u_char *)out->content_type;
    r->headers_out.content_type_len     = out->content_type_len;
    r->headers_out.content_type_lowcase = NULL;
    r->headers_out.content_type_hash    = 0;
  }

  if (AURORA_UNLIKELY(out->respond_body_len > (size_t)NGX_MAX_OFF_T_VALUE
                      || (out->respond_body_len > 0 && out->respond_body == NULL))) {
    ngx_http_finalize_request(r, NGX_HTTP_INTERNAL_SERVER_ERROR);
    return NGX_DONE;
  }

  if (status == NGX_HTTP_NO_CONTENT || status == NGX_HTTP_NOT_MODIFIED) {
    ngx_http_clear_content_length(r);
  } else {
    r->headers_out.content_length_n = (off_t)out->respond_body_len;
  }

  /* QUIRK: ACCESS_PHASE returns NGX_DONE without finalizing; finalize explicitly for keep-alive/HTTP2/LOG. */
  ngx_int_t rc = ngx_http_send_header(r);
  if (rc == NGX_ERROR || rc > NGX_OK || r->header_only) {
    ngx_http_finalize_request(r, rc);
    return NGX_DONE;
  }

  if (out->respond_body_len == 0) {
    ngx_int_t sp_rc = ngx_http_send_special(r, NGX_HTTP_LAST);
    ngx_http_finalize_request(r, sp_rc);
    return NGX_DONE;
  }

  ngx_buf_t *b = ngx_calloc_buf(r->pool);
  if (AURORA_UNLIKELY(b == NULL)) {
    ngx_http_finalize_request(r, NGX_ERROR);
    return NGX_DONE;
  }
  b->pos           = (u_char *)out->respond_body;
  b->last          = (u_char *)out->respond_body + out->respond_body_len;
  b->memory        = 1;
  b->last_buf      = (r == r->main) ? 1 : 0;
  b->last_in_chain = 1;

  ngx_chain_t chain;
  chain.buf  = b;
  chain.next = NULL;

  ngx_int_t out_rc = ngx_http_output_filter(r, &chain);
  ngx_http_finalize_request(r, out_rc);
  return NGX_DONE;
}

static AURORA_COLD void aurora_ingress_body_handler(ngx_http_request_t *r) {
  ngx_http_gateway_ctx_t *ctx = ngx_http_get_module_ctx(r, ngx_http_gateway_module);
  if (AURORA_UNLIKELY(ctx == NULL)) {
    return;
  }
  aurora_req_body_t *rb = ctx->req_body;
  if (rb != NULL) {
    if ((rb->flags & AURORA_BODY_CAPTURE_SHA256) && !(rb->flags & AURORA_BODY_SHA256_ABORTED)) {
      aurora_sha256_finish(&rb->sha256_ctx, rb->sha256);
      rb->flags |= AURORA_BODY_HAS_SHA256;
    }
    rb->flags &= (uint8_t)~AURORA_BODY_CAPTURE_SHA256;
  }
  ctx->state_flags = (uint16_t)((ctx->state_flags & ~AURORA_CTX_BODY_WAIT_PENDING)
                                | AURORA_CTX_BODY_READ_DONE);
  r->preserve_body       = 1;
  r->write_event_handler = ngx_http_core_run_phases;
  ngx_http_core_run_phases(r);
}

static AURORA_COLD ngx_int_t process_request_body_chunks(ngx_http_request_t *r,
                                                         aurora_req_body_t *rb,
                                                         ngx_chain_t *in) {
  for (ngx_chain_t *cl = in; cl != NULL; cl = cl->next) {
    if (cl->buf == NULL) {
      continue;
    }
    if (rb->flags & AURORA_BODY_ENFORCE_LIMIT) {
      off_t raw_sz = ngx_buf_size(cl->buf);
      if (raw_sz > 0) {
        uint64_t bsz = (uint64_t)raw_sz;
        if (bsz > rb->max_body_bytes - rb->body_bytes_seen) {
          rb->flags |= AURORA_BODY_LIMIT_EXCEEDED;
          rb->flags &= (uint8_t)~AURORA_BODY_CAPTURE_SHA256;
          ngx_table_elt_t *cc = ngx_list_push(&r->headers_out.headers);
          if (cc != NULL) {
            ngx_memzero(cc, sizeof(*cc));
            cc->hash = 1;
            ngx_str_set(&cc->key, "Cache-Control");
            ngx_str_set(&cc->value, "no-store");
          }
          return NGX_HTTP_REQUEST_ENTITY_TOO_LARGE;
        }
        rb->body_bytes_seen += bsz;
      }
    }
    if ((rb->flags & AURORA_BODY_CAPTURE_SHA256) && !(rb->flags & AURORA_BODY_SHA256_ABORTED)
        && ngx_buf_in_memory(cl->buf) && cl->buf->last > cl->buf->pos) {
      size_t chunk_len = (size_t)(cl->buf->last - cl->buf->pos);
      if ((uint64_t)chunk_len > rb->max_sha256_bytes - rb->sha256_bytes_seen) {
        rb->flags =
            (uint8_t)((rb->flags & ~AURORA_BODY_CAPTURE_SHA256) | AURORA_BODY_SHA256_ABORTED);
      } else {
        aurora_sha256_update(&rb->sha256_ctx, cl->buf->pos, chunk_len);
        rb->sha256_bytes_seen += (uint64_t)chunk_len;
      }
    }
  }

  return ngx_http_next_request_body_filter(r, in);
}

ngx_int_t ngx_http_gateway_request_body_filter(ngx_http_request_t *r, ngx_chain_t *in) {
  ngx_http_gateway_ctx_t *ctx = ngx_http_get_module_ctx(r, ngx_http_gateway_module);
  if (AURORA_LIKELY(ctx == NULL || ctx->req_body == NULL
                    || (ctx->req_body->flags
                        & (AURORA_BODY_CAPTURE_SHA256 | AURORA_BODY_ENFORCE_LIMIT))
                           == 0)) {
    return ngx_http_next_request_body_filter(r, in);
  }
  return process_request_body_chunks(r, ctx->req_body, in);
}

static AURORA_COLD ngx_int_t start_ingress_body_capture(ngx_http_request_t *r,
                                                        ngx_http_gateway_ctx_t *ctx,
                                                        ngx_str_t host,
                                                        uint64_t t0,
                                                        ngx_flag_t *out_deferred) {
  *out_deferred = 0;

  uint64_t max_sha256_bytes = 0;
  uint64_t max_body_bytes   = 0;
  uint32_t body_flags       = aurora_ingress_body_policy(
      host.data, host.len, r->uri.data, r->uri.len, &max_sha256_bytes, &max_body_bytes);

  if ((body_flags & AURORA_INGRESS_FLAG_REQUIRE_CONTENT_LENGTH) != 0 && r->headers_in.chunked) {
    return NGX_OK;
  }
  if (max_body_bytes > 0 && r->headers_in.content_length_n > 0
      && (uint64_t)r->headers_in.content_length_n > max_body_bytes) {
    return NGX_OK;
  }

  ngx_flag_t need_limit  = max_body_bytes > 0;
  ngx_flag_t need_full   = (body_flags & AURORA_INGRESS_FLAG_BODY_FULL) != 0;
  ngx_flag_t need_prefix = !need_full && ((body_flags & AURORA_INGRESS_FLAG_BODY) != 0);
  ngx_flag_t need_sha256 = (body_flags & AURORA_INGRESS_FLAG_BODY_SHA256) != 0
                           && max_sha256_bytes > 0
                           && (r->headers_in.chunked
                               || (r->headers_in.content_length_n >= 0
                                   && (uint64_t)r->headers_in.content_length_n <= max_sha256_bytes));

  aurora_req_body_t *rb = NULL;
  if (need_limit || need_sha256) {
    rb = ngx_http_gateway_ensure_req_body(r, ctx);
    if (AURORA_UNLIKELY(rb == NULL)) {
      aurora_add_elapsed_ns(&ctx->gateway_ns, t0);
      *out_deferred = 1;
      return NGX_HTTP_INTERNAL_SERVER_ERROR;
    }
    rb->flags = 0;
    if (need_limit) {
      rb->max_body_bytes  = max_body_bytes;
      rb->body_bytes_seen = 0;
      rb->flags          |= AURORA_BODY_ENFORCE_LIMIT;
    }
    if (need_sha256) {
      rb->max_sha256_bytes  = max_sha256_bytes;
      rb->sha256_bytes_seen = 0;
      rb->flags            |= AURORA_BODY_CAPTURE_SHA256;
      aurora_sha256_init(&rb->sha256_ctx);
    }
  }

  if (!need_full && !need_prefix && !need_sha256) {
    return NGX_OK;
  }
  if (need_full) {
    ctx->state_flags |= AURORA_CTX_BODY_NEED_FULL;
  } else if (need_prefix) {
    ctx->state_flags |= AURORA_CTX_BODY_NEED_PREFIX;
  }
  ctx->state_flags |= AURORA_CTX_BODY_WAIT_PENDING;
  *out_deferred = 1;

  ngx_int_t brc = ngx_http_read_client_request_body(r, aurora_ingress_body_handler);
  if (brc == NGX_ERROR || brc >= NGX_HTTP_SPECIAL_RESPONSE) {
    if (rb != NULL) {
      rb->flags &= (uint8_t)~AURORA_BODY_CAPTURE_SHA256;
    }
    ctx->state_flags &=
        (uint16_t)~(AURORA_CTX_BODY_WAIT_PENDING | AURORA_CTX_BODY_NEED_PREFIX
                    | AURORA_CTX_BODY_NEED_FULL);
    aurora_add_elapsed_ns(&ctx->gateway_ns, t0);
    return brc;
  }

  aurora_add_elapsed_ns(&ctx->gateway_ns, t0);
  ngx_http_finalize_request(r, NGX_DONE);
  return NGX_DONE;
}

static AURORA_COLD void apply_rewrite_uri(ngx_http_request_t *r,
                                          const uint8_t *rewrite_uri,
                                          size_t rewrite_path_len,
                                          size_t rewrite_uri_len) {
  size_t path_len = (rewrite_path_len <= rewrite_uri_len) ? rewrite_path_len : rewrite_uri_len;
  r->uri.data     = (u_char *)rewrite_uri;
  r->uri.len      = path_len;
  if (rewrite_uri_len > path_len) {
    r->args.data = (u_char *)(rewrite_uri + path_len);
    r->args.len  = rewrite_uri_len - path_len;
  } else {
    r->args.len  = 0;
    r->args.data = NULL;
  }
  /* QUIRK: Clear valid_unparsed_uri so ngx_http_proxy_module rebuilds upstream URI from r->uri/r->args. */
  r->valid_unparsed_uri = 0;
}

static AURORA_NOINLINE ngx_int_t execute_ingress_phase(ngx_http_request_t *r,
                                                       ngx_http_gateway_ctx_t *ctx) {
  uint64_t t0 =
      (ctx->gateway_ns == 0 && !(ctx->state_flags & AURORA_CTX_BODY_READ_DONE))
          ? ctx->start_ns
          : aurora_monotonic_ns();
  if (!(ctx->state_flags & AURORA_CTX_IN_FLIGHT)) {
    ctx->state_flags |= AURORA_CTX_IN_FLIGHT;
    aurora_in_flight_enter();
  }

  ngx_str_t host = ngx_http_gateway_extract_host(r);
  if (AURORA_UNLIKELY(r == r->main
                      && (r->headers_in.content_length_n > 0 || r->headers_in.chunked)
                      && !(ctx->state_flags & AURORA_CTX_BODY_READ_DONE))) {
    ngx_flag_t deferred = 0;
    ngx_int_t  brc      = start_ingress_body_capture(r, ctx, host, t0, &deferred);
    if (deferred) {
      return brc;
    }
  }

  AuroraHeader        in_hdrs_stack[AURORA_MAX_HEADERS];
  const AuroraHeader *in_hdrs       = in_hdrs_stack;
  uint32_t            in_hdrs_count = 0;
  ngx_http_gateway_collect_headers(
      r->pool, &r->headers_in.headers, in_hdrs_stack, AURORA_MAX_HEADERS, &in_hdrs, &in_hdrs_count);

  const aurora_req_body_t *rb = ctx->req_body;

  AuroraIngressInput in;
  ngx_memzero(&in, sizeof(in));
  in.alloc_fn         = ngx_http_gateway_pool_alloc;
  in.alloc_ctx        = r->pool;
  in.in_headers       = in_hdrs;
  in.in_headers_count = in_hdrs_count;
  if (AURORA_UNLIKELY(ctx->state_flags & AURORA_CTX_BODY_NEED_FULL)) {
    ngx_flag_t full_truncated = 0;
    extract_request_body_full(r, &in.req_body, &in.req_body_len, &full_truncated);
    if (full_truncated) {
      in.in_flags |= AURORA_INGRESS_IN_BODY_TRUNCATED;
    }
  } else if (AURORA_UNLIKELY(ctx->state_flags & AURORA_CTX_BODY_NEED_PREFIX)) {
    ngx_flag_t prefix_truncated = 0;
    extract_request_body_prefix(r, &in.req_body, &in.req_body_len, &prefix_truncated);
    if (prefix_truncated) {
      in.in_flags |= AURORA_INGRESS_IN_BODY_TRUNCATED;
    }
  }
  if (AURORA_UNLIKELY(rb != NULL)) {
    if (rb->flags & AURORA_BODY_SHA256_ABORTED) {
      in.in_flags |= AURORA_INGRESS_IN_BODY_TRUNCATED;
    }
    in.req_body_sha256 = (rb->flags & AURORA_BODY_HAS_SHA256) ? rb->sha256 : NULL;
  }
  if (AURORA_LIKELY(r->connection != NULL)) {
    ngx_http_gateway_extract_ip16(r->connection, in.client_ip);
#if (NGX_HTTP_SSL)
    if (r->connection->ssl != NULL) {
      in.in_flags |= AURORA_INGRESS_IN_HTTPS;
#ifdef AURORA_NGX_FINGERPRINT
      in.ja4        = r->connection->ssl->aurora_ja4;
      in.tls_traits = r->connection->ssl->aurora_tls_traits;
#endif
    }
#endif
  }
  if (r->http_version >= NGX_HTTP_VERSION_30) {
    in.in_flags |= AURORA_INGRESS_IN_HTTP_3;
  } else if (r->http_version >= NGX_HTTP_VERSION_20) {
    in.in_flags    |= AURORA_INGRESS_IN_HTTP_2;
    in.wire_traits  = ngx_http_gateway_read_wire_traits(r);
  } else {
    in.in_flags |= AURORA_INGRESS_IN_HTTP_11;
  }
  in.host           = host.data;
  in.host_len       = host.len;
  in.path           = r->uri.data;
  in.path_len       = r->uri.len;
  in.method         = r->method_name.data;
  in.method_len     = r->method_name.len;
  in.query          = r->args.data;
  in.query_len      = r->args.len;
  in.content_length =
      (r->headers_in.content_length_n > 0) ? (uint64_t)r->headers_in.content_length_n : 0ULL;
  if (r->headers_in.chunked) {
    in.in_flags |= AURORA_INGRESS_IN_CHUNKED;
  }
  if (ctx->request_id == 0ULL) {
    ctx->request_id         = ngx_http_gateway_next_request_id();
    ctx->ingress_time_nanos = ngx_http_gateway_mono_to_unix_ns(t0);
  }
  in.now_unix_nanos = ctx->ingress_time_nanos;
  in.request_id     = ctx->request_id;

  /* QUIRK: aurora_phase_ingress unconditionally zero-initializes out on entry and on panic. */
  AuroraIngressOutcome out;

  if (AURORA_UNLIKELY(aurora_phase_ingress(&in, &out) != 0)) {
    aurora_add_elapsed_ns(&ctx->gateway_ns, t0);
    return NGX_HTTP_INTERNAL_SERVER_ERROR;
  }

  ctx->state_flags  |= AURORA_CTX_INGRESS_DONE;
  ctx->plan_id       = out.plan_id;
  ctx->egress_flags  = out.egress_flags;
  ctx->generation    = out.generation;

  if (AURORA_UNLIKELY(out.action == AURORA_INGRESS_RESPOND)) {
    return send_ingress_response(r, ctx, &out);
  }

  if (out.target_upstream != NULL && out.target_upstream_len > 0) {
    ctx->upstream_target.data = (u_char *)out.target_upstream;
    ctx->upstream_target.len  = out.target_upstream_len;
  }
  if (AURORA_UNLIKELY(out.rewrite_uri != NULL && out.rewrite_path_len > 0)) {
    apply_rewrite_uri(r, out.rewrite_uri, out.rewrite_path_len, out.rewrite_uri_len);
  }
  if (out.headers_count > 0) {
    ngx_http_gateway_apply_header_mutations(
        r->pool, &r->headers_in.headers, out.headers, out.headers_count);
  }

  aurora_add_elapsed_ns(&ctx->gateway_ns, t0);
  return NGX_DECLINED;
}

ngx_int_t ngx_http_gateway_ingress_handler(ngx_http_request_t *r) {
  ngx_http_gateway_loc_conf_t *lcf = ngx_http_get_module_loc_conf(r, ngx_http_gateway_module);
  if (lcf == NULL || !lcf->enabled) {
    return NGX_DECLINED;
  }

  ngx_http_gateway_ctx_t *ctx = ngx_http_gateway_ensure_ctx(r);
  if (AURORA_UNLIKELY(ctx == NULL)) {
    return NGX_HTTP_INTERNAL_SERVER_ERROR;
  }
  if (ctx->state_flags & AURORA_CTX_INGRESS_DONE) {
    return (ctx->state_flags & AURORA_CTX_INGRESS_RESPONDED) ? NGX_DONE : NGX_DECLINED;
  }
  if (AURORA_UNLIKELY(ctx->state_flags & AURORA_CTX_BODY_WAIT_PENDING)) {
    return NGX_DONE;
  }

  return execute_ingress_phase(r, ctx);
}

ngx_int_t ngx_http_gateway_variable_upstream(ngx_http_request_t *r,
                                             ngx_http_variable_value_t *v,
                                             uintptr_t data) {
  (void)data;
  ngx_http_gateway_loc_conf_t *lcf = ngx_http_get_module_loc_conf(r, ngx_http_gateway_module);
  if (lcf == NULL || !lcf->enabled) {
    v->not_found = 1;
    return NGX_OK;
  }

  ngx_http_gateway_ctx_t *ctx = ngx_http_gateway_ensure_ctx(r);
  if (AURORA_UNLIKELY(ctx == NULL)) {
    return NGX_ERROR;
  }
  if (!(ctx->state_flags & AURORA_CTX_INGRESS_DONE)) {
    if (ctx->state_flags & AURORA_CTX_BODY_WAIT_PENDING) {
      v->not_found = 1;
      return NGX_ERROR;
    }
    ngx_int_t rc = execute_ingress_phase(r, ctx);
    if (rc == NGX_ERROR || rc == NGX_DONE || rc >= NGX_HTTP_SPECIAL_RESPONSE
        || (ctx->state_flags & AURORA_CTX_INGRESS_RESPONDED)) {
      v->not_found = 1;
      return NGX_ERROR;
    }
  } else if (ctx->state_flags & AURORA_CTX_INGRESS_RESPONDED) {
    v->not_found = 1;
    return NGX_ERROR;
  }

  ngx_str_t chosen =
      (ctx->upstream_target.len > 0) ? ctx->upstream_target : lcf->default_upstream;
  if (chosen.len == 0 || AURORA_UNLIKELY(chosen.len > AURORA_VAR_MAX_LEN)) {
    v->not_found = 1;
    return NGX_OK;
  }

  /* QUIRK: ngx_http_variable_value_t.len is a 28-bit bitfield; bounded by AURORA_VAR_MAX_LEN above. */
  v->len          = (unsigned)chosen.len;
  v->valid        = 1;
  v->no_cacheable = 0;
  v->not_found    = 0;
  v->data         = chosen.data;
  return NGX_OK;
}
