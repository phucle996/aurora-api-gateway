/*
 *  [1. Header Filter]
 *    header_filter(r) --[!enabled | !ctx | ingress_responded | egress_flags==0]--> tail jmp next_header_filter
 *         | (0B fast frame)
 *         v
 *    run_egress_head_phase [NOINLINE] --> aurora_phase_egress(HEAD) + gateway_ns
 *         |-- need_body_filter == 0 ----> next_header_filter(r)
 *         '-- need_body_filter == 1 ----> hold (headers_delayed=1, filter_need_in_memory=1)
 *
 *  [2. Body Filter State Machine]
 *    body_filter(r, in) --[!ctx | !need_body_filter | body_done | !in]--> next_body_filter
 *         |
 *         '--[!lcf | !enabled]--> next_body_filter
 *         '-- buffer_egress_body_chunks [NOINLINE]
 *               |-- !in_memory OR +blen > max_cap --> flush delayed headers + stream raw chain
 *               |-- !last_seen                    --> copy chunk to r->pool -> NGX_OK (buffer)
 *               '--  last_seen                    --> finalize_egress_body_phase [NOINLINE]
 *                                                 --> aurora_phase_egress(BODY) + gateway_ns
 *                                                 --> update Content-Length
 *                                                 --> flush_delayed_headers
 *                                                 --> next_body_filter(out_chain)
 */

#include "gateway.h"

static void fill_egress_common(ngx_http_request_t *r,
                               const ngx_http_gateway_ctx_t *ctx,
                               uint32_t stage,
                               uint64_t mono_t0,
                               const AuroraHeader *req_hdrs,
                               uint32_t req_hdrs_cnt,
                               const AuroraHeader *resp_hdrs,
                               uint32_t resp_hdrs_cnt,
                               AuroraEgressInput *ein) {
  ngx_memzero(ein, sizeof(*ein));
  ein->stage               = stage;
  ein->plan_id             = ctx->plan_id;
  ein->generation          = ctx->generation;
  ein->upstream_status     = (uint32_t)r->headers_out.status;
  ein->is_websocket        = (r->headers_out.status == NGX_HTTP_SWITCHING_PROTOCOLS) ? 1 : 0;
  ein->has_content_encoding =
      (r->headers_out.content_encoding != NULL && r->headers_out.content_encoding->value.len > 0)
          ? 1
          : 0;
  ein->req_headers         = req_hdrs;
  ein->req_headers_count   = req_hdrs_cnt;
  ein->resp_headers        = resp_hdrs;
  ein->resp_headers_count  = resp_hdrs_cnt;

  ngx_str_t host = ngx_http_gateway_extract_host(r);

  ein->host             = host.data;
  ein->host_len         = host.len;
  ein->path             = r->uri.data;
  ein->path_len         = r->uri.len;
  ein->method           = r->method_name.data;
  ein->method_len       = r->method_name.len;
  ein->query            = r->args.data;
  ein->query_len        = r->args.len;
  ein->content_type     = r->headers_out.content_type.data;
  ein->content_type_len = r->headers_out.content_type.len;
  /* Unknown upstream Content-Length (e.g. chunked) must cross as SIZE_MAX, never 0 bytes. */
  ein->content_length =
      (r->headers_out.content_length_n >= 0) ? (size_t)r->headers_out.content_length_n : (size_t)-1;
  if (r->headers_in.accept_encoding != NULL) {
    ein->accept_encoding     = r->headers_in.accept_encoding->value.data;
    ein->accept_encoding_len = r->headers_in.accept_encoding->value.len;
  }
  ein->alloc_ctx      = r->pool;
  ein->alloc_fn       = ngx_http_gateway_pool_alloc;
  ein->now_unix_nanos = ngx_http_gateway_mono_to_unix_ns(mono_t0);
}

static ngx_int_t flush_delayed_headers(ngx_http_request_t *r, ngx_http_gateway_ctx_t *ctx) {
  if (!ctx->headers_delayed) {
    return NGX_OK;
  }
  ctx->headers_delayed = 0;
  return ngx_http_next_header_filter(r);
}

