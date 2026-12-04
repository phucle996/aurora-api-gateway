import { useCallback, useEffect, useState } from 'react';
import {
  Activity,
  CheckCircle2,
  Edit3,
  FileSearch,
  GitBranch,
  PlugZap,
  Plus,
  ShieldCheck,
  Star,
  Trash2,
  XCircle,
} from 'lucide-react';
import { toast } from 'sonner';
import { apiRequest, formatError } from '@/api/client';
import type { ObsConnection, ObsProvider, ObsSignal, ObsTestResult } from '@/api/types';
import { useAuth } from '@/features/auth/AuthContext';
import {
  Badge,
  Button,
  Card,
  ConfirmDialog,
  Drawer,
  EmptyState,
  Field,
  Input,
  PageHeader,
  Select,
  Switch,
  Textarea,
} from '@/components/ui';

interface ProviderMeta {
  provider: ObsProvider;
  label: string;
  signal: ObsSignal;
  defaultUrl: string;
  description: string;
  hasDatabase?: boolean;
  dbLabel?: string;
  dbPlaceholder?: string;
}

const PROVIDERS: ProviderMeta[] = [
  {
    provider: 'prometheus',
    label: 'Prometheus',
    signal: 'metrics',
    defaultUrl: 'http://127.0.0.1:9090',
    description: 'PromQL time-series metrics scraped from Aurora metrics_exporter',
  },
  {
    provider: 'victoriametrics',
    label: 'VictoriaMetrics',
    signal: 'metrics',
    defaultUrl: 'http://127.0.0.1:8428',
    description: 'High-throughput Prometheus-compatible metrics backend',
  },
  {
    provider: 'loki',
    label: 'Grafana Loki',
    signal: 'logs',
    defaultUrl: 'http://127.0.0.1:3100',
    description: 'LogQL stream backend fed by Aurora log_exporter (HTTP / gRPC)',
  },
  {
    provider: 'clickhouse',
    label: 'ClickHouse',
    signal: 'logs',
    defaultUrl: 'http://127.0.0.1:8123',
    description: 'Columnar SQL analytics over aurora_access_logs table',
    hasDatabase: true,
    dbLabel: 'Database Name',
    dbPlaceholder: 'default',
  },
  {
    provider: 'elasticsearch',
    label: 'Elasticsearch / OpenSearch',
    signal: 'logs',
    defaultUrl: 'http://127.0.0.1:9200',
    description: 'Full-text access log search across gateway data streams',
    hasDatabase: true,
    dbLabel: 'Index Pattern',
    dbPlaceholder: 'aurora-access-logs*',
  },
  {
    provider: 'tempo',
    label: 'Grafana Tempo',
    signal: 'tracing',
    defaultUrl: 'http://127.0.0.1:3200',
    description: 'OTLP distributed tracing backend fed by Aurora trace_exporter',
  },
  {
    provider: 'jaeger',
    label: 'Jaeger Query',
    signal: 'tracing',
    defaultUrl: 'http://127.0.0.1:16686',
    description: 'Distributed trace search & span waterfall via Jaeger API',
  },
];

const SIGNAL_META: Record<ObsSignal, { label: string; tone: 'emerald' | 'amber' | 'violet' }> = {
  metrics: { label: 'Metrics', tone: 'emerald' },
  logs: { label: 'Logs', tone: 'amber' },
  tracing: { label: 'Tracing', tone: 'violet' },
};

