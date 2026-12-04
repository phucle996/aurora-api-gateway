#include "gateway.h"

ngx_http_output_header_filter_pt ngx_http_next_header_filter;
ngx_http_output_body_filter_pt   ngx_http_next_body_filter;
ngx_http_request_body_filter_pt  ngx_http_next_request_body_filter;

static ngx_event_t sync_timer;
static ngx_str_t   gateway_upstream_var_name = ngx_string("gateway_upstream");

static void      *ngx_http_gateway_create_loc_conf(ngx_conf_t *cf);
static char      *ngx_http_gateway_merge_loc_conf(ngx_conf_t *cf, void *parent, void *child);
static ngx_int_t  ngx_http_gateway_preconfiguration(ngx_conf_t *cf);
static ngx_int_t  ngx_http_gateway_postconfiguration(ngx_conf_t *cf);
static ngx_int_t  ngx_http_gateway_init_module(ngx_cycle_t *cycle);
static ngx_int_t  ngx_http_gateway_init_process(ngx_cycle_t *cycle);
static void       ngx_http_gateway_exit_process(ngx_cycle_t *cycle);
static void       ngx_http_gateway_exit_master(ngx_cycle_t *cycle);

static ngx_command_t ngx_http_gateway_commands[] = {
    {
        ngx_string("gateway"),
        NGX_HTTP_MAIN_CONF | NGX_HTTP_SRV_CONF | NGX_HTTP_LOC_CONF | NGX_CONF_FLAG,
        ngx_conf_set_flag_slot,
        NGX_HTTP_LOC_CONF_OFFSET,
        offsetof(ngx_http_gateway_loc_conf_t, enabled),
        NULL
    },
    {
        ngx_string("gateway_upstream"),
        NGX_HTTP_SRV_CONF | NGX_HTTP_LOC_CONF | NGX_CONF_TAKE1,
        ngx_conf_set_str_slot,
        NGX_HTTP_LOC_CONF_OFFSET,
        offsetof(ngx_http_gateway_loc_conf_t, default_upstream),
        NULL
    },
    ngx_null_command
};

static ngx_http_module_t ngx_http_gateway_module_ctx = {
    ngx_http_gateway_preconfiguration,
    ngx_http_gateway_postconfiguration,
    NULL,
    NULL,
    NULL,
    NULL,
    ngx_http_gateway_create_loc_conf,
    ngx_http_gateway_merge_loc_conf
};

ngx_module_t ngx_http_gateway_module = {
    NGX_MODULE_V1,
    &ngx_http_gateway_module_ctx,
    ngx_http_gateway_commands,
    NGX_HTTP_MODULE,
    NULL,
    ngx_http_gateway_init_module,
    ngx_http_gateway_init_process,
    NULL,
    NULL,
    ngx_http_gateway_exit_process,
    ngx_http_gateway_exit_master,
    NGX_MODULE_V1_PADDING
};

static AURORA_COLD void policy_sync_timer_handler(ngx_event_t *ev) {
  if (ngx_exiting || ngx_quit || ngx_terminate) {
    aurora_process_begin_shutdown();
    return;
  }
  ngx_http_gateway_sync_clock();
  aurora_policy_sync();
  ngx_add_timer(ev, 50);
}

static void *ngx_http_gateway_create_loc_conf(ngx_conf_t *cf) {
  ngx_http_gateway_loc_conf_t *lcf =
      ngx_pcalloc(cf->pool, sizeof(ngx_http_gateway_loc_conf_t));
  if (lcf == NULL) {
    return NULL;
  }
  lcf->enabled = NGX_CONF_UNSET;
  return lcf;
}

static char *ngx_http_gateway_merge_loc_conf(ngx_conf_t *cf, void *parent, void *child) {
  ngx_http_gateway_loc_conf_t *prev = parent;
  ngx_http_gateway_loc_conf_t *conf = child;

  ngx_conf_merge_value(conf->enabled, prev->enabled, 0);
  ngx_conf_merge_str_value(conf->default_upstream, prev->default_upstream, "");
  if (conf->enabled && cf != NULL && cf->ctx != NULL) {
    /* QUIRK: Disable NGINX's default 1m cap so resource_limit is the sole body-size authority. */
    ngx_http_core_loc_conf_t *clcf =
        ngx_http_conf_get_module_loc_conf(cf, ngx_http_core_module);
    if (clcf != NULL) {
      clcf->client_max_body_size = 0;
    }
  }
  return NGX_CONF_OK;
}

static ngx_int_t ngx_http_gateway_preconfiguration(ngx_conf_t *cf) {
  /* QUIRK: NOCACHEABLE forces $gateway_upstream re-resolution after internal redirects. */
  ngx_http_variable_t *var = ngx_http_add_variable(
      cf, &gateway_upstream_var_name, NGX_HTTP_VAR_CHANGEABLE | NGX_HTTP_VAR_NOCACHEABLE);
  if (var == NULL) {
    return NGX_ERROR;
  }
  var->get_handler = ngx_http_gateway_variable_upstream;
  return NGX_OK;
}