/* Isolated noinline frame prevents 8 KiB stack probing when gateway is off/responded. */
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

  AuroraEgressOutcome out;
  ngx_memzero(&out, sizeof(out));
  /* Fail open on FFI error so downstream clients still receive the raw upstream headers. */
  if (aurora_phase_egress(&ein, &out) != 0) {
    uint64_t t1 = aurora_monotonic_ns();
    if (t1 > t0) {
      ctx->gateway_ns += (t1 - t0);
    }
    return ngx_http_next_header_filter(r);
  }

  if (out.headers_count > 0) {
    ngx_http_gateway_apply_response_header_mutations(r, out.headers, out.headers_count);
  }

  ctx->compression_algo        = out.compression_algo;
  ctx->need_body_filter        = (ngx_flag_t)out.need_body_filter;
  ctx->max_compress_body_bytes = out.max_compress_body_bytes
                                     ? out.max_compress_body_bytes
                                     : AURORA_DEFAULT_MAX_COMPRESS_BYTES;

  /* Delay emitting headers until body compression finishes unless r->header_only (HEAD/204/304). */
  if (ctx->need_body_filter && !r->header_only) {
    ctx->headers_delayed     = 1;
    r->filter_need_in_memory = 1;
    uint64_t t1 = aurora_monotonic_ns();
    if (t1 > t0) {
      ctx->gateway_ns += (t1 - t0);
    }
    return NGX_OK;
  }
  ctx->need_body_filter = 0;

  uint64_t t1 = aurora_monotonic_ns();
  if (t1 > t0) {
    ctx->gateway_ns += (t1 - t0);
  }
  return ngx_http_next_header_filter(r);
}

ngx_int_t ngx_http_gateway_header_filter(ngx_http_request_t *r) {
  ngx_http_gateway_loc_conf_t *lcf = ngx_http_get_module_loc_conf(r, ngx_http_gateway_module);
  ngx_http_gateway_ctx_t      *ctx = ngx_http_get_module_ctx(r, ngx_http_gateway_module);

  if (lcf == NULL || !lcf->enabled || ctx == NULL || ctx->ingress_responded
      || ctx->egress_flags == 0) {
    return ngx_http_next_header_filter(r);
  }

  return run_egress_head_phase(r, ctx);
}

