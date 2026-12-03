/*
 *  [Phase 3 Telemetry]
 *    NGX_HTTP_LOG_PHASE --> log_handler(r)
 *                             |-- clock_gettime(MONOTONIC) - start_ns -> duration_ns
 *                             |-- gateway_ns (ingress + egress active FFI/filter slices)
 *                             |-- r->upstream_states                  -> from_upstream, retries -> flags[15:8]
 *                             |-- duration_ns - gateway_ns            -> upstream_ns (or 0)
 *                             |-- r->connection->ssl != NULL          -> AURORA_LOG_FLAG_TLS
 *                             '-- ingress_responded || !from_upstream -> AURORA_LOG_FLAG_GATEWAY_RESPONSE
 *                                   |
 *                                   v
 *                             aurora_phase_log(&in)  [unconditional emit]
 *
 *  [50ms Policy Sync Loop]
 *    sync_timer_handler(ev) --> aurora_policy_sync()
 *                                 |
 *                                 '-- [!ngx_exiting && !ngx_terminate] --(50ms)--> loop
 */

#include "gateway.h"

void ngx_http_gateway_policy_sync_timer_handler(ngx_event_t *ev) {
  ngx_http_gateway_sync_clock();
  aurora_policy_sync();
  /* Stop re-arming during graceful quit/shutdown so worker event loops drain cleanly. */
  if (!ngx_exiting && !ngx_terminate) {
    ngx_add_timer(ev, 50);
  }
}

ngx_int_t ngx_http_gateway_log_handler(ngx_http_request_t *r) {
  ngx_http_gateway_loc_conf_t *lcf = ngx_http_get_module_loc_conf(r, ngx_http_gateway_module);
  if (lcf == NULL || !lcf->enabled) {
    return NGX_OK;
  }

  ngx_http_gateway_ctx_t *ctx  = ngx_http_get_module_ctx(r, ngx_http_gateway_module);
  ngx_str_t               host = ngx_http_gateway_extract_host(r);

  uint64_t duration_ns = 0;
  uint64_t now_ns      = aurora_monotonic_ns();
  if (ctx != NULL && ctx->start_ns != 0 && now_ns >= ctx->start_ns) {
    duration_ns = now_ns - ctx->start_ns;
  } else {
    ngx_time_t    *tp = ngx_timeofday();
    ngx_msec_int_t ms = (ngx_msec_int_t)(
        (tp->sec - r->start_sec) * 1000 + (tp->msec - r->start_msec));
    if (ms > 0) {
      duration_ns = (uint64_t)ms * 1000000ULL;
    }
  }

  ngx_uint_t upstream_attempts = 0;
  if (r->upstream_states != NULL && r->upstream_states->nelts > 0) {
    ngx_http_upstream_state_t *states = r->upstream_states->elts;
    for (ngx_uint_t i = 0; i < r->upstream_states->nelts; i++) {
      if (states[i].peer != NULL) {
        upstream_attempts++;
      }
    }
  }
  ngx_uint_t from_upstream = (upstream_attempts > 0) ? 1 : 0;
  ngx_uint_t retries       = (upstream_attempts > 1) ? (upstream_attempts - 1) : 0;
  if (retries > AURORA_LOG_FLAGS_RETRY_MAX) {
    retries = AURORA_LOG_FLAGS_RETRY_MAX;
  }

  ngx_uint_t is_gw = ((ctx != NULL && ctx->ingress_responded) || !from_upstream) ? 1 : 0;
#if (NGX_HTTP_SSL)
  ngx_uint_t is_tls = (r->connection->ssl != NULL) ? 1 : 0;
#else
  ngx_uint_t is_tls = 0;
#endif
  uint64_t   gateway_ns  = 0;
  uint64_t   upstream_ns = 0;
  if (is_gw) {
    gateway_ns = duration_ns;
  } else {
    gateway_ns  = (ctx != NULL && ctx->gateway_ns <= duration_ns) ? ctx->gateway_ns : duration_ns;
    upstream_ns = duration_ns - gateway_ns;
  }

  uint64_t unix_now = (now_ns != 0) ? ngx_http_gateway_mono_to_unix_ns(now_ns) : 0ULL;

  AuroraLogInput in;
  /* Every field of AuroraLogInput (136 B, zero padding) is initialized directly below. */
  /* Requests rejected by NGINX before ACCESS_PHASE carry no ctx; preserve current policy generation for metrics. */
  in.generation           = (ctx != NULL) ? ctx->generation : aurora_policy_generation();
  in.plan_id              = (ctx != NULL) ? ctx->plan_id : UINT32_MAX;
  in.request_id           = (ctx != NULL) ? ctx->request_id : 0;
  in.ingress_time_nanos   = (ctx != NULL)
                                ? ctx->ingress_time_nanos
                                : ((unix_now >= duration_ns) ? (unix_now - duration_ns) : unix_now);
  in.status               = (uint16_t)r->headers_out.status;
  in.flags                = (uint16_t)((is_gw ? AURORA_LOG_FLAG_GATEWAY_RESPONSE : 0U)
                                       | (is_tls ? AURORA_LOG_FLAG_TLS : 0U)
                                       | ((uint16_t)retries << AURORA_LOG_FLAGS_RETRY_SHIFT));
  in.duration_ns          = duration_ns;
  in.upstream_duration_ns = upstream_ns;
  in.gateway_duration_ns  = gateway_ns;
  in.bytes_in             = (uint64_t)r->request_length;
  in.bytes_out            = (uint64_t)r->connection->sent;
  in.method               = r->method_name.data;
  in.method_len           = r->method_name.len;
  in.host                 = host.data;
  in.host_len             = host.len;
  in.path                 = (r->unparsed_uri.len > 0) ? r->unparsed_uri.data : r->uri.data;
  in.path_len             = (r->unparsed_uri.len > 0) ? r->unparsed_uri.len : r->uri.len;
  in.client_ip            = r->connection->addr_text.data;
  in.client_ip_len        = r->connection->addr_text.len;

  aurora_phase_log(&in);
  return NGX_OK;
}
