import React, { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { Plus, Pencil, Trash2, Cable } from 'lucide-react';
import { apiRequest, buildQuery, formatError } from '@/api/client';
import type { ETPItem, ETPKindSpec, ETPTLS, ETPUpsert, PageResponse } from '@/api/types';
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
  Pagination,
  Select,
  Switch,
  Textarea,
} from '@/components/ui';
import { JsonEditor } from '@/components/JsonEditor';

const PAGE_SIZE = 25;

export function ETPsPage() {
  const [items, setItems] = useState<ETPItem[]>([]);
  const [catalog, setCatalog] = useState<ETPKindSpec[]>([]);
  const [total, setTotal] = useState(0);
  const [offset, setOffset] = useState(0);
  const [kindFilter, setKindFilter] = useState('');
  const [enabledFilter, setEnabledFilter] = useState('');
  const [loading, setLoading] = useState(true);

  const [drawerOpen, setDrawerOpen] = useState(false);
  const [editing, setEditing] = useState<ETPItem | null>(null);
  const [id, setId] = useState('');
  const [kind, setKind] = useState('redis');
  const [security, setSecurity] = useState('plain');
  const [poolSize, setPoolSize] = useState(4);
  const [connectTimeout, setConnectTimeout] = useState(3000);
  const [idleTimeout, setIdleTimeout] = useState(60000);
  const [tls, setTLS] = useState<ETPTLS>({ tls_version: 'auto', insecure_skip_verify: false });
  const [settingsText, setSettingsText] = useState('{\n  "host": "127.0.0.1",\n  "port": 6379\n}');
  const [enabled, setEnabled] = useState(true);
  const [saving, setSaving] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<ETPItem | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const q = buildQuery({
        limit: PAGE_SIZE,
        offset,
        kind: kindFilter || undefined,
        enabled: enabledFilter || undefined,
      });
      const res = await apiRequest<PageResponse<ETPItem>>(`/api/v1/etps${q}`);
      setItems(res.items ?? []);
      setTotal(res.total);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setLoading(false);
    }
  }, [offset, kindFilter, enabledFilter]);

  useEffect(() => {
    apiRequest<{ items: ETPKindSpec[] }>('/api/v1/etps/catalog')
      .then((res) => setCatalog(res.items ?? []))
      .catch(() => {});
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const openCreate = () => {
    setEditing(null);
    setId('');
    setKind('redis');
    setSecurity('plain');
    setPoolSize(4);
    setConnectTimeout(3000);
    setIdleTimeout(60000);
    setTLS({ tls_version: 'auto', insecure_skip_verify: false });
    setSettingsText('{\n  "host": "127.0.0.1",\n  "port": 6379\n}');
    setEnabled(true);
    setDrawerOpen(true);
  };

  const openEdit = (item: ETPItem) => {
    setEditing(item);
    setId(item.id);
    setKind(item.kind);
    setSecurity(item.security);
    setPoolSize(item.pool.pool_size);
    setConnectTimeout(item.pool.connect_timeout_ms);
    setIdleTimeout(item.pool.idle_timeout_ms);
    setTLS(item.tls ? { ...item.tls } : { tls_version: 'auto', insecure_skip_verify: false });
    setSettingsText(JSON.stringify(item.settings ?? {}, null, 2));
    setEnabled(item.enabled);
    setDrawerOpen(true);
  };

  const activeSpec = catalog.find((c) => c.kind === kind);
  const allowedSec = activeSpec?.allowed_securities ?? ['plain', 'tls', 'mtls'];

  const handleKindChange = (nextKind: string) => {
    setKind(nextKind);
    const spec = catalog.find((c) => c.kind === nextKind);
    if (spec && !spec.allowed_securities.includes(security)) {
      setSecurity(spec.allowed_securities[0] ?? 'plain');
    }
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    let settings: Record<string, unknown>;
    try {
      settings = JSON.parse(settingsText.trim() || '{}') as Record<string, unknown>;
    } catch (err) {
      toast.error(`Invalid settings JSON: ${err instanceof Error ? err.message : String(err)}`);
      return;
    }

    let tlsPayload: ETPTLS | undefined;
    if (security !== 'plain') {
      const cleaned: ETPTLS = {
        tls_version: tls.tls_version || 'auto',
        insecure_skip_verify: !!tls.insecure_skip_verify,
      };
      if (tls.server_name?.trim()) cleaned.server_name = tls.server_name.trim();
      if (tls.ca_cert_pem?.trim()) cleaned.ca_cert_pem = tls.ca_cert_pem.trim();
      if (tls.pinned_cert_sha256?.trim()) cleaned.pinned_cert_sha256 = tls.pinned_cert_sha256.trim();
      if (security === 'mtls' || security === 'start_tls') {
        if (tls.client_cert_pem?.trim()) cleaned.client_cert_pem = tls.client_cert_pem.trim();
        if (tls.client_key_pem?.trim()) cleaned.client_key_pem = tls.client_key_pem.trim();
      }
      tlsPayload = cleaned;
    }

    const payload: ETPUpsert = {
      kind,
      security,
      pool: {
        pool_size: Number(poolSize),
        connect_timeout_ms: Number(connectTimeout),
        idle_timeout_ms: Number(idleTimeout),
      },
      tls: tlsPayload,
      settings,
      enabled,
    };

    setSaving(true);
    try {
      if (editing) {
        await apiRequest(`/api/v1/etps/${encodeURIComponent(editing.id)}`, {
          method: 'PUT',
          ifMatch: editing.version,
          body: payload,
        });
        toast.success(`Updated ETP "${editing.id}"`);
      } else if (id.trim()) {
        await apiRequest(`/api/v1/etps/${encodeURIComponent(id.trim())}`, {
          method: 'PUT',
          body: payload,
        });
        toast.success(`Created ETP "${id.trim()}"`);
      } else {
        await apiRequest('/api/v1/etps', { method: 'POST', body: payload });
        toast.success('Created ETP');
      }
      setDrawerOpen(false);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setSaving(false);
    }
  };

  const handleToggle = async (item: ETPItem, next: boolean) => {
    try {
      await apiRequest(`/api/v1/etps/${encodeURIComponent(item.id)}/enabled`, {
        method: 'PATCH',
        ifMatch: item.version,
        body: { enabled: next },
      });
      toast.success(`ETP "${item.id}" ${next ? 'enabled' : 'disabled'}`);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  const handleDelete = async () => {
    if (!deleteTarget) return;
    try {
      await apiRequest(`/api/v1/etps/${encodeURIComponent(deleteTarget.id)}`, { method: 'DELETE' });
      toast.success(`Deleted ETP "${deleteTarget.id}"`);
      setDeleteTarget(null);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  return (
    <div className="space-y-5">
      <PageHeader
        title="External Transport Providers (ETP)"
        description="28 shared connection pools (KV, DB, IdP, Secrets, Observability, Streaming) with explicit host/port & TLS/mTLS."
        actions={
          <Button variant="primary" onClick={openCreate}>
            <Plus className="h-4 w-4" /> Create ETP
          </Button>
        }
      />

      <div className="flex flex-wrap items-center gap-2.5">
        <Select
          value={kindFilter}
          onChange={(e) => {
            setOffset(0);
            setKindFilter(e.target.value);
          }}
        >
          <option value="">All kinds ({catalog.length})</option>
          {catalog.map((c) => (
            <option key={c.kind} value={c.kind}>
              {c.kind} ({c.category})
            </option>
          ))}
        </Select>
        <Select
          value={enabledFilter}
          onChange={(e) => {
            setOffset(0);
            setEnabledFilter(e.target.value);
          }}
        >
          <option value="">All states</option>
          <option value="true">Enabled</option>
          <option value="false">Disabled</option>
        </Select>
      </div>

      <Card className="overflow-hidden">
        {loading ? (
          <div className="p-10 text-center text-xs text-slate-400">Loading ETPs…</div>
        ) : items.length === 0 ? (
          <EmptyState
            icon={<Cable className="h-5 w-5" />}
            title="No ETP connections configured"
            description="Define Redis, Postgres, Keycloak, OTLP, or Vault transports to bind into plugins."
            action={
              <Button variant="primary" size="sm" onClick={openCreate}>
                <Plus className="h-3.5 w-3.5" /> Create ETP
              </Button>
            }
          />
        ) : (
          <>
            <div className="overflow-x-auto">
              <table className="w-full text-left text-[13px]">
                <thead className="border-b border-slate-200 bg-slate-50/70 text-[11px] font-semibold uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                  <tr>
                    <th className="px-5 py-3">ETP ID</th>
                    <th className="px-4 py-3">Kind</th>
                    <th className="px-4 py-3">Security</th>
                    <th className="px-4 py-3">Endpoint</th>
                    <th className="px-4 py-3">Pool</th>
                    <th className="px-4 py-3">Enabled</th>
                    <th className="px-5 py-3 text-right">Actions</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-[#24282E]">
                  {items.map((e) => (
                    <tr key={e.id} className="hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60">
                      <td className="px-5 py-3">
                        <div className="mono font-medium text-slate-900 dark:text-[#F0F2F5]">{e.id}</div>
                        <div className="text-[11px] text-slate-400 mono">v{e.version}</div>
                      </td>
                      <td className="px-4 py-3">
                        <Badge tone="amber" className="mono">
                          {e.kind}
                        </Badge>
                      </td>
                      <td className="px-4 py-3">
                        <Badge tone={e.security === 'plain' ? 'neutral' : e.security === 'mtls' ? 'teal' : 'emerald'}>
                          {e.security}
                        </Badge>
                      </td>
                      <td className="px-4 py-3 mono text-xs text-slate-600 dark:text-[#CCCCDC]">
                        {e.settings?.host ? `${String(e.settings.host)}${e.settings.port ? `:${String(e.settings.port)}` : ''}` : '—'}
                      </td>
                      <td className="px-4 py-3 mono text-xs tabular-nums text-slate-500 dark:text-[#8E95A5]">
                        size={e.pool.pool_size} · {e.pool.connect_timeout_ms}ms
                      </td>
                      <td className="px-4 py-3">
                        <Switch checked={e.enabled} onChange={(next) => void handleToggle(e, next)} />
                      </td>
                      <td className="px-5 py-3 text-right">
                        <div className="inline-flex items-center gap-1">
                          <Button size="sm" variant="ghost" onClick={() => openEdit(e)}>
                            <Pencil className="h-3.5 w-3.5" />
                          </Button>
                          <Button size="sm" variant="ghost" onClick={() => setDeleteTarget(e)}>
                            <Trash2 className="h-3.5 w-3.5 text-rose-500" />
                          </Button>
                        </div>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            <Pagination total={total} limit={PAGE_SIZE} offset={offset} onChange={setOffset} />
          </>
        )}
      </Card>

      <Drawer
        open={drawerOpen}
        onClose={() => setDrawerOpen(false)}
        title={editing ? `Edit ETP: ${editing.id}` : 'Create ETP'}
        subtitle={editing ? `version ${editing.version}` : 'Configure explicit host/port + security (no raw URLs)'}
        footer={
          <>
            <Button variant="secondary" onClick={() => setDrawerOpen(false)}>
              Cancel
            </Button>
            <Button variant="primary" onClick={handleSave} disabled={saving}>
              {saving ? 'Saving…' : editing ? 'Save Changes' : 'Create ETP'}
            </Button>
          </>
        }
      >
        <form onSubmit={handleSave} className="space-y-4">
          <div className="grid grid-cols-3 gap-3.5">
            <Field label="ETP ID" hint={editing ? 'Immutable' : 'Optional slug'}>
              <Input
                value={id}
                onChange={(e) => setId(e.target.value)}
                disabled={!!editing}
                placeholder="redis-main"
                className="mono"
              />
            </Field>
            <Field label="Kind" required>
              <Select value={kind} onChange={(e) => handleKindChange(e.target.value)} className="w-full mono">
                {catalog.map((c) => (
                  <option key={c.kind} value={c.kind}>
                    {c.kind}
                  </option>
                ))}
              </Select>
            </Field>
            <Field label="Security" required>
              <Select value={security} onChange={(e) => setSecurity(e.target.value)} className="w-full mono">
                {allowedSec.map((s) => (
                  <option key={s} value={s}>
                    {s}
                  </option>
                ))}
              </Select>
            </Field>
          </div>

          <div className="grid grid-cols-3 gap-3.5">
            <Field label="Pool Size" hint="1..127">
              <Input type="number" min={1} max={127} value={poolSize} onChange={(e) => setPoolSize(Number(e.target.value))} className="mono" />
            </Field>
            <Field label="Connect Timeout (ms)">
              <Input type="number" min={1} value={connectTimeout} onChange={(e) => setConnectTimeout(Number(e.target.value))} className="mono" />
            </Field>
            <Field label="Idle Timeout (ms)">
              <Input type="number" min={0} value={idleTimeout} onChange={(e) => setIdleTimeout(Number(e.target.value))} className="mono" />
            </Field>
          </div>

          {security !== 'plain' && (
            <div className="space-y-3 rounded-xl border border-slate-200 bg-slate-50/60 p-4 dark:border-[#2C3235] dark:bg-[#141619]">
              <div className="text-xs font-semibold text-slate-700 dark:text-[#CCCCDC]">TLS / mTLS Transport</div>
              <div className="grid grid-cols-2 gap-3">
                <Field label="Server Name (SNI)">
                  <Input
                    value={tls.server_name ?? ''}
                    onChange={(e) => setTLS({ ...tls, server_name: e.target.value })}
                    placeholder="redis.internal"
                    className="mono"
                  />
                </Field>
                <Field label="TLS Version">
                  <Select
                    value={tls.tls_version ?? 'auto'}
                    onChange={(e) => setTLS({ ...tls, tls_version: e.target.value })}
                    className="w-full mono"
                  >
                    <option value="auto">auto</option>
                    <option value="1.2">1.2</option>
                    <option value="1.3">1.3</option>
                  </Select>
                </Field>
              </div>
              <Field label="CA Certificate PEM">
                <Textarea
                  rows={3}
                  value={tls.ca_cert_pem ?? ''}
                  onChange={(e) => setTLS({ ...tls, ca_cert_pem: e.target.value })}
                  className="mono text-xs"
                />
              </Field>
              {(security === 'mtls' || security === 'start_tls') && (
                <div className="grid grid-cols-2 gap-3">
                  <Field label="Client Cert PEM" required={security === 'mtls'}>
                    <Textarea
                      rows={3}
                      value={tls.client_cert_pem ?? ''}
                      onChange={(e) => setTLS({ ...tls, client_cert_pem: e.target.value })}
                      className="mono text-xs"
                    />
                  </Field>
                  <Field label="Client Key PEM" required={security === 'mtls'}>
                    <Textarea
                      rows={3}
                      value={tls.client_key_pem ?? ''}
                      onChange={(e) => setTLS({ ...tls, client_key_pem: e.target.value })}
                      className="mono text-xs"
                    />
                  </Field>
                </div>
              )}
              <label className="flex items-center gap-2 text-xs cursor-pointer">
                <Switch
                  checked={!!tls.insecure_skip_verify}
                  onChange={(v) => setTLS({ ...tls, insecure_skip_verify: v })}
                />
                Insecure skip verify (dev/testing only)
              </label>
            </div>
          )}

          <Field label="Settings JSON" hint="Use explicit host + port; raw URLs are rejected">
            <JsonEditor value={settingsText} onChange={setSettingsText} rows={8} />
          </Field>

          <label className="flex items-center gap-2 text-xs font-medium cursor-pointer">
            <Switch checked={enabled} onChange={setEnabled} />
            Enabled
          </label>
        </form>
      </Drawer>

      <ConfirmDialog
        open={!!deleteTarget}
        title="Delete ETP?"
        message={`ETP "${deleteTarget?.id}" (${deleteTarget?.kind}) cannot be deleted while bound to any plugin.`}
        confirmLabel="Delete ETP"
        onCancel={() => setDeleteTarget(null)}
        onConfirm={() => void handleDelete()}
      />
    </div>
  );
}
