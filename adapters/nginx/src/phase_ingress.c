/*
 *  NGX_HTTP_ACCESS_PHASE
 *    |
 *    v
 *  ingress_handler(r) --[!enabled]------> NGX_DECLINED
 *    |                 --[ingress_done]--> NGX_DONE / NGX_DECLINED
 *    | (0-probe fast exit)
 *    v
 *  execute_ingress_phase(r, ctx)  [AURORA_NOINLINE, 5.5 KiB frame]
 *    |--> aurora_in_flight_enter()
 *    |--> aurora_phase_ingress(&in, &out)
 *           |
 *           +--[RESPOND]--> send_header
 *           |                 |-- header_only/err --> finalize_request -> NGX_DONE
 *           |                 |-- body_len == 0   --> send_special(LAST) -> finalize -> DONE
 *           |                 '-- body_len > 0    --> output_filter(chain) -> finalize -> DONE
 *           |
 *           '--[ALLOW]----> upstream_target, rewrite(r->uri, r->args), dirty headers
 *                             --> NGX_DECLINED (next NGINX phase)
 */

#include "gateway.h"

static ngx_int_t send_ingress_response(ngx_http_request_t *r,
                                       ngx_http_gateway_ctx_t *ctx,
                                       const AuroraIngressOutcome *out) {
  ngx_int_t status = (ngx_int_t)(out->respond_status ? out->respond_status : NGX_HTTP_FORBIDDEN);
  /* Mark responded before filtering so Phase 2 skips egress transforms on gateway-generated replies. */
  ctx->ingress_responded = 1;

  r->headers_out.status = (ngx_uint_t)status;
  ngx_http_gateway_apply_response_header_mutations(r, out->headers, out->headers_count);

  if (out->respond_kind == AURORA_RESPOND_REDIRECT && out->location != NULL
      && out->location_len > 0) {
    ngx_table_elt_t *loc = ngx_list_push(&r->headers_out.headers);
    if (loc != NULL) {
      ngx_memzero(loc, sizeof(*loc));
      loc->hash       = 1;
      ngx_str_set(&loc->key, "Location");
      loc->value.len  = out->location_len;
      loc->value.data = (u_char *)out->location;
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

  if (status == NGX_HTTP_NO_CONTENT || status == NGX_HTTP_NOT_MODIFIED) {
    ngx_http_clear_content_length(r);
  } else {
    r->headers_out.content_length_n = (off_t)out->respond_body_len;
  }
  ngx_int_t rc = ngx_http_send_header(r);

  /*
   * ngx_http_core_access_phase exits run_phases cleanly on NGX_DONE without calling
   * ngx_http_finalize_request; finalize explicitly here so LOG_PHASE, keep-alive reuse,
   * HTTP/2 END_STREAM, and NGX_AGAIN write-event continuation all execute properly.
   */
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
  if (b == NULL) {
    /* Headers are already on the wire; finalize with NGX_ERROR instead of returning a second 500. */
    ngx_http_finalize_request(r, NGX_ERROR);
    return NGX_DONE;
  }
  b->pos      = (u_char *)out->respond_body;
  b->last     = (u_char *)out->respond_body + out->respond_body_len;
  b->memory   = 1;
  /* Subrequests must not emit last_buf so NGINX does not prematurely terminate the main stream. */
  b->last_buf      = (r == r->main) ? 1 : 0;
  b->last_in_chain = 1;

  ngx_chain_t chain;
  chain.buf  = b;
  chain.next = NULL;

  ngx_int_t out_rc = ngx_http_output_filter(r, &chain);
  ngx_http_finalize_request(r, out_rc);
  return NGX_DONE;
}

static void aurora_ingress_body_handler(ngx_http_request_t *r) {
  ngx_http_gateway_ctx_t *ctx = ngx_http_get_module_ctx(r, ngx_http_gateway_module);
  if (ctx == NULL) {
    return;
  }
  if (ctx->capture_body_sha256 && !ctx->sha256_aborted) {
    aurora_sha256_finish(&ctx->sha256_ctx, ctx->body_sha256);
    ctx->has_body_sha256 = 1;
  }
  ctx->capture_body_prefix = 0;
  ctx->capture_body_sha256 = 0;
  ctx->body_read_done      = 1;
  ctx->body_wait_pending   = 0;
  r->preserve_body         = 1;
  r->write_event_handler   = ngx_http_core_run_phases;
  ngx_http_core_run_phases(r);
}

ngx_int_t ngx_http_gateway_request_body_filter(ngx_http_request_t *r, ngx_chain_t *in) {
  ngx_http_gateway_ctx_t *ctx = ngx_http_get_module_ctx(r, ngx_http_gateway_module);
  if (ctx == NULL || (!ctx->capture_body_prefix && !ctx->capture_body_sha256)) {
    return ngx_http_next_request_body_filter(r, in);
  }

  for (ngx_chain_t *cl = in; cl != NULL; cl = cl->next) {
    if (cl->buf == NULL || !ngx_buf_in_memory(cl->buf)) {
      continue;
    }
    size_t chunk_len = (size_t)(cl->buf->last - cl->buf->pos);
    if (chunk_len == 0) {
      continue;
    }

    if (ctx->capture_body_prefix) {
      if (ctx->body_prefix == NULL) {
        size_t cap = AURORA_INGRESS_MAX_BODY_BYTES;
        if (!r->headers_in.chunked && r->headers_in.content_length_n > 0
            && (size_t)r->headers_in.content_length_n < cap) {
          cap = (size_t)r->headers_in.content_length_n;
        }
        ctx->body_prefix = ngx_pnalloc(r->pool, cap);
        if (ctx->body_prefix == NULL) {
          ctx->capture_body_prefix = 0;
        } else {
          ctx->body_prefix_cap = cap;
        }
      }
      if (ctx->body_prefix != NULL) {
        size_t remain = ctx->body_prefix_cap - ctx->body_prefix_len;
        size_t take   = (chunk_len < remain) ? chunk_len : remain;
        if (take > 0) {
          ngx_memcpy(ctx->body_prefix + ctx->body_prefix_len, cl->buf->pos, take);
          ctx->body_prefix_len += take;
        }
        if (take < chunk_len) {
          ctx->body_prefix_truncated = 1;
          ctx->capture_body_prefix   = 0;
        }
      }
    }

    if (ctx->capture_body_sha256 && !ctx->sha256_aborted) {
      if ((uint64_t)chunk_len > ctx->max_sha256_bytes - ctx->sha256_bytes_seen) {
        ctx->sha256_aborted      = 1;
        ctx->capture_body_sha256 = 0;
      } else {
        aurora_sha256_update(&ctx->sha256_ctx, cl->buf->pos, chunk_len);
        ctx->sha256_bytes_seen += (uint64_t)chunk_len;
      }
    }

    if (!ctx->capture_body_prefix && !ctx->capture_body_sha256) {
      break;
    }
  }

  return ngx_http_next_request_body_filter(r, in);
}

/* Isolated noinline frame avoids 5.5 KiB stack probe when gateway is off or already resolved. */
static AURORA_NOINLINE ngx_int_t execute_ingress_phase(ngx_http_request_t *r,
                                                       ngx_http_gateway_ctx_t *ctx) {
  uint64_t t0 =
      (ctx->gateway_ns == 0 && !ctx->body_read_done) ? ctx->start_ns : aurora_monotonic_ns();
  if (!ctx->in_flight_active) {
    ctx->in_flight_active = 1;
    aurora_in_flight_enter();
  }

  ngx_str_t host = ngx_http_gateway_extract_host(r);
  ngx_flag_t has_req_body =
      (r == r->main && (r->headers_in.content_length_n > 0 || r->headers_in.chunked)) ? 1 : 0;

  if (has_req_body && !ctx->body_read_done) {
    uint64_t max_sha256_bytes = 0;
    uint32_t body_flags       = aurora_ingress_body_policy(
        host.data, host.len, r->uri.data, r->uri.len, &max_sha256_bytes);

    ngx_flag_t need_prefix = (body_flags & AURORA_INGRESS_FLAG_BODY) != 0;
    ngx_flag_t need_sha256 = (body_flags & AURORA_INGRESS_FLAG_BODY_SHA256) != 0
        && max_sha256_bytes > 0
        && (r->headers_in.chunked || (uint64_t)r->headers_in.content_length_n <= max_sha256_bytes);

    if (need_prefix || need_sha256) {
      ctx->capture_body_prefix   = need_prefix;
      ctx->body_prefix_truncated = 0;
      ctx->capture_body_sha256   = need_sha256;
      ctx->max_sha256_bytes    = max_sha256_bytes;
      ctx->sha256_bytes_seen   = 0;
      ctx->sha256_aborted      = 0;
      if (need_sha256) {
        aurora_sha256_init(&ctx->sha256_ctx);
      }
      ctx->body_wait_pending = 1;

      ngx_int_t brc = ngx_http_read_client_request_body(r, aurora_ingress_body_handler);
      if (brc == NGX_ERROR || brc >= NGX_HTTP_SPECIAL_RESPONSE) {
        ctx->capture_body_prefix = 0;
        ctx->capture_body_sha256 = 0;
        ctx->body_wait_pending   = 0;
        uint64_t t1 = aurora_monotonic_ns();
        if (t1 > t0) {
          ctx->gateway_ns += (t1 - t0);
        }
        return brc;
      }
      uint64_t t1 = aurora_monotonic_ns();
      if (t1 > t0) {
        ctx->gateway_ns += (t1 - t0);
      }
      ngx_http_finalize_request(r, NGX_DONE);
      return NGX_DONE;
    }
  }

  AuroraHeader        in_hdrs_stack[AURORA_MAX_HEADERS];
  const AuroraHeader *in_hdrs       = in_hdrs_stack;
  uint32_t            in_hdrs_count = 0;
  ngx_http_gateway_collect_headers(
      r->pool, &r->headers_in.headers, in_hdrs_stack, AURORA_MAX_HEADERS, &in_hdrs, &in_hdrs_count);

  ngx_str_t client_ip = r->connection->addr_text;

  AuroraIngressInput in;
  ngx_memzero(&in, sizeof(in));
  in.alloc_fn         = ngx_http_gateway_pool_alloc;
  in.alloc_ctx        = r->pool;
  in.in_headers       = in_hdrs;
  in.in_headers_count = in_hdrs_count;
  if (ctx->body_prefix_truncated || ctx->sha256_aborted) {
    in.in_flags |= AURORA_INGRESS_IN_BODY_TRUNCATED;
  }
  in.client_ip        = client_ip.data;
  in.client_ip_len    = client_ip.len;
  in.host             = host.data;
  in.host_len         = host.len;
  in.path             = r->uri.data;
  in.path_len         = r->uri.len;
  in.method           = r->method_name.data;
  in.method_len       = r->method_name.len;
  in.query            = r->args.data;
  in.query_len        = r->args.len;
  in.content_length   =
      (r->headers_in.content_length_n > 0) ? (uint64_t)r->headers_in.content_length_n : 0;
  in.header_length    = (uint64_t)r->request_length;
#if (NGX_HTTP_SSL)
  in.is_https         = (r->connection->ssl != NULL) ? 1 : 0;
#endif
  in.is_websocket     = (r->headers_in.upgrade != NULL) ? 1 : 0;
  in.req_body         = ctx->body_prefix;
  in.req_body_len     = ctx->body_prefix_len;
  in.req_body_sha256  = ctx->has_body_sha256 ? ctx->body_sha256 : NULL;
  in.now_unix_nanos   = ngx_http_gateway_mono_to_unix_ns(t0);

  AuroraIngressOutcome out;
  ngx_memzero(&out, sizeof(out));

  if (aurora_phase_ingress(&in, &out) != 0) {
    uint64_t t1 = aurora_monotonic_ns();
    if (t1 > t0) {
      ctx->gateway_ns += (t1 - t0);
    }
    return NGX_HTTP_INTERNAL_SERVER_ERROR;
  }

  ctx->ingress_done       = 1;
  ctx->plan_id            = out.plan_id;
  ctx->egress_flags       = out.egress_flags;
  ctx->generation         = out.generation;
  ctx->request_id         = out.request_id;
  ctx->ingress_time_nanos = out.ingress_time_nanos;

  if (out.action == AURORA_INGRESS_RESPOND) {
    return send_ingress_response(r, ctx, &out);
  }

  if (out.target_upstream != NULL && out.target_upstream_len > 0) {
    ctx->upstream_target.data = (u_char *)out.target_upstream;
    ctx->upstream_target.len  = out.target_upstream_len;
  }
  if (out.rewrite_uri != NULL && out.rewrite_uri_len > 0) {
    const u_char *qmark = ngx_strlchr((u_char *)out.rewrite_uri,
                                      (u_char *)out.rewrite_uri + out.rewrite_uri_len, '?');
    if (qmark != NULL) {
      r->uri.data  = (u_char *)out.rewrite_uri;
      r->uri.len   = (size_t)(qmark - out.rewrite_uri);
      r->args.data = (u_char *)(qmark + 1);
      r->args.len  = out.rewrite_uri_len - r->uri.len - 1;
    } else {
      r->uri.data  = (u_char *)out.rewrite_uri;
      r->uri.len   = out.rewrite_uri_len;
      r->args.len  = 0;
      r->args.data = NULL;
    }
    /* Force ngx_http_proxy_module to rebuild upstream URI from r->uri/r->args rather than unparsed_uri. */
    r->valid_unparsed_uri = 0;
  }
  if (out.headers_count > 0) {
    ngx_http_gateway_apply_header_mutations(
        r->pool, &r->headers_in.headers, out.headers, out.headers_count);
  }

  uint64_t t1 = aurora_monotonic_ns();
  if (t1 > t0) {
    ctx->gateway_ns += (t1 - t0);
  }
  return NGX_DECLINED;
}

ngx_int_t ngx_http_gateway_ingress_handler(ngx_http_request_t *r) {
  ngx_http_gateway_loc_conf_t *lcf = ngx_http_get_module_loc_conf(r, ngx_http_gateway_module);
  if (lcf == NULL || !lcf->enabled) {
    return NGX_DECLINED;
  }

  ngx_http_gateway_ctx_t *ctx = ngx_http_gateway_ensure_ctx(r);
  if (ctx == NULL) {
    return NGX_HTTP_INTERNAL_SERVER_ERROR;
  }
  /* Guard against re-evaluation during internal redirects or $gateway_upstream pre-resolution. */
  if (ctx->ingress_done) {
    return ctx->ingress_responded ? NGX_DONE : NGX_DECLINED;
  }
  if (ctx->body_wait_pending) {
    return NGX_DONE;
  }

  return execute_ingress_phase(r, ctx);
}

ngx_int_t ngx_http_gateway_variable_upstream(ngx_http_request_t *r,
                                             ngx_http_variable_value_t *v,
                                             uintptr_t data) {
  ngx_http_gateway_loc_conf_t *lcf = ngx_http_get_module_loc_conf(r, ngx_http_gateway_module);
  if (lcf == NULL || !lcf->enabled) {
    v->not_found = 1;
    return NGX_OK;
  }

  ngx_http_gateway_ctx_t *ctx = ngx_http_gateway_ensure_ctx(r);
  if (ctx == NULL) {
    return NGX_ERROR;
  }
  /* Call execute_ingress_phase directly because enabled + ctx are already verified above. */
  if (!ctx->ingress_done) {
    if (ctx->body_wait_pending) {
      v->not_found = 1;
      return NGX_ERROR;
    }
    ngx_int_t rc = execute_ingress_phase(r, ctx);
    if (rc == NGX_ERROR || rc == NGX_DONE || rc >= NGX_HTTP_SPECIAL_RESPONSE || ctx->ingress_responded) {
      v->not_found = 1;
      return NGX_ERROR;
    }
  } else if (ctx->ingress_responded) {
    v->not_found = 1;
    return NGX_ERROR;
  }

  ngx_str_t chosen =
      (ctx->upstream_target.len > 0) ? ctx->upstream_target : lcf->default_upstream;
  if (chosen.len == 0) {
    v->not_found = 1;
    return NGX_OK;
  }

  v->len          = (unsigned)chosen.len;
  v->valid        = 1;
  v->no_cacheable = 0;
  v->not_found    = 0;
  v->data         = chosen.data;
  return NGX_OK;
}
