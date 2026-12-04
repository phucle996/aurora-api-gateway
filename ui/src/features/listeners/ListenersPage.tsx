import React, { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { Plus, Pencil, Trash2, Radio, X } from 'lucide-react';
import { apiRequest, buildQuery, formatError } from '@/api/client';
import type { ListenerACLRule, ListenerItem, ListenerUpsert, PageResponse, SSLItem, UpstreamItem } from '@/api/types';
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
} from '@/components/ui';

const PAGE_SIZE = 25;

interface ListenerForm {
  id: string;
  name: string;
  bind: string;
  port: number;
  protocol: 'http' | 'https' | 'tcp' | 'udp';
  http1: boolean;
  http2: boolean;
  http3: boolean;
  proxy_protocol: boolean;
  default_ssl_id: string;
  forward_target_type: 'upstream' | 'endpoint';
  upstream_id: string;
  direct_endpoint: string;
  acl: ListenerACLRule[];
  proxy_timeout: string;
  proxy_connect_timeout: string;
  enabled: boolean;
}

const emptyForm = (): ListenerForm => ({
  id: '',
  name: '',
  bind: '0.0.0.0',
  port: 8081,
  protocol: 'http',
  http1: true,
  http2: false,
  http3: false,
  proxy_protocol: false,
  default_ssl_id: '',
  forward_target_type: 'upstream',
  upstream_id: '',
  direct_endpoint: '',
  acl: [],
  proxy_timeout: '',
  proxy_connect_timeout: '',
  enabled: true,
});

