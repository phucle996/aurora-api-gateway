export interface PageResponse<T> {
  items: T[];
  total: number;
  limit: number;
  offset: number;
}

export interface Principal {
  type: string;
  id: string;
  session_id?: string;
  username?: string;
  name?: string;
  scope: 'admin' | 'sync' | string;
  role?: string;
  permissions?: string[];
  must_change_password?: boolean;
}

export interface PermissionSpec {
  key: string;
  group: string;
  description: string;
}

export interface UserItem {
  id: string;
  username: string;
  role: string;
  role_name: string;
  disabled: boolean;
  must_change_password: boolean;
  created_at: string;
  updated_at: string;
}

export interface RoleItem {
  id: string;
  name: string;
  description: string;
  permissions: string[];
  builtin: boolean;
  user_count: number;
  created_at: string;
  updated_at: string;
}

export interface LoginResponse {
  token: string;
  expires_at: string;
  principal: Principal;
}

export interface APIToken {
  id: string;
  name: string;
  scope: 'admin' | 'sync';
  token_prefix: string;
  expires_at?: string;
  revoked_at?: string;
  last_used_at?: string;
  created_at: string;
}

export interface CreateTokenResponse extends APIToken {
  token: string;
}

export interface SSLItem {
  id: string;
  name: string;
  snis: string[];
  cert_pem: string;
  key_configured: boolean;
  mtls_enabled: boolean;
  client_ca_pem?: string;
  verify_depth: number;
  enabled: boolean;
  version: number;
  created_at: string;
  updated_at: string;
}

export interface SSLUpsert {
  id?: string;
  name: string;
  snis?: string[];
  cert_pem: string;
  key_pem?: string;
  mtls_enabled: boolean;
  client_ca_pem?: string;
  verify_depth?: number;
  enabled?: boolean;
}

export interface UpstreamServer {
  addr: string;
  weight?: number;
  max_fails?: number;
  fail_timeout?: string;
  backup?: boolean;
}

export interface OriginTLS {
  enabled: boolean;
  verify_cert: boolean;
  sni_host?: string;
  ca_cert?: string;
  mtls: boolean;
  client_cert?: string;
  client_key?: string;
}

export interface UpstreamItem {
  id: string;
  name: string;
  algorithm: 'round_robin' | 'least_conn' | 'ip_hash';
  keepalive: number;
  servers: UpstreamServer[];
  origin_tls?: OriginTLS;
  enabled: boolean;
  version: number;
  created_at: string;
  updated_at: string;
}

export interface UpstreamUpsert {
  id?: string;
  name?: string;
  algorithm?: string;
  keepalive?: number;
  servers: UpstreamServer[];
  origin_tls?: OriginTLS;
  enabled?: boolean;
}

export interface ETPKindSpec {
  kind: string;
  category: string;
  allowed_securities: string[];
}

export interface ETPPool {
  pool_size: number;
  connect_timeout_ms: number;
  idle_timeout_ms: number;
}

export interface ETPTLS {
  ca_cert_pem?: string;
  client_cert_pem?: string;
  client_key_pem?: string;
  server_name?: string;
  insecure_skip_verify?: boolean;
  tls_version?: string;
  pinned_cert_sha256?: string;
}

export interface ETPItem {
  id: string;
  kind: string;
  security: string;
  pool: ETPPool;
  tls?: ETPTLS;
  settings: Record<string, unknown>;
  enabled: boolean;
  version: number;
  created_at: string;
  updated_at: string;
}

export interface ETPUpsert {
  id?: string;
  kind: string;
  security: string;
  pool?: ETPPool;
  tls?: ETPTLS;
  settings?: Record<string, unknown>;
  enabled?: boolean;
}

export interface ListenerACLRule {
  cidr: string;
  action: 'allow' | 'deny';
  priority: number;
}

