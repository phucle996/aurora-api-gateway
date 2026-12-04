#include "gateway.h"

static void fill_egress_common(ngx_http_request_t *r,
                               const ngx_http_gateway_ctx_t *ctx,
                               uint8_t stage,
                               uint64_t mono_t0,
                               const AuroraHeader *req_hdrs,
                               uint32_t req_hdrs_cnt,
                               const AuroraHeader *resp_hdrs,
                               uint32_t resp_hdrs_cnt,
                               AuroraEgressInput *ein) {
  ngx_memzero(ein, sizeof(*ein));
  ein->generation      = ctx->generation;
  ein->plan_id         = ctx->plan_id;
  ein->upstream_status = (r->headers_out.status <= UINT16_MAX)
                             ? (uint16_t)r->headers_out.status
                             : UINT16_MAX;
  ein->stage           = stage;
  ein->flags =
      (uint8_t)(((r->headers_out.status == NGX_HTTP_SWITCHING_PROTOCOLS)
                     ? AURORA_EGRESS_IN_WEBSOCKET
                     : 0U)
                | ((r->headers_out.content_encoding != NULL
                    && r->headers_out.content_encoding->value.len > 0)
                       ? AURORA_EGRESS_IN_HAS_CONTENT_ENCODING
                       : 0U)
                | ((r->connection != NULL && r->connection->ssl != NULL)
                       ? AURORA_EGRESS_IN_HTTPS
                       : 0U));
  ein->req_headers        = req_hdrs;
  ein->resp_headers       = resp_hdrs;
  ein->req_headers_count  = req_hdrs_cnt;
  ein->resp_headers_count = resp_hdrs_cnt;

  ngx_str_t host = ngx_http_gateway_extract_host(r);

  ein->host             = host.data;
  ein->host_len         = host.len;
  if (r->unparsed_uri.len > 0) {
    ein->path     = r->unparsed_uri.data;
    ein->path_len = r->unparsed_uri.len;
  } else {
    ein->path     = r->uri.data;
    ein->path_len = r->uri.len;
  }
  ein->method           = r->method_name.data;
  ein->method_len       = r->method_name.len;
  ein->content_type     = r->headers_out.content_type.data;
  ein->content_type_len = r->headers_out.content_type.len;
  /* QUIRK: Unknown upstream Content-Length (e.g. chunked) crosses FFI as SIZE_MAX, not 0. */
  ein->content_length =
      (r->headers_out.content_length_n >= 0) ? (size_t)r->headers_out.content_length_n : SIZE_MAX;
  if (r->headers_in.accept_encoding != NULL) {
    ein->accept_encoding     = r->headers_in.accept_encoding->value.data;
    ein->accept_encoding_len = r->headers_in.accept_encoding->value.len;
  }
  ein->alloc_ctx      = r->pool;
  ein->alloc_fn       = ngx_http_gateway_pool_alloc;
  ein->now_unix_nanos = ngx_http_gateway_mono_to_unix_ns(mono_t0);
}

static ngx_int_t flush_delayed_headers(ngx_http_request_t *r, ngx_http_gateway_ctx_t *ctx) {
  if (!(ctx->state_flags & AURORA_CTX_HEADERS_DELAYED)) {
    return NGX_OK;
  }
  ctx->state_flags &= (uint16_t)~AURORA_CTX_HEADERS_DELAYED;
  return ngx_http_next_header_filter(r);
}

static AURORA_NOINLINE ngx_int_t run_egress_head_phase(ngx_http_request_t *r,
                                                       ngx_http_gateway_ctx_t *ctx) {
  uint64_t t0 = aurora_monotonic_ns();

  AuroraHeader        req_hdrs_stack[AURORA_MAX_HEADERS];
  AuroraHeader        resp_hdrs_stack[AURORA_MAX_HEADERS];
  const AuroraHeader *req_hdrs  = req_hdrs_stack;
  const AuroraHeader *resp_hdrs = resp_hdrs_stack;
  uint32_t            req_cnt   = 0;
  uint32_t            resp_cnt  = 0;
  ngx_http_gateway_collect_headers(
      r->pool, &r->headers_in.headers, req_hdrs_stack, AURORA_MAX_HEADERS, &req_hdrs, &req_cnt);
  ngx_http_gateway_collect_headers(
      r->pool, &r->headers_out.headers, resp_hdrs_stack, AURORA_MAX_HEADERS, &resp_hdrs, &resp_cnt);

  AuroraEgressInput ein;
  fill_egress_common(
      r, ctx, AURORA_EGRESS_STAGE_HEAD, t0, req_hdrs, req_cnt, resp_hdrs, resp_cnt, &ein);

  /* QUIRK: aurora_phase_egress unconditionally zero-initializes out on entry and on panic. */
  AuroraEgressOutcome out;
  if (AURORA_UNLIKELY(aurora_phase_egress(&ein, &out) != 0)) {
    aurora_add_elapsed_ns(&ctx->gateway_ns, t0);
    return ngx_http_next_header_filter(r);
  }

  if (out.headers_count > 0) {
    ngx_http_gateway_apply_response_header_mutations(r, out.headers, out.headers_count);
  }

  if (out.need_body_filter && !r->header_only) {
    aurora_egress_buf_t *eb = ngx_http_gateway_ensure_egress_buf(r, ctx);
    if (AURORA_LIKELY(eb != NULL)) {
      eb->max_compress_body_bytes = out.max_compress_body_bytes
                                        ? out.max_compress_body_bytes
                                        : AURORA_DEFAULT_MAX_COMPRESS_BYTES;
      ctx->state_flags           |= AURORA_CTX_HEADERS_DELAYED;
      r->filter_need_in_memory    = 1;
      aurora_add_elapsed_ns(&ctx->gateway_ns, t0);
      return NGX_OK;
    }
  }

  aurora_add_elapsed_ns(&ctx->gateway_ns, t0);
  return ngx_http_next_header_filter(r);
}