export function ConnectionsPage() {
  const { can } = useAuth();
  const canWrite = can('obs:connections:write');

  const [items, setItems] = useState<ObsConnection[]>([]);
  const [loading, setLoading] = useState(true);
  const [signalFilter, setSignalFilter] = useState<'' | ObsSignal>('');
  const [testResults, setTestResults] = useState<Record<string, ObsTestResult>>({});
  const [testingId, setTestingId] = useState<string | null>(null);

  // Drawer state
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [editing, setEditing] = useState<ObsConnection | null>(null);
  const [id, setId] = useState('');
  const [name, setName] = useState('');
  const [signal, setSignal] = useState<ObsSignal>('metrics');
  const [provider, setProvider] = useState<ObsProvider>('prometheus');
  const [baseUrl, setBaseUrl] = useState('http://127.0.0.1:9090');
  const [authType, setAuthType] = useState<'none' | 'bearer' | 'basic' | 'header'>('none');
  const [authHeader, setAuthHeader] = useState('X-API-Key');
  const [authUsername, setAuthUsername] = useState('');
  const [authSecret, setAuthSecret] = useState('');
  const [extraHeadersText, setExtraHeadersText] = useState('{}');
  const [defaultDatabase, setDefaultDatabase] = useState('');
  const [timeoutMs, setTimeoutMs] = useState(10000);
  const [insecureSkipVerify, setInsecureSkipVerify] = useState(false);
  const [tlsServerName, setTlsServerName] = useState('');
  const [tlsCaCertPem, setTlsCaCertPem] = useState('');
  const [tlsClientCertPem, setTlsClientCertPem] = useState('');
  const [tlsClientKeyPem, setTlsClientKeyPem] = useState('');
  const [isDefault, setIsDefault] = useState(true);
  const [enabled, setEnabled] = useState(true);
  const [saving, setSaving] = useState(false);
  const [draftTesting, setDraftTesting] = useState(false);
  const [draftTestRes, setDraftTestRes] = useState<ObsTestResult | null>(null);

  const [deleting, setDeleting] = useState<ObsConnection | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const qs = signalFilter ? `?signal=${signalFilter}` : '';
      const res = await apiRequest<{ items: ObsConnection[] }>(`/api/v1/obs/connections${qs}`);
      setItems(res.items ?? []);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setLoading(false);
    }
  }, [signalFilter]);

  useEffect(() => {
    void load();
  }, [load]);

  const openCreateWith = (preset?: ProviderMeta) => {
    const p = preset ?? PROVIDERS[0];
    setEditing(null);
    setId(`${p.provider}-main`);
    setName(`${p.label} Main`);
    setSignal(p.signal);
    setProvider(p.provider);
    setBaseUrl(p.defaultUrl);
    setAuthType('none');
    setAuthHeader('X-API-Key');
    setAuthUsername('');
    setAuthSecret('');
    setExtraHeadersText('{}');
    setDefaultDatabase(p.dbPlaceholder ?? '');
    setTimeoutMs(10000);
    setInsecureSkipVerify(false);
    setTlsServerName('');
    setTlsCaCertPem('');
    setTlsClientCertPem('');
    setTlsClientKeyPem('');
    setIsDefault(true);
    setEnabled(true);
    setDraftTestRes(null);
    setDrawerOpen(true);
  };

  const openEdit = (conn: ObsConnection) => {
    setEditing(conn);
    setId(conn.id);
    setName(conn.name);
    setSignal(conn.signal);
    setProvider(conn.provider);
    setBaseUrl(conn.base_url);
    setAuthType(conn.auth_type);
    setAuthHeader(conn.auth_header || 'X-API-Key');
    setAuthUsername(conn.auth_username || '');
    setAuthSecret('');
    setExtraHeadersText(JSON.stringify(conn.extra_headers ?? {}, null, 2));
    setDefaultDatabase(conn.default_database || '');
    setTimeoutMs(conn.timeout_ms);
    setInsecureSkipVerify(conn.insecure_skip_verify);
    setTlsServerName(conn.tls_server_name || '');
    setTlsCaCertPem(conn.tls_ca_cert_pem || '');
    setTlsClientCertPem(conn.tls_client_cert_pem || '');
    setTlsClientKeyPem('');
    setIsDefault(conn.is_default);
    setEnabled(conn.enabled);
    setDraftTestRes(null);
    setDrawerOpen(true);
  };

  const buildPayload = () => {
    let extraHeaders: Record<string, string> = {};
    const trimmed = extraHeadersText.trim();
    if (trimmed && trimmed !== '{}') {
      extraHeaders = JSON.parse(trimmed) as Record<string, string>;
    }
    return {
      id: id.trim() || undefined,
      name: name.trim(),
      signal,
      provider,
      base_url: baseUrl.trim(),
      auth_type: authType,
      auth_header: authType === 'header' ? authHeader.trim() : '',
      auth_username: authType === 'basic' ? authUsername.trim() : '',
      auth_secret: authSecret || undefined,
      extra_headers: extraHeaders,
      default_database: defaultDatabase.trim(),
      insecure_skip_verify: insecureSkipVerify,
      tls_server_name: tlsServerName.trim(),
      tls_ca_cert_pem: tlsCaCertPem.trim(),
      tls_client_cert_pem: tlsClientCertPem.trim(),
      tls_client_key_pem: tlsClientKeyPem.trim() || undefined,
      timeout_ms: Number(timeoutMs) || 10000,
      is_default: isDefault,
      enabled,
    };
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    let payload;
    try {
      payload = buildPayload();
    } catch {
      toast.error('Extra Headers must be valid JSON object');
      return;
    }
    setSaving(true);
    try {
      if (editing) {
        await apiRequest(`/api/v1/obs/connections/${encodeURIComponent(editing.id)}`, {
          method: 'PUT',
          body: payload,
        });
        toast.success(`Updated connection "${editing.id}"`);
      } else {
        await apiRequest('/api/v1/obs/connections', {
          method: 'POST',
          body: payload,
        });
        toast.success(`Created connection "${payload.name}"`);
      }
      setDrawerOpen(false);
      await load();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setSaving(false);
    }
  };

  const handleDraftTest = async () => {
    let payload;
    try {
      payload = buildPayload();
    } catch {
      toast.error('Extra Headers must be valid JSON object');
      return;
    }
    setDraftTesting(true);
    setDraftTestRes(null);
    try {
      const res = await apiRequest<ObsTestResult>('/api/v1/obs/connections/test-draft', {
        method: 'POST',
        body: payload,
      });
      setDraftTestRes(res);
      if (res.ok) toast.success(`${res.message} (${res.latency_ms}ms)`);
      else toast.error(res.message || 'Connection test failed');
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setDraftTesting(false);
    }
  };

  const handleTestSaved = async (conn: ObsConnection) => {
    setTestingId(conn.id);
    try {
      const res = await apiRequest<ObsTestResult>(`/api/v1/obs/connections/${encodeURIComponent(conn.id)}/test`, {
        method: 'POST',
      });
      setTestResults((prev) => ({ ...prev, [conn.id]: res }));
      if (res.ok) toast.success(`${conn.name}: ${res.message} (${res.latency_ms}ms)`);
      else toast.error(`${conn.name}: ${res.message}`);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setTestingId(null);
    }
  };

  const handleDelete = async () => {
    if (!deleting) return;
    try {
      await apiRequest(`/api/v1/obs/connections/${encodeURIComponent(deleting.id)}`, { method: 'DELETE' });
      toast.success(`Deleted connection "${deleting.name}"`);
      setDeleting(null);
      await load();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  const currentProviderMeta = PROVIDERS.find((p) => p.provider === provider) ?? PROVIDERS[0];
  const providersForSignal = PROVIDERS.filter((p) => p.signal === signal);

  return (
    <div className="space-y-5">
      <PageHeader
        title="Observability Connections"
        description="Connect Prometheus, Loki, ClickHouse, Elasticsearch, Tempo, or Jaeger directly into Aurora Console — credentials stay server-side with zero CORS."
        actions={
          canWrite && (
            <Button variant="primary" onClick={() => openCreateWith()}>
              <Plus className="h-4 w-4" /> Add Datasource
            </Button>
          )
        }
      />

      {/* Quick-add provider catalog */}
      {canWrite && (
        <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4 xl:grid-cols-7">
          {PROVIDERS.map((p) => {
            const sig = SIGNAL_META[p.signal];
            const Icon = p.signal === 'metrics' ? Activity : p.signal === 'logs' ? FileSearch : GitBranch;
            return (
              <button
                key={p.provider}
                type="button"
                onClick={() => openCreateWith(p)}
                className="group flex flex-col justify-between rounded-md border border-[#DCE1E7] bg-white p-3 text-left transition-colors hover:border-[#3871DC] dark:border-[#2C3235] dark:bg-[#181B1F] dark:hover:border-[#5794F2] cursor-pointer"
              >
                <div className="flex items-center justify-between gap-2">
                  <Icon className="h-4 w-4 text-slate-400 group-hover:text-[#3871DC] dark:text-[#8E95A5] dark:group-hover:text-[#5794F2]" />
                  <Badge tone={sig.tone}>{sig.label}</Badge>
                </div>
                <div className="mt-2.5">
                  <div className="text-xs font-semibold text-[#24292E] dark:text-[#F0F2F5]">{p.label}</div>
                  <div className="mt-0.5 text-[11px] leading-snug text-slate-500 dark:text-[#8E95A5] line-clamp-2">
                    {p.description}
                  </div>
                </div>
              </button>
            );
          })}
        </div>
      )}

      {/* Filter pills */}
      <div className="flex flex-wrap items-center gap-2">
        {(['', 'metrics', 'logs', 'tracing'] as const).map((sig) => (
          <button
            key={sig || 'all'}
            type="button"
            onClick={() => setSignalFilter(sig)}
            className={`rounded px-3 py-1 text-xs font-medium transition-colors cursor-pointer ${
              signalFilter === sig
                ? 'bg-[#3871DC] text-white'
                : 'border border-[#DCE1E7] bg-white text-slate-600 hover:text-slate-900 dark:border-[#2C3235] dark:bg-[#181B1F] dark:text-[#8E95A5] dark:hover:text-[#F0F2F5]'
            }`}
          >
            {sig === '' ? 'All Signals' : SIGNAL_META[sig].label}
          </button>
        ))}
      </div>

      {/* Configured Connections */}
      <Card className="overflow-hidden">
        {loading ? (
          <div className="p-10 text-center text-xs text-slate-400">Loading observability connections…</div>
        ) : items.length === 0 ? (
          <EmptyState
            icon={<PlugZap className="h-5 w-5" />}
            title="No observability datasources connected"
            description="Add a Prometheus, Loki, ClickHouse, Tempo, or Jaeger endpoint to power the built-in Metrics, Logs, and Tracing dashboards."
            action={
              canWrite && (
                <Button variant="primary" size="sm" onClick={() => openCreateWith()}>
                  <Plus className="h-3.5 w-3.5" /> Add Datasource
                </Button>
              )
            }
          />
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-left text-[13px]">
              <thead className="border-b border-[#DCE1E7] bg-[#F4F5F5] text-[11px] font-semibold uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                <tr>
                  <th className="px-4 py-2.5">Datasource</th>
                  <th className="px-4 py-2.5">Signal / Provider</th>
                  <th className="px-4 py-2.5">Endpoint</th>
                  <th className="px-4 py-2.5">Auth</th>
                  <th className="px-4 py-2.5">Status / Probe</th>
                  {canWrite && <th className="px-4 py-2.5 text-right">Actions</th>}
                </tr>
              </thead>
              <tbody className="divide-y divide-[#DCE1E7] dark:divide-[#24282E]">
                {items.map((conn) => {
                  const sig = SIGNAL_META[conn.signal];
                  const probe = testResults[conn.id];
                  return (
                    <tr key={conn.id} className="hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60">
                      <td className="px-4 py-3">
                        <div className="flex items-center gap-2">
                          <span className="font-medium text-[#24292E] dark:text-[#F0F2F5]">{conn.name}</span>
                          {conn.is_default && (
                            <Badge tone="teal">
                              <Star className="h-2.5 w-2.5" /> Default
                            </Badge>
                          )}
                        </div>
                        <div className="mono text-[11px] text-slate-400 dark:text-[#8E95A5]">{conn.id}</div>
                      </td>
                      <td className="px-4 py-3">
                        <div className="flex items-center gap-1.5">
                          <Badge tone={sig.tone}>{sig.label}</Badge>
                          <Badge tone="neutral" className="mono">
                            {conn.provider}
                          </Badge>
                        </div>
                      </td>
                      <td className="px-4 py-3">
                        <div className="mono text-xs text-slate-700 dark:text-[#CCCCDC]">{conn.base_url}</div>
                        {conn.default_database && (
                          <div className="mono text-[10px] text-slate-400 dark:text-[#8E95A5]">
                            db/index: {conn.default_database}
                          </div>
                        )}
                      </td>
                      <td className="px-4 py-3">
                        <div className="flex flex-wrap items-center gap-1">
                          <Badge tone="neutral" className="mono">
                            {conn.auth_type}
                            {conn.has_secret ? ' · secret' : ''}
                          </Badge>
                          {conn.tls_client_cert_pem && conn.has_client_key ? (
                            <Badge tone="emerald" className="mono">
                              <ShieldCheck className="h-2.5 w-2.5" /> mTLS
                            </Badge>
                          ) : conn.base_url.startsWith('https://') ? (
                            <Badge tone="cyan" className="mono">
                              <ShieldCheck className="h-2.5 w-2.5" /> TLS
                            </Badge>
                          ) : null}
                        </div>
                      </td>
                      <td className="px-4 py-3">
                        {probe ? (
                          <div className="flex items-center gap-1.5 text-xs">
                            {probe.ok ? (
                              <Badge tone="emerald">
                                <CheckCircle2 className="h-3 w-3" /> {probe.latency_ms}ms
                                {probe.version ? ` · v${probe.version}` : ''}
                              </Badge>
                            ) : (
                              <Badge tone="rose" className="max-w-[220px] truncate">
                                <XCircle className="h-3 w-3 shrink-0" /> {probe.message || 'Failed'}
                              </Badge>
                            )}
                          </div>
                        ) : (
                          <Badge tone={conn.enabled ? 'emerald' : 'neutral'}>
                            {conn.enabled ? 'Enabled' : 'Disabled'}
                          </Badge>
                        )}
                      </td>
                      {canWrite && (
                        <td className="px-4 py-3 text-right">
                          <div className="inline-flex items-center gap-1">
                            <Button
                              size="sm"
                              variant="secondary"
                              onClick={() => void handleTestSaved(conn)}
                              disabled={testingId === conn.id}
                            >
                              <PlugZap className="h-3.5 w-3.5" />
                              {testingId === conn.id ? 'Testing…' : 'Test'}
                            </Button>
                            <Button size="sm" variant="ghost" onClick={() => openEdit(conn)}>
                              <Edit3 className="h-3.5 w-3.5" />
                            </Button>
                            <Button size="sm" variant="ghost" onClick={() => setDeleting(conn)}>
                              <Trash2 className="h-3.5 w-3.5 text-[#F2495C]" />
                            </Button>
                          </div>
                        </td>
                      )}
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </Card>

      {/* Create / Edit Drawer */}
      <Drawer
        open={drawerOpen}
        onClose={() => setDrawerOpen(false)}
        title={editing ? `Edit Connection: ${editing.name}` : 'Connect Observability Datasource'}
        subtitle="Proxied server-side by Aurora Control Plane · secrets are never exposed to the browser"
        footer={
          <>
            <Button variant="secondary" onClick={() => void handleDraftTest()} disabled={draftTesting || saving}>
              <PlugZap className="h-3.5 w-3.5" />
              {draftTesting ? 'Probing…' : 'Test Connection'}
            </Button>
            <div className="flex-1" />
            <Button variant="secondary" onClick={() => setDrawerOpen(false)}>
              Cancel
            </Button>
            <Button variant="primary" type="submit" form="obs-conn-form" disabled={saving}>
              {saving ? 'Saving…' : editing ? 'Save Changes' : 'Create Connection'}
            </Button>
          </>
        }
      >
        <form id="obs-conn-form" onSubmit={handleSave} className="space-y-4">
          {draftTestRes && (
            <div
              className={`flex items-start gap-2 rounded border px-3 py-2.5 text-xs ${
                draftTestRes.ok
                  ? 'border-emerald-200 bg-emerald-50 text-emerald-800 dark:border-[#1f4d36] dark:bg-[#14261d] dark:text-[#73BF69]'
                  : 'border-rose-200 bg-rose-50 text-rose-800 dark:border-[#5c232d] dark:bg-[#2a161a] dark:text-[#FF7383]'
              }`}
            >
              {draftTestRes.ok ? (
                <CheckCircle2 className="mt-0.5 h-4 w-4 shrink-0" />
              ) : (
                <XCircle className="mt-0.5 h-4 w-4 shrink-0" />
              )}
              <div>
                <div className="font-medium">{draftTestRes.message}</div>
                <div className="mono text-[11px] opacity-80">
                  HTTP {draftTestRes.status_code || 'ERR'} · {draftTestRes.latency_ms}ms
                </div>
              </div>
            </div>
          )}

          <div className="grid gap-4 sm:grid-cols-2">
            <Field label="Connection ID" hint={editing ? 'Immutable' : 'Slug'} required>
              <Input value={id} onChange={(e) => setId(e.target.value)} disabled={!!editing} className="mono" required />
            </Field>
            <Field label="Display Name" required>
              <Input value={name} onChange={(e) => setName(e.target.value)} placeholder="Production Prometheus" required />
            </Field>
          </div>

          <div className="grid gap-4 sm:grid-cols-2">
            <Field label="Signal" required>
              <Select
                value={signal}
                onChange={(e) => {
                  const nextSig = e.target.value as ObsSignal;
                  setSignal(nextSig);
                  const first = PROVIDERS.find((p) => p.signal === nextSig);
                  if (first) {
                    setProvider(first.provider);
                    if (!editing) setBaseUrl(first.defaultUrl);
                  }
                }}
                className="w-full"
              >
                <option value="metrics">Metrics</option>
                <option value="logs">Logs</option>
                <option value="tracing">Tracing</option>
              </Select>
            </Field>
            <Field label="Provider" required>
              <Select
                value={provider}
                onChange={(e) => {
                  const nextProv = e.target.value as ObsProvider;
                  setProvider(nextProv);
                  const meta = PROVIDERS.find((p) => p.provider === nextProv);
                  if (meta && !editing) {
                    setBaseUrl(meta.defaultUrl);
                    setDefaultDatabase(meta.dbPlaceholder ?? '');
                  }
                }}
                className="w-full"
              >
                {providersForSignal.map((p) => (
                  <option key={p.provider} value={p.provider}>
                    {p.label}
                  </option>
                ))}
              </Select>
            </Field>
          </div>

          <Field label="Base URL" hint="http:// or https:// reachable from Control Plane" required>
            <Input
              value={baseUrl}
              onChange={(e) => setBaseUrl(e.target.value)}
              placeholder={currentProviderMeta.defaultUrl}
              className="mono"
              required
            />
          </Field>

          {currentProviderMeta.hasDatabase && (
            <Field label={currentProviderMeta.dbLabel || 'Database / Index'}>
              <Input
                value={defaultDatabase}
                onChange={(e) => setDefaultDatabase(e.target.value)}
                placeholder={currentProviderMeta.dbPlaceholder}
                className="mono"
              />
            </Field>
          )}

          <div className="grid gap-4 sm:grid-cols-2">
            <Field label="Authentication">
              <Select
                value={authType}
                onChange={(e) => setAuthType(e.target.value as 'none' | 'bearer' | 'basic' | 'header')}
                className="w-full"
              >
                <option value="none">None</option>
                <option value="bearer">Bearer Token</option>
                <option value="basic">Basic Auth</option>
                <option value="header">Custom Header</option>
              </Select>
            </Field>
            <Field label="Request Timeout (ms)" hint="500..60000">
              <Input
                type="number"
                min={500}
                max={60000}
                value={timeoutMs}
                onChange={(e) => setTimeoutMs(Number(e.target.value))}
                className="mono"
              />
            </Field>
          </div>

          {authType === 'basic' && (
            <Field label="Username" required>
              <Input value={authUsername} onChange={(e) => setAuthUsername(e.target.value)} required />
            </Field>
          )}

          {authType === 'header' && (
            <Field label="Header Name" required>
              <Input
                value={authHeader}
                onChange={(e) => setAuthHeader(e.target.value)}
                placeholder="X-API-Key"
                className="mono"
                required
              />
            </Field>
          )}

          {authType !== 'none' && (
            <Field
              label={authType === 'basic' ? 'Password' : 'Secret / Token'}
              hint={editing?.has_secret ? 'Leave blank to keep stored secret' : 'Stored write-only in SQLite'}
            >
              <Input
                type="password"
                value={authSecret}
                onChange={(e) => setAuthSecret(e.target.value)}
                placeholder={editing?.has_secret ? '•••••••• (unchanged)' : 'Enter secret'}
              />
            </Field>
          )}

          <Field label="Extra Headers (JSON)" hint='e.g. {"X-Scope-OrgID": "tenant-1"}'>
            <Textarea
              rows={2}
              value={extraHeadersText}
              onChange={(e) => setExtraHeadersText(e.target.value)}
              className="mono text-xs"
            />
          </Field>

          <div className="space-y-3 rounded border border-[#DCE1E7] bg-[#F4F5F5]/60 p-3.5 dark:border-[#2C3235] dark:bg-[#141619]">
            <div className="flex items-center justify-between">
              <div className="flex items-center gap-1.5 text-xs font-semibold text-[#24292E] dark:text-[#F0F2F5]">
                <ShieldCheck className="h-3.5 w-3.5 text-[#5794F2]" />
                TLS / mTLS Transport
              </div>
              <label className="flex items-center gap-2 text-xs text-slate-600 dark:text-[#CCCCDC]">
                <Switch checked={insecureSkipVerify} onChange={setInsecureSkipVerify} />
                Skip TLS Verify
              </label>
            </div>
            <Field label="SNI Server Name" hint="Optional hostname override for TLS verification">
              <Input
                value={tlsServerName}
                onChange={(e) => setTlsServerName(e.target.value)}
                placeholder="prometheus.internal"
                className="mono text-xs"
              />
            </Field>
            <Field label="CA Certificate PEM" hint="Custom Root/CA to trust private HTTPS servers">
              <Textarea
                rows={3}
                value={tlsCaCertPem}
                onChange={(e) => setTlsCaCertPem(e.target.value)}
                placeholder="-----BEGIN CERTIFICATE-----"
                className="mono text-[11px]"
              />
            </Field>
            <div className="grid gap-3 sm:grid-cols-2">
              <Field label="Client Certificate PEM" hint="For mTLS">
                <Textarea
                  rows={3}
                  value={tlsClientCertPem}
                  onChange={(e) => setTlsClientCertPem(e.target.value)}
                  placeholder="-----BEGIN CERTIFICATE-----"
                  className="mono text-[11px]"
                />
              </Field>
              <Field
                label="Client Private Key PEM"
                hint={editing?.has_client_key ? 'Stored · leave blank to keep' : 'Write-only'}
              >
                <Textarea
                  rows={3}
                  value={tlsClientKeyPem}
                  onChange={(e) => setTlsClientKeyPem(e.target.value)}
                  placeholder={editing?.has_client_key ? '•••••••• (stored)' : '-----BEGIN PRIVATE KEY-----'}
                  className="mono text-[11px]"
                />
              </Field>
            </div>
          </div>

          <div className="flex flex-wrap items-center gap-6 rounded border border-[#DCE1E7] bg-[#F4F5F5] px-3.5 py-2.5 dark:border-[#2C3235] dark:bg-[#141619]">
            <label className="flex items-center gap-2 text-xs text-[#24292E] dark:text-[#CCCCDC]">
              <Switch checked={isDefault} onChange={setIsDefault} />
              Default for {SIGNAL_META[signal].label}
            </label>
            <label className="flex items-center gap-2 text-xs text-[#24292E] dark:text-[#CCCCDC]">
              <Switch checked={enabled} onChange={setEnabled} />
              Enabled
            </label>
          </div>
        </form>
      </Drawer>

      <ConfirmDialog
        open={!!deleting}
        title={`Delete connection "${deleting?.name}"?`}
        message="Dashboards using this datasource will switch to the next default connection for this signal."
        confirmLabel="Delete Connection"
        onCancel={() => setDeleting(null)}
        onConfirm={() => void handleDelete()}
      />
    </div>
  );
}