export interface ListenerItem {
  id: string;
  name: string;
  bind: string;
  port: number;
  protocol: 'http' | 'https' | 'tcp' | 'udp';
  http1: boolean;
  http2: boolean;
  http3: boolean;
  proxy_protocol: boolean;
  default_ssl_id?: string;
  forward_target_type?: '' | 'upstream' | 'endpoint';
  upstream_id?: string;
  direct_endpoint?: string;
  acl?: ListenerACLRule[];
  proxy_timeout?: string;
  proxy_connect_timeout?: string;
  enabled: boolean;
  version: number;
  created_at: string;
  updated_at: string;
}

export interface ListenerUpsert {
  id?: string;
  name?: string;
  bind?: string;
  port: number;
  protocol: 'http' | 'https' | 'tcp' | 'udp';
  http1?: boolean;
  http2?: boolean;
  http3?: boolean;
  proxy_protocol?: boolean;
  default_ssl_id?: string;
  forward_target_type?: string;
  upstream_id?: string;
  direct_endpoint?: string;
  acl?: ListenerACLRule[];
  proxy_timeout?: string;
  proxy_connect_timeout?: string;
  enabled?: boolean;
}

export interface PluginKindSpec {
  kind: string;
  phase: 'ingress' | 'egress' | 'background';
  etp_mode: string;
  allowed_etp_kinds?: string[];
}

export interface PluginItem {
  id: string;
  kind: string;
  phase: 'ingress' | 'egress' | 'background';
  config: Record<string, unknown>;
  etp_ids?: string[];
  enabled: boolean;
  version: number;
  created_at: string;
  updated_at: string;
}

export interface PluginUpsert {
  id?: string;
  kind: string;
  config?: Record<string, unknown>;
  enabled?: boolean;
}

export interface RouteItem {
  id: string;
  name: string;
  host: string;
  path: string;
  priority: number;
  strip_path: boolean;
  websocket: boolean;
  max_compress_body_bytes: number;
  listener_ids: string[];
  upstream_id?: string;
  extra_upstreams: string[];
  ingress: string[];
  egress: string[];
  enabled: boolean;
  version: number;
  created_at: string;
  updated_at: string;
}

export interface RouteUpsert {
  id?: string;
  name?: string;
  host: string;
  path: string;
  priority?: number;
  strip_path?: boolean;
  websocket?: boolean;
  max_compress_body_bytes?: number;
  listener_ids?: string[];
  upstream_id?: string;
  extra_upstreams?: string[];
  ingress?: string[];
  egress?: string[];
  enabled?: boolean;
}

export interface ReleaseInfo {
  release_id: number;
  generation: number;
  hash: string;
  summary: string;
  created_at: string;
}

export interface SyncReport {
  id: number;
  release_id: number;
  hash: string;
  status: string;
  message: string;
  reported_at: string;
}

export interface SyncStatus {
  active_release: ReleaseInfo | null;
  recent_reports: SyncReport[];
}

export interface AuditEntry {
  id: number;
  actor_type: string;
  actor_id: string;
  actor_name: string;
  method: string;
  path: string;
  resource: string;
  resource_id?: string;
  status: number;
  client_ip?: string;
  request_id?: string;
  created_at: string;
}

export interface ApplyConfigResponse {
  mode: string;
  applied: {
    ssls: number;
    upstreams: number;
    etps: number;
    listeners: number;
    plugins: number;
    routes: number;
  };
  release?: {
    generation: number;
    digest: string;
    summary: string;
    created_at: string;
  };
}

export interface RestoreBackupResponse {
  restored: {
    ssls: number;
    upstreams: number;
    etps: number;
    listeners: number;
    plugins: number;
    routes: number;
  };
  release?: {
    generation: number;
    digest: string;
    summary: string;
    created_at: string;
  };
}

export interface SpecCommit {
  id: string;
  author_id: string;
  author_name: string;
  base_generation: number;
  mode: 'merge' | 'replace';
  message: string;
  payload?: unknown;
  payload_hash: string;
  summary: string;
  created_at: string;
}