ngx_int_t ngx_http_gateway_header_filter(ngx_http_request_t *r) {
  ngx_http_gateway_loc_conf_t *lcf = ngx_http_get_module_loc_conf(r, ngx_http_gateway_module);
  ngx_http_gateway_ctx_t      *ctx = ngx_http_get_module_ctx(r, ngx_http_gateway_module);

  if (lcf == NULL || !lcf->enabled || ctx == NULL
      || (ctx->state_flags & AURORA_CTX_INGRESS_RESPONDED) || ctx->egress_flags == 0) {
    return ngx_http_next_header_filter(r);
  }

  return run_egress_head_phase(r, ctx);
}

static AURORA_COLD ngx_int_t flush_egress_passthrough(ngx_http_request_t *r,
                                                      ngx_http_gateway_ctx_t *ctx,
                                                      aurora_egress_buf_t *eb,
                                                      ngx_chain_t *cl) {
  ctx->state_flags |= AURORA_CTX_BODY_DONE;
  ctx->egress_buf   = NULL;

  ngx_int_t hrc = flush_delayed_headers(r, ctx);
  if (hrc == NGX_ERROR || hrc > NGX_OK) {
    return hrc;
  }
  if (eb->head != NULL) {
    eb->tail->next    = cl;
    ngx_chain_t *all  = eb->head;
    eb->head          = NULL;
    eb->tail          = NULL;
    return ngx_http_next_body_filter(r, all);
  }
  return ngx_http_next_body_filter(r, cl);
}

static AURORA_NOINLINE ngx_int_t finalize_egress_body_phase(ngx_http_request_t *r,
                                                            ngx_http_gateway_ctx_t *ctx,
                                                            aurora_egress_buf_t *eb) {
  uint64_t t0       = aurora_monotonic_ns();
  ctx->state_flags |= AURORA_CTX_BODY_DONE;

  u_char *flat = NULL;
  if (eb->buffered_bytes > 0) {
    flat = ngx_pnalloc(r->pool, eb->buffered_bytes);
    if (AURORA_UNLIKELY(flat == NULL)) {
      aurora_add_elapsed_ns(&ctx->gateway_ns, t0);
      return NGX_ERROR;
    }
    size_t pos = 0;
    for (ngx_chain_t *cl = eb->head; cl != NULL; cl = cl->next) {
      off_t raw_sz = ngx_buf_size(cl->buf);
      if (raw_sz <= 0) {
        continue;
      }
      size_t blen = (size_t)raw_sz;
      if (AURORA_UNLIKELY(blen > eb->buffered_bytes - pos)) {
        aurora_add_elapsed_ns(&ctx->gateway_ns, t0);
        return NGX_ERROR;
      }
      ngx_memcpy(flat + pos, cl->buf->pos, blen);
      pos += blen;
    }
  }

  AuroraHeader        req_hdrs_stack[AURORA_MAX_HEADERS];
  AuroraHeader        resp_hdrs_stack[AURORA_MAX_HEADERS];
  const AuroraHeader *req_hdrs  = req_hdrs_stack;
  const AuroraHeader *resp_hdrs = resp_hdrs_stack;
  uint32_t            req_cnt   = 0;
  uint32_t            resp_cnt  = 0;
  ngx_http_gateway_collect_headers(
      r->pool, &r->headers_in.headers, req_hdrs_stack, AURORA_MAX_HEADERS, &req_hdrs, &req_cnt);
  ngx_http_gateway_collect_headers(
      r->pool, &r->headers_out.headers, resp_hdrs_stack, AURORA_MAX_HEADERS, &resp_hdrs, &resp_cnt);

  AuroraEgressInput ein;
  fill_egress_common(
      r, ctx, AURORA_EGRESS_STAGE_BODY, t0, req_hdrs, req_cnt, resp_hdrs, resp_cnt, &ein);
  ein.body     = flat;
  ein.body_len = eb->buffered_bytes;

  /* QUIRK: aurora_phase_egress unconditionally zero-initializes out on entry and on panic. */
  AuroraEgressOutcome out;
  ngx_chain_t        *out_chain = eb->head;

  if (aurora_phase_egress(&ein, &out) == 0 && out.action == AURORA_EGRESS_MUTATED) {
    if (out.headers_count > 0) {
      ngx_http_gateway_apply_response_header_mutations(r, out.headers, out.headers_count);
    }
    if (out.out_body != NULL && out.out_body_len > 0
        && AURORA_LIKELY(out.out_body_len <= (size_t)NGX_MAX_OFF_T_VALUE)) {
      ngx_http_clear_content_length(r);
      r->headers_out.content_length_n = (off_t)out.out_body_len;

      ngx_buf_t *ob = ngx_calloc_buf(r->pool);
      if (AURORA_UNLIKELY(ob == NULL)) {
        aurora_add_elapsed_ns(&ctx->gateway_ns, t0);
        return NGX_ERROR;
      }
      ob->pos           = out.out_body;
      ob->last          = out.out_body + out.out_body_len;
      ob->memory        = 1;
      ob->last_buf      = (r == r->main) ? 1 : 0;
      ob->last_in_chain = 1;

      ngx_chain_t *oc = ngx_alloc_chain_link(r->pool);
      if (AURORA_UNLIKELY(oc == NULL)) {
        aurora_add_elapsed_ns(&ctx->gateway_ns, t0);
        return NGX_ERROR;
      }
      oc->buf   = ob;
      oc->next  = NULL;
      out_chain = oc;
    }
  }

  aurora_add_elapsed_ns(&ctx->gateway_ns, t0);

  ngx_int_t hrc = flush_delayed_headers(r, ctx);
  if (hrc == NGX_ERROR || hrc > NGX_OK) {
    return hrc;
  }

  eb->head        = NULL;
  eb->tail        = NULL;
  ctx->egress_buf = NULL;
  return ngx_http_next_body_filter(r, out_chain);
}