export function ListenersPage() {
  const [items, setItems] = useState<ListenerItem[]>([]);
  const [total, setTotal] = useState(0);
  const [offset, setOffset] = useState(0);
  const [protoFilter, setProtoFilter] = useState('');
  const [enabledFilter, setEnabledFilter] = useState('');
  const [loading, setLoading] = useState(true);

  const [ssls, setSSLs] = useState<SSLItem[]>([]);
  const [upstreams, setUpstreams] = useState<UpstreamItem[]>([]);

  const [drawerOpen, setDrawerOpen] = useState(false);
  const [editing, setEditing] = useState<ListenerItem | null>(null);
  const [form, setForm] = useState<ListenerForm>(emptyForm);
  const [saving, setSaving] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<ListenerItem | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const q = buildQuery({
        limit: PAGE_SIZE,
        offset,
        protocol: protoFilter || undefined,
        enabled: enabledFilter || undefined,
      });
      const res = await apiRequest<PageResponse<ListenerItem>>(`/api/v1/listeners${q}`);
      setItems(res.items ?? []);
      setTotal(res.total);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setLoading(false);
    }
  }, [offset, protoFilter, enabledFilter]);

  const loadRefs = useCallback(async () => {
    try {
      const [sRes, uRes] = await Promise.all([
        apiRequest<PageResponse<SSLItem>>('/api/v1/ssls?limit=500'),
        apiRequest<PageResponse<UpstreamItem>>('/api/v1/upstreams?limit=500'),
      ]);
      setSSLs(sRes.items ?? []);
      setUpstreams(uRes.items ?? []);
    } catch {
      // ignore
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const openCreate = () => {
    setEditing(null);
    setForm(emptyForm());
    setDrawerOpen(true);
    void loadRefs();
  };

  const openEdit = (item: ListenerItem) => {
    setEditing(item);
    setForm({
      id: item.id,
      name: item.name,
      bind: item.bind,
      port: item.port,
      protocol: item.protocol,
      http1: item.http1,
      http2: item.http2,
      http3: item.http3,
      proxy_protocol: item.proxy_protocol,
      default_ssl_id: item.default_ssl_id ?? '',
      forward_target_type: item.forward_target_type === 'endpoint' ? 'endpoint' : 'upstream',
      upstream_id: item.upstream_id ?? '',
      direct_endpoint: item.direct_endpoint ?? '',
      acl: [...(item.acl ?? [])],
      proxy_timeout: item.proxy_timeout ?? '',
      proxy_connect_timeout: item.proxy_connect_timeout ?? '',
      enabled: item.enabled,
    });
    setDrawerOpen(true);
    void loadRefs();
  };

  const isL7 = form.protocol === 'http' || form.protocol === 'https';

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    setSaving(true);
    const payload: ListenerUpsert = {
      name: form.name.trim() || undefined,
      bind: form.bind.trim() || '0.0.0.0',
      port: Number(form.port),
      protocol: form.protocol,
      proxy_protocol: form.protocol === 'udp' ? false : form.proxy_protocol,
      enabled: form.enabled,
    };
    if (isL7) {
      if (!form.http1 && !form.http2 && !(form.protocol === 'https' && form.http3)) {
        toast.error('At least one HTTP protocol version (HTTP/1.1, HTTP/2, or HTTP/3) must be enabled');
        setSaving(false);
        return;
      }
      payload.http1 = form.http1;
      payload.http2 = form.http2;
      if (form.protocol === 'https') {
        payload.http3 = form.http3;
        payload.default_ssl_id = form.default_ssl_id || undefined;
      }
    } else {
      payload.forward_target_type = form.forward_target_type;
      if (form.forward_target_type === 'upstream') {
        payload.upstream_id = form.upstream_id;
      } else {
        payload.direct_endpoint = form.direct_endpoint.trim();
      }
      payload.acl = form.acl;
      payload.proxy_timeout = form.proxy_timeout.trim() || undefined;
      payload.proxy_connect_timeout = form.proxy_connect_timeout.trim() || undefined;
    }

    try {
      if (editing) {
        await apiRequest(`/api/v1/listeners/${encodeURIComponent(editing.id)}`, {
          method: 'PUT',
          ifMatch: editing.version,
          body: payload,
        });
        toast.success(`Updated listener "${editing.id}"`);
      } else if (form.id.trim()) {
        await apiRequest(`/api/v1/listeners/${encodeURIComponent(form.id.trim())}`, {
          method: 'PUT',
          body: payload,
        });
        toast.success(`Created listener "${form.id.trim()}"`);
      } else {
        await apiRequest('/api/v1/listeners', { method: 'POST', body: payload });
        toast.success('Created listener');
      }
      setDrawerOpen(false);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setSaving(false);
    }
  };

  const handleToggle = async (item: ListenerItem, next: boolean) => {
    try {
      await apiRequest(`/api/v1/listeners/${encodeURIComponent(item.id)}/enabled`, {
        method: 'PATCH',
        ifMatch: item.version,
        body: { enabled: next },
      });
      toast.success(`Listener "${item.id}" ${next ? 'enabled' : 'disabled'}`);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  const handleDelete = async () => {
    if (!deleteTarget) return;
    try {
      await apiRequest(`/api/v1/listeners/${encodeURIComponent(deleteTarget.id)}`, { method: 'DELETE' });
      toast.success(`Deleted listener "${deleteTarget.id}"`);
      setDeleteTarget(null);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  const addACL = () => {
    setForm((prev) => ({
      ...prev,
      acl: [...prev.acl, { cidr: '10.0.0.0/8', action: 'allow', priority: (prev.acl.length + 1) * 10 }],
    }));
  };

  return (
    <div className="space-y-5">
      <PageHeader
        title="Listeners"
        description="L7 (HTTP/HTTPS with HTTP/2 & HTTP/3) and L4 (TCP/UDP stream proxy with ACLs) bind endpoints."
        actions={
          <Button variant="primary" onClick={openCreate}>
            <Plus className="h-4 w-4" /> Create Listener
          </Button>
        }
      />

      <div className="flex flex-wrap items-center gap-2.5">
        <Select
          value={protoFilter}
          onChange={(e) => {
            setOffset(0);
            setProtoFilter(e.target.value);
          }}
        >
          <option value="">All protocols</option>
          <option value="http">HTTP (L7)</option>
          <option value="https">HTTPS (L7)</option>
          <option value="tcp">TCP (L4)</option>
          <option value="udp">UDP (L4)</option>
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
          <div className="p-10 text-center text-xs text-slate-400">Loading listeners…</div>
        ) : items.length === 0 ? (
          <EmptyState
            icon={<Radio className="h-5 w-5" />}
            title="No listeners configured"
            description="Define at least one HTTP, HTTPS, TCP, or UDP listener for your gateway."
            action={
              <Button variant="primary" size="sm" onClick={openCreate}>
                <Plus className="h-3.5 w-3.5" /> Create Listener
              </Button>
            }
          />
        ) : (
          <>
            <div className="overflow-x-auto">
              <table className="w-full text-left text-[13px]">
                <thead className="border-b border-slate-200 bg-slate-50/70 text-[11px] font-semibold uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                  <tr>
                    <th className="px-5 py-3">Listener</th>
                    <th className="px-4 py-3">Bind Address</th>
                    <th className="px-4 py-3">Protocol</th>
                    <th className="px-4 py-3">Target / Capabilities</th>
                    <th className="px-4 py-3">Enabled</th>
                    <th className="px-5 py-3 text-right">Actions</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-[#24282E]">
                  {items.map((l) => {
                    const l7 = l.protocol === 'http' || l.protocol === 'https';
                    return (
                      <tr key={l.id} className="hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60">
                        <td className="px-5 py-3">
                          <div className="font-medium text-slate-900 dark:text-[#F0F2F5]">{l.name || l.id}</div>
                          <div className="text-[11px] text-slate-400 mono">
                            {l.id} · v{l.version}
                          </div>
                        </td>
                        <td className="px-4 py-3 mono text-xs font-medium text-slate-800 dark:text-[#F0F2F5]">
                          {l.bind}:{l.port}
                        </td>
                        <td className="px-4 py-3">
                          <Badge tone={l7 ? 'cyan' : 'violet'} className="uppercase">
                            {l.protocol}
                          </Badge>
                        </td>
                        <td className="px-4 py-3">
                          <div className="flex flex-wrap items-center gap-1.5">
                            {l7 ? (
                              <>
                                {l.http1 && <Badge tone="neutral">HTTP/1.1</Badge>}
                                {l.http2 && <Badge tone="teal">HTTP/2</Badge>}
                                {l.http3 && <Badge tone="emerald">HTTP/3</Badge>}
                                {l.default_ssl_id && (
                                  <Badge tone="neutral" className="mono">
                                    ssl:{l.default_ssl_id}
                                  </Badge>
                                )}
                              </>
                            ) : (
                              <>
                                <Badge tone="neutral" className="mono">
                                  {l.forward_target_type === 'endpoint'
                                    ? l.direct_endpoint
                                    : `up:${l.upstream_id}`}
                                </Badge>
                                {(l.acl?.length ?? 0) > 0 && (
                                  <Badge tone="amber">{l.acl?.length} ACL</Badge>
                                )}
                              </>
                            )}
                            {l.proxy_protocol && <Badge tone="neutral">PROXY</Badge>}
                          </div>
                        </td>
                        <td className="px-4 py-3">
                          <Switch checked={l.enabled} onChange={(next) => void handleToggle(l, next)} />
                        </td>
                        <td className="px-5 py-3 text-right">
                          <div className="inline-flex items-center gap-1">
                            <Button size="sm" variant="ghost" onClick={() => openEdit(l)}>
                              <Pencil className="h-3.5 w-3.5" />
                            </Button>
                            <Button size="sm" variant="ghost" onClick={() => setDeleteTarget(l)}>
                              <Trash2 className="h-3.5 w-3.5 text-rose-500" />
                            </Button>
                          </div>
                        </td>
                      </tr>
                    );
                  })}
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
        title={editing ? `Edit Listener: ${editing.id}` : 'Create Listener'}
        subtitle={editing ? `version ${editing.version}` : 'L7 or L4 bind listener'}
        footer={
          <>
            <Button variant="secondary" onClick={() => setDrawerOpen(false)}>
              Cancel
            </Button>
            <Button variant="primary" onClick={handleSave} disabled={saving}>
              {saving ? 'Saving…' : editing ? 'Save Changes' : 'Create Listener'}
            </Button>
          </>
        }
      >
        <form onSubmit={handleSave} className="space-y-4">
          <div className="grid grid-cols-2 gap-3.5">
            <Field label="Listener ID" hint={editing ? 'Immutable' : 'Optional slug'}>
              <Input
                value={form.id}
                onChange={(e) => setForm({ ...form, id: e.target.value })}
                disabled={!!editing}
                placeholder="https-edge-443"
                className="mono"
              />
            </Field>
            <Field label="Display Name">
              <Input
                value={form.name}
                onChange={(e) => setForm({ ...form, name: e.target.value })}
                placeholder="Edge HTTPS"
              />
            </Field>
          </div>

          <div className="grid grid-cols-3 gap-3.5">
            <Field label="Protocol" required>
              <Select
                value={form.protocol}
                onChange={(e) => {
                  const p = e.target.value as ListenerForm['protocol'];
                  setForm({
                    ...form,
                    protocol: p,
                    http1: true,
                    http2: p === 'https',
                    http3: false,
                  });
                }}
                className="w-full"
              >
                <option value="http">HTTP (L7)</option>
                <option value="https">HTTPS (L7)</option>
                <option value="tcp">TCP (L4)</option>
                <option value="udp">UDP (L4)</option>
              </Select>
            </Field>
            <Field label="Bind IP" required>
              <Input
                value={form.bind}
                onChange={(e) => setForm({ ...form, bind: e.target.value })}
                placeholder="0.0.0.0"
                className="mono"
                required
              />
            </Field>
            <Field label="Port" required>
              <Input
                type="number"
                min={1}
                max={65535}
                value={form.port}
                onChange={(e) => setForm({ ...form, port: Number(e.target.value) })}
                className="mono"
                required
              />
            </Field>
          </div>

          {isL7 ? (
            <div className="space-y-4 rounded-md border border-slate-200 bg-slate-50/60 p-4 dark:border-[#2C3235] dark:bg-[#141619]">
              <div className="flex items-center justify-between">
                <span className="text-xs font-semibold text-slate-700 dark:text-[#CCCCDC]">L7 HTTP Versions</span>
                <span className="text-[11px] text-slate-400 dark:text-[#8E95A5]">Select at least 1</span>
              </div>
              {form.protocol === 'https' && (
                <Field label="Default SSL Certificate" hint="Optional fallback SNI cert">
                  <Select
                    value={form.default_ssl_id}
                    onChange={(e) => setForm({ ...form, default_ssl_id: e.target.value })}
                    className="w-full mono"
                  >
                    <option value="">None (SNI-only)</option>
                    {ssls.map((s) => (
                      <option key={s.id} value={s.id}>
                        {s.id} ({s.snis.join(', ')})
                      </option>
                    ))}
                  </Select>
                </Field>
              )}
              <div className="grid grid-cols-3 gap-2.5">
                {(() => {
                  const enabledCount =
                    (form.http1 ? 1 : 0) + (form.http2 ? 1 : 0) + (form.protocol === 'https' && form.http3 ? 1 : 0);
                  const h3Disabled = form.protocol !== 'https';
                  const toggleVersion = (key: 'http1' | 'http2' | 'http3', next: boolean) => {
                    if (!next && enabledCount <= 1) {
                      toast.error('At least one HTTP version must remain enabled');
                      return;
                    }
                    setForm((prev) => ({ ...prev, [key]: next }));
                  };
                  return (
                    <>
                      <label className="flex items-center justify-between rounded border border-slate-200 bg-white px-3 py-2 text-xs font-medium cursor-pointer dark:border-[#2C3235] dark:bg-[#181B1F]">
                        <span>HTTP/1.1</span>
                        <Switch
                          checked={form.http1}
                          disabled={form.http1 && enabledCount <= 1}
                          onChange={(v) => toggleVersion('http1', v)}
                        />
                      </label>
                      <label className="flex items-center justify-between rounded border border-slate-200 bg-white px-3 py-2 text-xs font-medium cursor-pointer dark:border-[#2C3235] dark:bg-[#181B1F]">
                        <span>HTTP/2</span>
                        <Switch
                          checked={form.http2}
                          disabled={form.http2 && enabledCount <= 1}
                          onChange={(v) => toggleVersion('http2', v)}
                        />
                      </label>
                      <label
                        title={h3Disabled ? 'HTTP/3 (QUIC) requires protocol HTTPS' : 'Enable HTTP/3 over UDP QUIC'}
                        className={`flex items-center justify-between rounded border border-slate-200 bg-white px-3 py-2 text-xs font-medium dark:border-[#2C3235] dark:bg-[#181B1F] ${
                          h3Disabled ? 'opacity-50 cursor-not-allowed' : 'cursor-pointer'
                        }`}
                      >
                        <span>
                          HTTP/3
                          {h3Disabled && <span className="ml-1 text-[10px] text-[#8E95A5]">(HTTPS)</span>}
                        </span>
                        <Switch
                          checked={form.protocol === 'https' && form.http3}
                          disabled={h3Disabled || (form.http3 && enabledCount <= 1)}
                          onChange={(v) => toggleVersion('http3', v)}
                        />
                      </label>
                    </>
                  );
                })()}
              </div>
            </div>
          ) : (
            <div className="space-y-4 rounded-xl border border-slate-200 bg-slate-50/60 p-4 dark:border-[#2C3235] dark:bg-[#141619]">
              <div className="text-xs font-semibold text-slate-700 dark:text-[#CCCCDC]">L4 Stream Forwarding</div>
              <div className="grid grid-cols-2 gap-3.5">
                <Field label="Target Type" required>
                  <Select
                    value={form.forward_target_type}
                    onChange={(e) =>
                      setForm({ ...form, forward_target_type: e.target.value as 'upstream' | 'endpoint' })
                    }
                    className="w-full"
                  >
                    <option value="upstream">Upstream Pool</option>
                    <option value="endpoint">Direct host:port</option>
                  </Select>
                </Field>
                {form.forward_target_type === 'upstream' ? (
                  <Field label="Upstream" required>
                    <Select
                      value={form.upstream_id}
                      onChange={(e) => setForm({ ...form, upstream_id: e.target.value })}
                      className="w-full mono"
                      required
                    >
                      <option value="">Select upstream…</option>
                      {upstreams.map((u) => (
                        <option key={u.id} value={u.id}>
                          {u.id}
                        </option>
                      ))}
                    </Select>
                  </Field>
                ) : (
                  <Field label="Direct Endpoint" required>
                    <Input
                      value={form.direct_endpoint}
                      onChange={(e) => setForm({ ...form, direct_endpoint: e.target.value })}
                      placeholder="10.0.0.30:5432"
                      className="mono"
                      required
                    />
                  </Field>
                )}
              </div>

              <div className="grid grid-cols-2 gap-3.5">
                <Field label="Proxy Timeout" hint="e.g. 10m, 1h">
                  <Input
                    value={form.proxy_timeout}
                    onChange={(e) => setForm({ ...form, proxy_timeout: e.target.value })}
                    placeholder="10m"
                    className="mono"
                  />
                </Field>
                <Field label="Connect Timeout" hint="e.g. 5s">
                  <Input
                    value={form.proxy_connect_timeout}
                    onChange={(e) => setForm({ ...form, proxy_connect_timeout: e.target.value })}
                    placeholder="5s"
                    className="mono"
                  />
                </Field>
              </div>

              <div className="space-y-2">
                <div className="flex items-center justify-between">
                  <span className="text-xs font-semibold text-slate-700 dark:text-[#CCCCDC]">L4 ACL Rules</span>
                  <Button type="button" size="sm" variant="secondary" onClick={addACL}>
                    <Plus className="h-3 w-3" /> Add Rule
                  </Button>
                </div>
                {form.acl.length > 0 && (
                  <div className="grid grid-cols-[1fr_100px_88px_32px] gap-2 px-0.5 text-[11px] font-medium text-slate-500 dark:text-[#8E95A5]">
                    <span>CIDR / IP</span>
                    <span>Action</span>
                    <span>Priority</span>
                    <span />
                  </div>
                )}
                {form.acl.map((rule, idx) => (
                  <div key={idx} className="grid grid-cols-[1fr_100px_88px_32px] gap-2 items-center">
                    <Input
                      value={rule.cidr}
                      onChange={(e) => {
                        const next = [...form.acl];
                        next[idx] = { ...next[idx], cidr: e.target.value };
                        setForm({ ...form, acl: next });
                      }}
                      placeholder="10.0.0.0/8"
                      className="mono"
                    />
                    <Select
                      value={rule.action}
                      onChange={(e) => {
                        const next = [...form.acl];
                        next[idx] = { ...next[idx], action: e.target.value as 'allow' | 'deny' };
                        setForm({ ...form, acl: next });
                      }}
                    >
                      <option value="allow">allow</option>
                      <option value="deny">deny</option>
                    </Select>
                    <Input
                      type="number"
                      min={1}
                      value={rule.priority}
                      onChange={(e) => {
                        const next = [...form.acl];
                        next[idx] = { ...next[idx], priority: Number(e.target.value) };
                        setForm({ ...form, acl: next });
                      }}
                      className="mono"
                    />
                    <button
                      type="button"
                      onClick={() => setForm({ ...form, acl: form.acl.filter((_, i) => i !== idx) })}
                      className="p-1.5 text-rose-500 hover:bg-rose-50 rounded cursor-pointer"
                    >
                      <X className="h-3.5 w-3.5" />
                    </button>
                  </div>
                ))}
              </div>
            </div>
          )}

          <div className="flex items-center gap-6">
            <label
              className={`flex items-center gap-2 text-xs font-medium ${
                form.protocol === 'udp' ? 'opacity-50 cursor-not-allowed' : 'cursor-pointer'
              }`}
              title={form.protocol === 'udp' ? 'PROXY Protocol is not supported on UDP listeners' : undefined}
            >
              <Switch
                checked={form.protocol !== 'udp' && form.proxy_protocol}
                disabled={form.protocol === 'udp'}
                onChange={(v) => setForm({ ...form, proxy_protocol: v })}
              />
              PROXY Protocol
            </label>
            <label className="flex items-center gap-2 text-xs font-medium cursor-pointer">
              <Switch checked={form.enabled} onChange={(v) => setForm({ ...form, enabled: v })} />
              Enabled
            </label>
          </div>
        </form>
      </Drawer>

      <ConfirmDialog
        open={!!deleteTarget}
        title="Delete listener?"
        message={`Listener "${deleteTarget?.id}" (${deleteTarget?.bind}:${deleteTarget?.port}) cannot be deleted while referenced by any route.`}
        confirmLabel="Delete Listener"
        onCancel={() => setDeleteTarget(null)}
        onConfirm={() => void handleDelete()}
      />
    </div>
  );
}