/* Isolated noinline frame keeps streaming pass-through chunks at < 128 B stack footprint. */
static AURORA_NOINLINE ngx_int_t finalize_egress_body_phase(ngx_http_request_t *r,
                                                            ngx_http_gateway_ctx_t *ctx) {
  uint64_t t0    = aurora_monotonic_ns();
  ctx->body_done = 1;

  u_char *flat = NULL;
  if (ctx->buffered_bytes > 0) {
    flat = ngx_pnalloc(r->pool, ctx->buffered_bytes);
    if (flat == NULL) {
      uint64_t t1 = aurora_monotonic_ns();
      if (t1 > t0) {
        ctx->gateway_ns += (t1 - t0);
      }
      return NGX_ERROR;
    }
    size_t pos = 0;
    for (ngx_chain_t *cl = ctx->buffered_head; cl != NULL; cl = cl->next) {
      size_t blen = (size_t)ngx_buf_size(cl->buf);
      if (blen > 0) {
        ngx_memcpy(flat + pos, cl->buf->pos, blen);
        pos += blen;
      }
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
  ein.body             = flat;
  ein.body_len         = ctx->buffered_bytes;
  ein.compression_algo = ctx->compression_algo;

  AuroraEgressOutcome out;
  ngx_memzero(&out, sizeof(out));
  ngx_chain_t *out_chain = ctx->buffered_head;

  if (aurora_phase_egress(&ein, &out) == 0 && out.action == AURORA_EGRESS_MUTATED) {
    if (out.headers_count > 0) {
      ngx_http_gateway_apply_response_header_mutations(r, out.headers, out.headers_count);
    }
    if (out.out_body != NULL && out.out_body_len > 0) {
      /* Clear upstream Content-Length before writing transformed size so HTTP/1.1 framing stays exact. */
      ngx_http_clear_content_length(r);
      r->headers_out.content_length_n = (off_t)out.out_body_len;

      ngx_buf_t *ob = ngx_calloc_buf(r->pool);
      if (ob == NULL) {
        uint64_t t1 = aurora_monotonic_ns();
        if (t1 > t0) {
          ctx->gateway_ns += (t1 - t0);
        }
        return NGX_ERROR;
      }
      ob->pos           = out.out_body;
      ob->last          = out.out_body + out.out_body_len;
      ob->memory        = 1;
      ob->last_buf      = (r == r->main) ? 1 : 0;
      ob->last_in_chain = 1;

      ngx_chain_t *oc = ngx_alloc_chain_link(r->pool);
      if (oc == NULL) {
        uint64_t t1 = aurora_monotonic_ns();
        if (t1 > t0) {
          ctx->gateway_ns += (t1 - t0);
        }
        return NGX_ERROR;
      }
      oc->buf   = ob;
      oc->next  = NULL;
      out_chain = oc;
    }
  }

  uint64_t t1 = aurora_monotonic_ns();
  if (t1 > t0) {
    ctx->gateway_ns += (t1 - t0);
  }

  ngx_int_t hrc = flush_delayed_headers(r, ctx);
  if (hrc == NGX_ERROR || hrc > NGX_OK) {
    return hrc;
  }

  ctx->buffered_head = NULL;
  ctx->buffered_tail = NULL;
  return ngx_http_next_body_filter(r, out_chain);
}

/* Isolated noinline frame keeps pass-through body chunks free of loc_conf & buffering code. */
static AURORA_NOINLINE ngx_int_t buffer_egress_body_chunks(ngx_http_request_t *r,
                                                           ngx_http_gateway_ctx_t *ctx,
                                                           ngx_chain_t *in) {
  size_t     max_cap   = ctx->max_compress_body_bytes;
  ngx_flag_t last_seen = 0;

  for (ngx_chain_t *cl = in; cl != NULL; cl = cl->next) {
    off_t      raw_sz   = ngx_buf_size(cl->buf);
    size_t     blen     = (raw_sz > 0) ? (size_t)raw_sz : 0;
    ngx_flag_t buf_last = (r == r->main)
                              ? cl->buf->last_buf
                              : (cl->buf->last_buf || cl->buf->last_in_chain);

    if (buf_last) {
      last_seen = 1;
    }

    /* Fail open to unbuffered streaming on file-backed buffers or when body exceeds max_cap. */
    if ((blen > 0 && !ngx_buf_in_memory(cl->buf))
        || blen > max_cap || ctx->buffered_bytes > max_cap - blen) {
      ctx->need_body_filter = 0;
      ctx->compression_algo = AURORA_COMP_NONE;
      ngx_int_t hrc         = flush_delayed_headers(r, ctx);
      if (hrc == NGX_ERROR || hrc > NGX_OK) {
        return hrc;
      }
      if (ctx->buffered_head != NULL) {
        ctx->buffered_tail->next = cl;
        ngx_chain_t *all         = ctx->buffered_head;
        ctx->buffered_head       = NULL;
        ctx->buffered_tail       = NULL;
        return ngx_http_next_body_filter(r, all);
      }
      return ngx_http_next_body_filter(r, cl);
    }

    if (blen > 0 || buf_last) {
      u_char *copy = NULL;
      /* Upstream buffers are reused by nginx event loops after returning NGX_OK, so clone bytes into r->pool. */
      if (blen > 0) {
        copy = ngx_pnalloc(r->pool, blen);
        if (copy == NULL) {
          return NGX_ERROR;
        }
        ngx_memcpy(copy, cl->buf->pos, blen);
        /* Advance source buffer pos to last so ngx_event_pipe can recycle busy upstream buffers. */
        cl->buf->pos = cl->buf->last;
      }
      ngx_buf_t *nb = ngx_calloc_buf(r->pool);
      if (nb == NULL) {
        return NGX_ERROR;
      }
      nb->pos           = copy;
      nb->last          = copy + blen;
      nb->memory        = (blen > 0);
      nb->last_buf      = cl->buf->last_buf;
      nb->last_in_chain = cl->buf->last_in_chain;

      ngx_chain_t *nc = ngx_alloc_chain_link(r->pool);
      if (nc == NULL) {
        return NGX_ERROR;
      }
      nc->buf  = nb;
      nc->next = NULL;

      if (ctx->buffered_head == NULL) {
        ctx->buffered_head = nc;
      } else {
        ctx->buffered_tail->next = nc;
      }
      ctx->buffered_tail   = nc;
      ctx->buffered_bytes += blen;
    }
  }

  if (!last_seen) {
    return NGX_OK;
  }

  return finalize_egress_body_phase(r, ctx);
}

ngx_int_t ngx_http_gateway_body_filter(ngx_http_request_t *r, ngx_chain_t *in) {
  ngx_http_gateway_ctx_t *ctx = ngx_http_get_module_ctx(r, ngx_http_gateway_module);

  if (AURORA_LIKELY(ctx == NULL || !ctx->need_body_filter || ctx->body_done || in == NULL)) {
    return ngx_http_next_body_filter(r, in);
  }

  ngx_http_gateway_loc_conf_t *lcf = ngx_http_get_module_loc_conf(r, ngx_http_gateway_module);
  if (AURORA_UNLIKELY(lcf == NULL || !lcf->enabled)) {
    return ngx_http_next_body_filter(r, in);
  }

  return buffer_egress_body_chunks(r, ctx, in);
}