static ngx_int_t ngx_http_gateway_postconfiguration(ngx_conf_t *cf) {
  ngx_http_core_main_conf_t *cmcf =
      ngx_http_conf_get_module_main_conf(cf, ngx_http_core_module);
  if (cmcf == NULL) {
    return NGX_ERROR;
  }

  ngx_http_handler_pt *h = ngx_array_push(&cmcf->phases[NGX_HTTP_ACCESS_PHASE].handlers);
  if (h == NULL) {
    return NGX_ERROR;
  }
  *h = ngx_http_gateway_ingress_handler;

  ngx_http_next_header_filter = ngx_http_top_header_filter;
  ngx_http_top_header_filter  = ngx_http_gateway_header_filter;

  ngx_http_next_body_filter = ngx_http_top_body_filter;
  ngx_http_top_body_filter  = ngx_http_gateway_body_filter;

  ngx_http_next_request_body_filter = ngx_http_top_request_body_filter;
  ngx_http_top_request_body_filter  = ngx_http_gateway_request_body_filter;

  h = ngx_array_push(&cmcf->phases[NGX_HTTP_LOG_PHASE].handlers);
  if (h == NULL) {
    return NGX_ERROR;
  }
  *h = ngx_http_gateway_log_handler;

  return NGX_OK;
}

static ngx_int_t ngx_http_gateway_init_module(ngx_cycle_t *cycle) {
  if (aurora_abi_version() != AURORA_ABI_VERSION) {
    ngx_log_error(NGX_LOG_EMERG, cycle->log, 0,
                  "aurora-ffi ABI version mismatch: expected %d, got %ud",
                  AURORA_ABI_VERSION, aurora_abi_version());
    return NGX_ERROR;
  }

  ngx_core_conf_t *ccf = (cycle != NULL && cycle->conf_ctx != NULL)
                             ? (ngx_core_conf_t *)ngx_get_conf(cycle->conf_ctx, ngx_core_module)
                             : NULL;
  uint32_t workers =
      (ccf != NULL && ccf->worker_processes > 0 && ccf->worker_processes <= INT32_MAX)
          ? (uint32_t)ccf->worker_processes
          : 1U;

  if (aurora_master_init(workers) != 0) {
    ngx_log_error(NGX_LOG_EMERG, cycle->log, 0, "aurora_master_init failed");
    return NGX_ERROR;
  }

#if (NGX_HTTP_SSL) && defined(AURORA_NGX_FINGERPRINT) && defined(SSL_CLIENT_HELLO_SUCCESS)
  ngx_ssl_aurora_client_hello_hook = ngx_http_gateway_capture_client_hello;
#endif

  return NGX_OK;
}

static ngx_int_t ngx_http_gateway_init_process(ngx_cycle_t *cycle) {
  if (aurora_abi_version() != AURORA_ABI_VERSION) {
    ngx_log_error(NGX_LOG_EMERG, cycle->log, 0,
                  "aurora-ffi ABI version mismatch: expected %d, got %ud",
                  AURORA_ABI_VERSION, aurora_abi_version());
    return NGX_ERROR;
  }

  if (aurora_process_init((uint32_t)ngx_worker) != 0) {
    ngx_log_error(NGX_LOG_EMERG, cycle->log, 0, "aurora_process_init failed");
    return NGX_ERROR;
  }

  if (ngx_http_gateway_async_init(cycle, aurora_async_eventfd()) != NGX_OK) {
    ngx_log_error(NGX_LOG_EMERG, cycle->log, 0, "aurora async eventfd init failed");
    return NGX_ERROR;
  }

#if (NGX_HTTP_SSL) && defined(AURORA_NGX_FINGERPRINT) && defined(SSL_CLIENT_HELLO_SUCCESS)
  ngx_ssl_aurora_client_hello_hook = ngx_http_gateway_capture_client_hello;
#endif

  ngx_http_gateway_sync_clock();

  ngx_memzero(&sync_timer, sizeof(sync_timer));
  sync_timer.handler = policy_sync_timer_handler;
  sync_timer.log     = cycle->log;
  sync_timer.data    = NULL;
  ngx_add_timer(&sync_timer, 50);

  return NGX_OK;
}

static void ngx_http_gateway_exit_process(ngx_cycle_t *cycle) {
  (void)cycle;
  if (sync_timer.timer_set) {
    ngx_del_timer(&sync_timer);
  }
  ngx_http_gateway_async_exit();
  aurora_process_exit();
}

static void ngx_http_gateway_exit_master(ngx_cycle_t *cycle) {
  (void)cycle;
  aurora_master_exit();
}
