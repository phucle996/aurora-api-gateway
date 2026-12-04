import React, { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { Plus, Pencil, Trash2, Server, X } from 'lucide-react';
import { apiRequest, buildQuery, formatError } from '@/api/client';
import type { OriginTLS, PageResponse, UpstreamItem, UpstreamServer, UpstreamUpsert } from '@/api/types';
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

const PAGE_SIZE = 25;

interface UpstreamForm {
  id: string;
  name: string;
  algorithm: 'round_robin' | 'least_conn' | 'ip_hash';
  keepalive: number;
  servers: UpstreamServer[];
  originTLS: OriginTLS;
  enabled: boolean;
}

const emptyForm = (): UpstreamForm => ({
  id: '',
  name: '',
  algorithm: 'round_robin',
  keepalive: 32,
  servers: [{ addr: '127.0.0.1:9000', weight: 1, max_fails: 3, fail_timeout: '10s', backup: false }],
  originTLS: {
    enabled: false,
    verify_cert: true,
    sni_host: '',
    ca_cert: '',
    mtls: false,
    client_cert: '',
    client_key: '',
  },
  enabled: true,
});

export function UpstreamsPage() {
  const [items, setItems] = useState<UpstreamItem[]>([]);
  const [total, setTotal] = useState(0);
  const [offset, setOffset] = useState(0);
  const [enabledFilter, setEnabledFilter] = useState('');
  const [loading, setLoading] = useState(true);

  const [drawerOpen, setDrawerOpen] = useState(false);
  const [editing, setEditing] = useState<UpstreamItem | null>(null);
  const [form, setForm] = useState<UpstreamForm>(emptyForm);
  const [saving, setSaving] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<UpstreamItem | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const q = buildQuery({ limit: PAGE_SIZE, offset, enabled: enabledFilter || undefined });
      const res = await apiRequest<PageResponse<UpstreamItem>>(`/api/v1/upstreams${q}`);
      setItems(res.items ?? []);
      setTotal(res.total);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setLoading(false);
    }
  }, [offset, enabledFilter]);

  useEffect(() => {
    void load();
  }, [load]);

  const openCreate = () => {
    setEditing(null);
    setForm(emptyForm());
    setDrawerOpen(true);
  };

  const openEdit = (item: UpstreamItem) => {
    setEditing(item);
    setForm({
      id: item.id,
      name: item.name,
      algorithm: item.algorithm,
      keepalive: item.keepalive,
      servers: item.servers.map((s) => ({ ...s })),
      originTLS: item.origin_tls
        ? { ...item.origin_tls }
        : { enabled: false, verify_cert: true, sni_host: '', ca_cert: '', mtls: false, client_cert: '', client_key: '' },
      enabled: item.enabled,
    });
    setDrawerOpen(true);
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    setSaving(true);
    const payload: UpstreamUpsert = {
      name: form.name.trim() || undefined,
      algorithm: form.algorithm,
      keepalive: Number(form.keepalive),
      servers: form.servers.map((s) => ({
        addr: s.addr.trim(),
        weight: Number(s.weight) || 1,
        max_fails: Number(s.max_fails) || 0,
        fail_timeout: s.fail_timeout?.trim() || undefined,
        backup: !!s.backup,
      })),
      origin_tls: form.originTLS.enabled ? form.originTLS : undefined,
      enabled: form.enabled,
    };
    try {
      if (editing) {
        await apiRequest(`/api/v1/upstreams/${encodeURIComponent(editing.id)}`, {
          method: 'PUT',
          ifMatch: editing.version,
          body: payload,
        });
        toast.success(`Updated upstream "${editing.id}"`);
      } else if (form.id.trim()) {
        await apiRequest(`/api/v1/upstreams/${encodeURIComponent(form.id.trim())}`, {
          method: 'PUT',
          body: payload,
        });
        toast.success(`Created upstream "${form.id.trim()}"`);
      } else {
        await apiRequest('/api/v1/upstreams', { method: 'POST', body: payload });
        toast.success('Created upstream');
      }
      setDrawerOpen(false);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setSaving(false);
    }
  };

  const handleToggle = async (item: UpstreamItem, next: boolean) => {
    try {
      await apiRequest(`/api/v1/upstreams/${encodeURIComponent(item.id)}/enabled`, {
        method: 'PATCH',
        ifMatch: item.version,
        body: { enabled: next },
      });
      toast.success(`Upstream "${item.id}" ${next ? 'enabled' : 'disabled'}`);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  const handleDelete = async () => {
    if (!deleteTarget) return;
    try {
      await apiRequest(`/api/v1/upstreams/${encodeURIComponent(deleteTarget.id)}`, { method: 'DELETE' });
      toast.success(`Deleted upstream "${deleteTarget.id}"`);
      setDeleteTarget(null);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  const updateServer = (idx: number, patch: Partial<UpstreamServer>) => {
    setForm((prev) => {
      const next = [...prev.servers];
      next[idx] = { ...next[idx], ...patch };
      return { ...prev, servers: next };
    });
  };

  return (
    <div className="space-y-5">
      <PageHeader
        title="Upstreams"
        description="Backend server pools with load balancing, keepalive pooling, and Origin TLS/mTLS."
        actions={
          <Button variant="primary" onClick={openCreate}>
            <Plus className="h-4 w-4" /> Create Upstream
          </Button>
        }
      />

      <div className="flex items-center gap-2.5">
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
          <div className="p-10 text-center text-xs text-slate-400">Loading upstreams…</div>
        ) : items.length === 0 ? (
          <EmptyState
            icon={<Server className="h-5 w-5" />}
            title="No upstreams configured"
            description="Create a backend pool to target from L7 routes or L4 listeners."
            action={
              <Button variant="primary" size="sm" onClick={openCreate}>
                <Plus className="h-3.5 w-3.5" /> Create Upstream
              </Button>
            }
          />
        ) : (
          <>
            <div className="overflow-x-auto">
              <table className="w-full text-left text-[13px]">
                <thead className="border-b border-slate-200 bg-slate-50/70 text-[11px] font-semibold uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                  <tr>
                    <th className="px-5 py-3">Upstream</th>
                    <th className="px-4 py-3">Algorithm</th>
                    <th className="px-4 py-3">Servers</th>
                    <th className="px-4 py-3">Keepalive</th>
                    <th className="px-4 py-3">Origin TLS</th>
                    <th className="px-4 py-3">Enabled</th>
                    <th className="px-5 py-3 text-right">Actions</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-[#24282E]">
                  {items.map((u) => (
                    <tr key={u.id} className="hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60">
                      <td className="px-5 py-3">
                        <div className="font-medium text-slate-900 dark:text-[#F0F2F5]">{u.name || u.id}</div>
                        <div className="text-[11px] text-slate-400 mono">
                          {u.id} · v{u.version}
                        </div>
                      </td>
                      <td className="px-4 py-3">
                        <Badge tone="indigo" className="mono">
                          {u.algorithm}
                        </Badge>
                      </td>
                      <td className="px-4 py-3">
                        <div className="flex flex-wrap gap-1">
                          {u.servers.map((s, i) => (
                            <Badge key={i} tone="neutral" className="mono text-[11px]">
                              {s.addr}
                              {s.weight && s.weight !== 1 ? ` w=${s.weight}` : ''}
                              {s.backup ? ' (bak)' : ''}
                            </Badge>
                          ))}
                        </div>
                      </td>
                      <td className="px-4 py-3 mono text-xs tabular-nums">{u.keepalive}</td>
                      <td className="px-4 py-3">
                        {u.origin_tls?.enabled ? (
                          <Badge tone={u.origin_tls.mtls ? 'teal' : 'emerald'}>
                            {u.origin_tls.mtls ? 'mTLS' : 'TLS'}
                          </Badge>
                        ) : (
                          <span className="text-xs text-slate-400">Plain</span>
                        )}
                      </td>
                      <td className="px-4 py-3">
                        <Switch checked={u.enabled} onChange={(next) => void handleToggle(u, next)} />
                      </td>
                      <td className="px-5 py-3 text-right">
                        <div className="inline-flex items-center gap-1">
                          <Button size="sm" variant="ghost" onClick={() => openEdit(u)}>
                            <Pencil className="h-3.5 w-3.5" />
                          </Button>
                          <Button size="sm" variant="ghost" onClick={() => setDeleteTarget(u)}>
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
        title={editing ? `Edit Upstream: ${editing.id}` : 'Create Upstream'}
        subtitle={editing ? `version ${editing.version}` : 'Backend pool definition'}
        footer={
          <>
            <Button variant="secondary" onClick={() => setDrawerOpen(false)}>
              Cancel
            </Button>
            <Button variant="primary" onClick={handleSave} disabled={saving}>
              {saving ? 'Saving…' : editing ? 'Save Changes' : 'Create Upstream'}
            </Button>
          </>
        }
      >
        <form onSubmit={handleSave} className="space-y-4">
          <div className="grid grid-cols-2 gap-3.5">
            <Field label="Upstream ID" hint={editing ? 'Immutable' : 'Lowercase slug (no dots)'}>
              <Input
                value={form.id}
                onChange={(e) => setForm({ ...form, id: e.target.value })}
                disabled={!!editing}
                placeholder="orders-api"
                className="mono"
              />
            </Field>
            <Field label="Display Name">
              <Input
                value={form.name}
                onChange={(e) => setForm({ ...form, name: e.target.value })}
                placeholder="Orders Service Pool"
              />
            </Field>
          </div>

          <div className="grid grid-cols-2 gap-3.5">
            <Field label="Balancing Algorithm">
              <Select
                value={form.algorithm}
                onChange={(e) => setForm({ ...form, algorithm: e.target.value as UpstreamForm['algorithm'] })}
                className="w-full"
              >
                <option value="round_robin">round_robin</option>
                <option value="least_conn">least_conn</option>
                <option value="ip_hash">ip_hash</option>
              </Select>
            </Field>
            <Field label="Keepalive Connections">
              <Input
                type="number"
                min={0}
                max={65535}
                value={form.keepalive}
                onChange={(e) => setForm({ ...form, keepalive: Number(e.target.value) })}
                className="mono"
              />
            </Field>
          </div>

          <div className="space-y-2">
            <div className="flex items-center justify-between">
              <span className="text-xs font-semibold text-slate-700 dark:text-[#CCCCDC]">Backend Servers</span>
              <Button
                type="button"
                size="sm"
                variant="secondary"
                onClick={() =>
                  setForm((prev) => ({
                    ...prev,
                    servers: [...prev.servers, { addr: '', weight: 1, max_fails: 3, fail_timeout: '10s', backup: false }],
                  }))
                }
              >
                <Plus className="h-3 w-3" /> Add Server
              </Button>
            </div>
            <div className="grid grid-cols-[1fr_76px_80px_92px_58px_28px] items-center gap-2 px-2 text-[11px] font-medium text-slate-500 dark:text-[#8E95A5]">
              <span>Address (host:port)</span>
              <span>Weight</span>
              <span>Max Fails</span>
              <span>Fail Timeout</span>
              <span>Backup</span>
              <span />
            </div>
            {form.servers.map((srv, idx) => (
              <div
                key={idx}
                className="grid grid-cols-[1fr_76px_80px_92px_58px_28px] items-center gap-2 rounded border border-slate-200 p-2 dark:border-[#2C3235] dark:bg-[#141619]"
              >
                <Input
                  value={srv.addr}
                  onChange={(e) => updateServer(idx, { addr: e.target.value })}
                  placeholder="10.0.0.10:8080"
                  className="mono"
                  required
                />
                <Input
                  type="number"
                  min={1}
                  value={srv.weight ?? 1}
                  onChange={(e) => updateServer(idx, { weight: Number(e.target.value) })}
                  className="mono"
                />
                <Input
                  type="number"
                  min={0}
                  value={srv.max_fails ?? 0}
                  onChange={(e) => updateServer(idx, { max_fails: Number(e.target.value) })}
                  className="mono"
                />
                <Input
                  value={srv.fail_timeout ?? ''}
                  onChange={(e) => updateServer(idx, { fail_timeout: e.target.value })}
                  placeholder="10s"
                  className="mono"
                />
                <label className="flex items-center justify-center gap-1 text-[11px] text-slate-600 dark:text-[#8E95A5] cursor-pointer">
                  <input
                    type="checkbox"
                    checked={!!srv.backup}
                    onChange={(e) => updateServer(idx, { backup: e.target.checked })}
                  />
                </label>
                {form.servers.length > 1 ? (
                  <button
                    type="button"
                    onClick={() => setForm({ ...form, servers: form.servers.filter((_, i) => i !== idx) })}
                    className="p-1 text-rose-500 hover:bg-rose-500/10 rounded cursor-pointer"
                  >
                    <X className="h-3.5 w-3.5" />
                  </button>
                ) : (
                  <span />
                )}
              </div>
            ))}
          </div>

          <div className="space-y-3 rounded-xl border border-slate-200 bg-slate-50/60 p-4 dark:border-[#2C3235] dark:bg-[#141619]">
            <div className="flex items-center justify-between">
              <span className="text-xs font-semibold text-slate-700 dark:text-[#CCCCDC]">Origin TLS / mTLS</span>
              <Switch
                checked={form.originTLS.enabled}
                onChange={(v) => setForm({ ...form, originTLS: { ...form.originTLS, enabled: v } })}
              />
            </div>
            {form.originTLS.enabled && (
              <div className="space-y-3 pt-1">
                <div className="grid grid-cols-2 gap-3">
                  <Field label="SNI Host">
                    <Input
                      value={form.originTLS.sni_host ?? ''}
                      onChange={(e) => setForm({ ...form, originTLS: { ...form.originTLS, sni_host: e.target.value } })}
                      placeholder="internal.service.local"
                      className="mono"
                    />
                  </Field>
                  <div className="flex items-end gap-4 pb-2">
                    <label className="flex items-center gap-2 text-xs cursor-pointer">
                      <Switch
                        checked={form.originTLS.verify_cert}
                        onChange={(v) => setForm({ ...form, originTLS: { ...form.originTLS, verify_cert: v } })}
                      />
                      Verify cert
                    </label>
                    <label className="flex items-center gap-2 text-xs cursor-pointer">
                      <Switch
                        checked={form.originTLS.mtls}
                        onChange={(v) => setForm({ ...form, originTLS: { ...form.originTLS, mtls: v } })}
                      />
                      mTLS
                    </label>
                  </div>
                </div>
                <Field label="Origin CA Cert PEM">
                  <Textarea
                    rows={3}
                    value={form.originTLS.ca_cert ?? ''}
                    onChange={(e) => setForm({ ...form, originTLS: { ...form.originTLS, ca_cert: e.target.value } })}
                    placeholder="-----BEGIN CERTIFICATE-----"
                    className="mono text-xs"
                  />
                </Field>
                {form.originTLS.mtls && (
                  <div className="grid grid-cols-2 gap-3">
                    <Field label="Client Cert PEM" required>
                      <Textarea
                        rows={3}
                        value={form.originTLS.client_cert ?? ''}
                        onChange={(e) =>
                          setForm({ ...form, originTLS: { ...form.originTLS, client_cert: e.target.value } })
                        }
                        className="mono text-xs"
                      />
                    </Field>
                    <Field label="Client Key PEM" required>
                      <Textarea
                        rows={3}
                        value={form.originTLS.client_key ?? ''}
                        onChange={(e) =>
                          setForm({ ...form, originTLS: { ...form.originTLS, client_key: e.target.value } })
                        }
                        className="mono text-xs"
                      />
                    </Field>
                  </div>
                )}
              </div>
            )}
          </div>

          <label className="flex items-center gap-2 text-xs font-medium cursor-pointer">
            <Switch checked={form.enabled} onChange={(v) => setForm({ ...form, enabled: v })} />
            Enabled
          </label>
        </form>
      </Drawer>

      <ConfirmDialog
        open={!!deleteTarget}
        title="Delete upstream?"
        message={`Upstream "${deleteTarget?.id}" cannot be deleted while referenced by routes or L4 listeners.`}
        confirmLabel="Delete Upstream"
        onCancel={() => setDeleteTarget(null)}
        onConfirm={() => void handleDelete()}
      />
    </div>
  );
}