export interface PullRequest {
  id: string;
  number: number;
  title: string;
  description: string;
  commit_id: string;
  author_id: string;
  author_name: string;
  base_generation: number;
  mode: 'merge' | 'replace';
  payload?: unknown;
  payload_hash: string;
  summary: string;
  status: 'open' | 'merged' | 'closed';
  reviewer_id?: string;
  reviewer_name?: string;
  review_note?: string;
  applied_generation?: number;
  comment_count: number;
  created_at: string;
  updated_at: string;
  merged_at?: string;
}

export interface PRComment {
  id: number;
  pr_id: string;
  author_id: string;
  author_name: string;
  body: string;
  created_at: string;
}

export interface DiffItem {
  resource: string;
  id: string;
  action: 'added' | 'modified' | 'removed';
  before?: unknown;
  after?: unknown;
}

export interface PullRequestDetail extends PullRequest {
  live_generation: number;
  stale_base: boolean;
  diff: {
    added: number;
    modified: number;
    removed: number;
    items: DiffItem[];
  };
  comments: PRComment[];
}

export type ObsSignal = 'metrics' | 'logs' | 'tracing';
export type ObsProvider =
  | 'prometheus'
  | 'victoriametrics'
  | 'loki'
  | 'clickhouse'
  | 'elasticsearch'
  | 'tempo'
  | 'jaeger';

export interface ObsConnection {
  id: string;
  name: string;
  signal: ObsSignal;
  provider: ObsProvider;
  base_url: string;
  auth_type: 'none' | 'bearer' | 'basic' | 'header';
  auth_header?: string;
  auth_username?: string;
  has_secret: boolean;
  extra_headers?: Record<string, string>;
  default_database?: string;
  insecure_skip_verify: boolean;
  tls_ca_cert_pem?: string;
  tls_client_cert_pem?: string;
  has_client_key: boolean;
  tls_server_name?: string;
  timeout_ms: number;
  is_default: boolean;
  enabled: boolean;
  created_at: string;
  updated_at: string;
}

export interface ObsTestResult {
  ok: boolean;
  status_code: number;
  latency_ms: number;
  message: string;
  version?: string;
}

export interface MetricsPoint {
  ts: number;
  v: number;
}

export interface MetricsSeries {
  metric: Record<string, string>;
  label: string;
  values: MetricsPoint[];
  min: number;
  max: number;
  avg: number;
  last: number;
}

export interface MetricsQueryResponse {
  connection_id: string;
  provider: string;
  result_type: string;
  elapsed_ms: number;
  series: MetricsSeries[];
}

export interface LogEntry {
  timestamp_ms: number;
  level: 'info' | 'warn' | 'error' | string;
  service?: string;
  message: string;
  labels?: Record<string, string>;
  fields?: Record<string, unknown>;
}

export interface LogHistogramBucket {
  ts: number;
  info: number;
  warn: number;
  error: number;
}

export interface LogsQueryResponse {
  connection_id: string;
  provider: string;
  elapsed_ms: number;
  total: number;
  entries: LogEntry[];
  histogram: LogHistogramBucket[];
}

export interface TraceSummary {
  trace_id: string;
  root_service: string;
  root_operation: string;
  start_time_ms: number;
  duration_ms: number;
  span_count: number;
  error_count: number;
}

export interface TracesSearchResponse {
  connection_id: string;
  provider: string;
  elapsed_ms: number;
  traces: TraceSummary[];
}

export interface TraceSpan {
  span_id: string;
  parent_span_id?: string;
  operation: string;
  service: string;
  start_time_ms: number;
  offset_ms: number;
  duration_ms: number;
  status: 'ok' | 'error' | string;
  kind?: string;
  depth: number;
  tags?: Record<string, string>;
}

export interface TraceDetailResponse {
  connection_id: string;
  provider: string;
  trace_id: string;
  root_service: string;
  duration_ms: number;
  start_time_ms: number;
  span_count: number;
  error_count: number;
  services: string[];
  spans: TraceSpan[];
}
