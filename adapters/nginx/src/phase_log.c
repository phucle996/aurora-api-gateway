#include "gateway.h"

static AURORA_COLD uint64_t fallback_duration_ns(const ngx_http_request_t *r) {
  const ngx_time_t *tp = ngx_timeofday();
  if (tp == NULL || tp->sec < r->start_sec) {
    return 0ULL;
  }
  uint64_t sec_diff = (uint64_t)(tp->sec - r->start_sec);
  if (AURORA_UNLIKELY(sec_diff > (UINT64_MAX - 999000000ULL) / AURORA_NS_PER_SEC)) {
    return UINT64_MAX;
  }
  uint64_t base_ns = sec_diff * AURORA_NS_PER_SEC;
  if (tp->msec >= r->start_msec) {
    uint64_t ms_add = (uint64_t)(tp->msec - r->start_msec) * 1000000ULL;
    return (base_ns > UINT64_MAX - ms_add) ? UINT64_MAX : (base_ns + ms_add);
  }
  uint64_t ms_sub = (uint64_t)(r->start_msec - tp->msec) * 1000000ULL;
  return (base_ns >= ms_sub) ? (base_ns - ms_sub) : 0ULL;
}

static AURORA_NOINLINE ngx_int_t run_log_phase(ngx_http_request_t *r) {
  ngx_http_gateway_ctx_t *ctx  = ngx_http_get_module_ctx(r, ngx_http_gateway_module);
  ngx_str_t               host = ngx_http_gateway_extract_host(r);

  uint64_t now_ns = aurora_monotonic_ns();
  uint64_t duration_ns =
      (AURORA_LIKELY(ctx != NULL && ctx->start_ns != 0 && now_ns >= ctx->start_ns))
          ? (now_ns - ctx->start_ns)
          : fallback_duration_ns(r);

  ngx_uint_t upstream_attempts = 0;
  if (AURORA_LIKELY(r->upstream_states != NULL && r->upstream_states->nelts > 0)) {
    const ngx_http_upstream_state_t *states = r->upstream_states->elts;
    for (ngx_uint_t i = 0; i < r->upstream_states->nelts; i++) {
      if (states[i].peer != NULL) {
        upstream_attempts++;
      }
    }
  }
  ngx_uint_t from_upstream = (upstream_attempts > 0) ? 1U : 0U;
  ngx_uint_t retries       = (upstream_attempts > 1) ? (upstream_attempts - 1U) : 0U;
  if (AURORA_UNLIKELY(retries > AURORA_LOG_FLAGS_RETRY_MAX)) {
    retries = AURORA_LOG_FLAGS_RETRY_MAX;
  }

  ngx_uint_t is_gw =
      ((ctx != NULL && (ctx->state_flags & AURORA_CTX_INGRESS_RESPONDED)) || !from_upstream)
          ? 1U
          : 0U;
#if (NGX_HTTP_SSL)
  ngx_uint_t is_tls = (r->connection != NULL && r->connection->ssl != NULL) ? 1U : 0U;
#else
  ngx_uint_t is_tls = 0U;
#endif
  uint64_t gateway_ns  = duration_ns;
  uint64_t upstream_ns = 0ULL;
  if (!is_gw) {
    gateway_ns  = (ctx != NULL && ctx->gateway_ns <= duration_ns) ? ctx->gateway_ns : duration_ns;
    upstream_ns = duration_ns - gateway_ns;
  }

  AuroraLogInput in;
  if (AURORA_LIKELY(ctx != NULL)) {
    in.generation         = ctx->generation;
    in.plan_id            = ctx->plan_id;
    in.request_id         = ctx->request_id;
    in.ingress_time_nanos = ctx->ingress_time_nanos;
  } else {
    uint64_t unix_now     = (now_ns != 0ULL) ? ngx_http_gateway_mono_to_unix_ns(now_ns) : 0ULL;
    in.generation         = aurora_policy_generation();
    in.plan_id            = UINT32_MAX;
    in.request_id         = 0ULL;
    in.ingress_time_nanos = (unix_now >= duration_ns) ? (unix_now - duration_ns) : unix_now;
  }
  in.status =
      (r->headers_out.status <= UINT16_MAX) ? (uint16_t)r->headers_out.status : UINT16_MAX;
  in.flags = (uint16_t)((is_gw ? AURORA_LOG_FLAG_GATEWAY_RESPONSE : 0U)
                        | (is_tls ? AURORA_LOG_FLAG_TLS : 0U)
                        | ((uint16_t)retries << AURORA_LOG_FLAGS_RETRY_SHIFT));
  in.duration_ns          = duration_ns;
  in.upstream_duration_ns = upstream_ns;
  in.gateway_duration_ns  = gateway_ns;
  in.bytes_in             = (r->request_length > 0) ? (uint64_t)r->request_length : 0ULL;
  in.bytes_out =
      (r->connection != NULL && r->connection->sent > 0) ? (uint64_t)r->connection->sent : 0ULL;
  in.method        = r->method_name.data;
  in.method_len    = r->method_name.len;
  in.host          = host.data;
  in.host_len      = host.len;
  in.path          = (r->unparsed_uri.len > 0) ? r->unparsed_uri.data : r->uri.data;
  in.path_len      = (r->unparsed_uri.len > 0) ? r->unparsed_uri.len : r->uri.len;
  in.client_ip     = (r->connection != NULL) ? r->connection->addr_text.data : NULL;
  in.client_ip_len = (r->connection != NULL) ? r->connection->addr_text.len : 0;

  aurora_phase_log(&in);
  return NGX_OK;
}

ngx_int_t ngx_http_gateway_log_handler(ngx_http_request_t *r) {
  ngx_http_gateway_loc_conf_t *lcf = ngx_http_get_module_loc_conf(r, ngx_http_gateway_module);
  if (lcf == NULL || !lcf->enabled) {
    return NGX_OK;
  }
  return run_log_phase(r);
}