static AURORA_NOINLINE ngx_int_t buffer_egress_body_chunks(ngx_http_request_t *r,
                                                           ngx_http_gateway_ctx_t *ctx,
                                                           aurora_egress_buf_t *eb,
                                                           ngx_chain_t *in) {
  size_t     max_cap   = eb->max_compress_body_bytes;
  ngx_flag_t last_seen = 0;

  for (ngx_chain_t *cl = in; cl != NULL; cl = cl->next) {
    if (AURORA_UNLIKELY(cl->buf == NULL)) {
      continue;
    }
    off_t      raw_sz   = ngx_buf_size(cl->buf);
    size_t     blen     = (raw_sz > 0) ? (size_t)raw_sz : 0;
    ngx_flag_t buf_last = (r == r->main)
                              ? cl->buf->last_buf
                              : (cl->buf->last_buf || cl->buf->last_in_chain);

    if (buf_last) {
      last_seen = 1;
    }

    if (AURORA_UNLIKELY((blen > 0 && !ngx_buf_in_memory(cl->buf)) || blen > max_cap
                        || eb->buffered_bytes > max_cap - blen)) {
      return flush_egress_passthrough(r, ctx, eb, cl);
    }

    if (blen > 0 || buf_last) {
      u_char *copy = NULL;
      if (blen > 0) {
        copy = ngx_pnalloc(r->pool, blen);
        if (AURORA_UNLIKELY(copy == NULL)) {
          return NGX_ERROR;
        }
        ngx_memcpy(copy, cl->buf->pos, blen);
        /* QUIRK: Advance source pos to last so ngx_event_pipe recycles upstream buffers. */
        cl->buf->pos = cl->buf->last;
      }
      ngx_buf_t *nb = ngx_calloc_buf(r->pool);
      if (AURORA_UNLIKELY(nb == NULL)) {
        return NGX_ERROR;
      }
      nb->pos           = copy;
      nb->last          = copy + blen;
      nb->memory        = (blen > 0);
      nb->last_buf      = cl->buf->last_buf;
      nb->last_in_chain = cl->buf->last_in_chain;

      ngx_chain_t *nc = ngx_alloc_chain_link(r->pool);
      if (AURORA_UNLIKELY(nc == NULL)) {
        return NGX_ERROR;
      }
      nc->buf  = nb;
      nc->next = NULL;

      if (eb->head == NULL) {
        eb->head = nc;
      } else {
        eb->tail->next = nc;
      }
      eb->tail            = nc;
      eb->buffered_bytes += blen;
    }
  }

  if (!last_seen) {
    return NGX_OK;
  }

  return finalize_egress_body_phase(r, ctx, eb);
}

ngx_int_t ngx_http_gateway_body_filter(ngx_http_request_t *r, ngx_chain_t *in) {
  ngx_http_gateway_ctx_t *ctx = ngx_http_get_module_ctx(r, ngx_http_gateway_module);

  if (AURORA_LIKELY(ctx == NULL || ctx->egress_buf == NULL
                    || (ctx->state_flags & AURORA_CTX_BODY_DONE) || in == NULL)) {
    return ngx_http_next_body_filter(r, in);
  }

  ngx_http_gateway_loc_conf_t *lcf = ngx_http_get_module_loc_conf(r, ngx_http_gateway_module);
  if (AURORA_UNLIKELY(lcf == NULL || !lcf->enabled)) {
    return ngx_http_next_body_filter(r, in);
  }

  return buffer_egress_body_chunks(r, ctx, ctx->egress_buf, in);
}
