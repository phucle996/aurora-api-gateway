/*
 *  [Phase 3 Telemetry]
 *    NGX_HTTP_LOG_PHASE --> log_handler(r)
 *                             |-- ctx != NULL           -> plan_id, request_id, duration_us
 *                             |-- r->upstream_states    -> from_upstream, upstream_duration_us
 *                             |-- duration - upstream   -> gateway_duration_us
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

  uint64_t duration_us = 0;
  ngx_msec_t now_msec = ngx_current_msec;
  if (ctx != NULL && now_msec >= ctx->start_msec) {
    duration_us = (uint64_t)(now_msec - ctx->start_msec) * 1000ULL;
  }

  ngx_uint_t from_upstream = 0;
  uint64_t   upstream_us   = 0;
  if (r->upstream_states != NULL && r->upstream_states->nelts > 0) {
    ngx_http_upstream_state_t *states = r->upstream_states->elts;
    ngx_uint_t                 i;
    for (i = 0; i < r->upstream_states->nelts; i++) {
      if (states[i].peer != NULL) {
        from_upstream = 1;
        if (states[i].response_time != (ngx_msec_t)-1) {
          upstream_us += (uint64_t)states[i].response_time * 1000ULL;
        }
      }
    }
  }

  AuroraLogInput in;
  /* Every field of AuroraLogInput (136 B, zero padding) is initialized directly below. */
  /* Requests rejected by NGINX before ACCESS_PHASE carry no ctx; preserve current policy generation for metrics. */
  in.generation           = (ctx != NULL) ? ctx->generation : aurora_policy_generation();
  in.plan_id              = (ctx != NULL) ? ctx->plan_id : UINT32_MAX;
  in.request_id           = (ctx != NULL) ? ctx->request_id : 0;
  in.ingress_time_nanos   = (ctx != NULL) ? ctx->ingress_time_nanos : 0;
  in.status               = (uint16_t)r->headers_out.status;
  in.flags                = (uint16_t)(((ctx != NULL && ctx->ingress_responded) || !from_upstream)
                                           ? AURORA_LOG_FLAG_GATEWAY_RESPONSE
                                           : 0U);
  in.duration_us          = duration_us;
  in.upstream_duration_us = upstream_us;
  in.gateway_duration_us  = (duration_us >= upstream_us) ? (duration_us - upstream_us) : 0ULL;
  in.bytes_in             = (uint64_t)r->request_length;
  in.bytes_out            = (uint64_t)r->connection->sent;
  in.method               = r->method_name.data;
  in.method_len           = r->method_name.len;
  in.host                 = host.data;
  in.host_len             = host.len;
  in.path                 = r->uri.data;
  in.path_len             = r->uri.len;
  in.client_ip            = r->connection->addr_text.data;
  in.client_ip_len        = r->connection->addr_text.len;

  aurora_phase_log(&in);
  return NGX_OK;
}
