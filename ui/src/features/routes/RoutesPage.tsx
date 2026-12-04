import React, { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { Plus, Pencil, Trash2, Waypoints, ArrowUp, ArrowDown, X, Search } from 'lucide-react';
import { apiRequest, buildQuery, formatError } from '@/api/client';
import type { ListenerItem, PageResponse, PluginItem, RouteItem, RouteUpsert, UpstreamItem } from '@/api/types';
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

interface RouteForm {
  id: string;
  name: string;
  host: string;
  path: string;
  priority: number;
  strip_path: boolean;
  websocket: boolean;
  max_compress_body_bytes: number;
  listener_ids: string[];
  upstream_id: string;
  ingress: string[];
  egress: string[];
  enabled: boolean;
}

const emptyForm = (): RouteForm => ({
  id: '',
  name: '',
  host: '*',
  path: '/',
  priority: 0,
  strip_path: false,
  websocket: false,
  max_compress_body_bytes: 0,
  listener_ids: [],
  upstream_id: '',
  ingress: [],
  egress: [],
  enabled: true,
});

export function RoutesPage() {
  const [items, setItems] = useState<RouteItem[]>([]);
  const [total, setTotal] = useState(0);
  const [offset, setOffset] = useState(0);
  const [hostFilter, setHostFilter] = useState('');
  const [enabledFilter, setEnabledFilter] = useState('');
  const [loading, setLoading] = useState(true);

  const [listeners, setListeners] = useState<ListenerItem[]>([]);
  const [upstreams, setUpstreams] = useState<UpstreamItem[]>([]);
  const [plugins, setPlugins] = useState<PluginItem[]>([]);

  const [drawerOpen, setDrawerOpen] = useState(false);
  const [editing, setEditing] = useState<RouteItem | null>(null);
  const [form, setForm] = useState<RouteForm>(emptyForm);
  const [saving, setSaving] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<RouteItem | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const q = buildQuery({
        limit: PAGE_SIZE,
        offset,
        host: hostFilter.trim() || undefined,
        enabled: enabledFilter || undefined,
      });
      const res = await apiRequest<PageResponse<RouteItem>>(`/api/v1/routes${q}`);
      setItems(res.items ?? []);
      setTotal(res.total);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setLoading(false);
    }
  }, [offset, hostFilter, enabledFilter]);

  const loadRefs = useCallback(async () => {
    try {
      const [lRes, uRes, pRes] = await Promise.all([
        apiRequest<PageResponse<ListenerItem>>('/api/v1/listeners?limit=500'),
        apiRequest<PageResponse<UpstreamItem>>('/api/v1/upstreams?limit=500'),
        apiRequest<PageResponse<PluginItem>>('/api/v1/plugins?limit=500'),
      ]);
      setListeners((lRes.items ?? []).filter((l) => l.protocol === 'http' || l.protocol === 'https'));
      setUpstreams(uRes.items ?? []);
      setPlugins(pRes.items ?? []);
    } catch {
      // Ref lists are best-effort for dropdowns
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

  const openEdit = (item: RouteItem) => {
    setEditing(item);
    setForm({
      id: item.id,
      name: item.name,
      host: item.host,
      path: item.path,
      priority: item.priority,
      strip_path: item.strip_path,
      websocket: item.websocket,
      max_compress_body_bytes: item.max_compress_body_bytes,
      listener_ids: [...(item.listener_ids ?? [])],
      upstream_id: item.upstream_id ?? '',
      ingress: [...(item.ingress ?? [])],
      egress: [...(item.egress ?? [])],
      enabled: item.enabled,
    });
    setDrawerOpen(true);
    void loadRefs();
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    setSaving(true);
    const payload: RouteUpsert = {
      name: form.name.trim() || undefined,
      host: form.host.trim(),
      path: form.path.trim() || '/',
      priority: Number(form.priority) || 0,
      strip_path: form.strip_path,
      websocket: form.websocket,
      max_compress_body_bytes: Number(form.max_compress_body_bytes) || 0,
      listener_ids: form.listener_ids,
      upstream_id: form.upstream_id || undefined,
      ingress: form.ingress,
      egress: form.egress,
      enabled: form.enabled,
    };
    try {
      if (editing) {
        await apiRequest(`/api/v1/routes/${encodeURIComponent(editing.id)}`, {
          method: 'PUT',
          ifMatch: editing.version,
          body: payload,
        });
        toast.success(`Updated route "${editing.id}"`);
      } else if (form.id.trim()) {
        await apiRequest(`/api/v1/routes/${encodeURIComponent(form.id.trim())}`, {
          method: 'PUT',
          body: payload,
        });
        toast.success(`Created route "${form.id.trim()}"`);
      } else {
        await apiRequest('/api/v1/routes', { method: 'POST', body: payload });
        toast.success('Created route');
      }
      setDrawerOpen(false);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setSaving(false);
    }
  };

  const handleToggle = async (item: RouteItem, next: boolean) => {
    try {
      await apiRequest(`/api/v1/routes/${encodeURIComponent(item.id)}/enabled`, {
        method: 'PATCH',
        ifMatch: item.version,
        body: { enabled: next },
      });
      toast.success(`Route "${item.id}" ${next ? 'enabled' : 'disabled'}`);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  const handleDelete = async () => {
    if (!deleteTarget) return;
    try {
      await apiRequest(`/api/v1/routes/${encodeURIComponent(deleteTarget.id)}`, { method: 'DELETE' });
      toast.success(`Deleted route "${deleteTarget.id}"`);
      setDeleteTarget(null);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  const addListener = (id: string) => {
    if (!id) return;
    setForm((prev) => (prev.listener_ids.includes(id) ? prev : { ...prev, listener_ids: [...prev.listener_ids, id] }));
  };

  const removeListener = (id: string) => {
    setForm((prev) => ({ ...prev, listener_ids: prev.listener_ids.filter((x) => x !== id) }));
  };

  const addOrderedPlugin = (field: 'ingress' | 'egress', id: string) => {
    if (!id) return;
    setForm((prev) => (prev[field].includes(id) ? prev : { ...prev, [field]: [...prev[field], id] }));
  };

  const moveOrdered = (field: 'ingress' | 'egress', idx: number, delta: -1 | 1) => {
    setForm((prev) => {
      const arr = [...prev[field]];
      const target = idx + delta;
      if (target < 0 || target >= arr.length) return prev;
      [arr[idx], arr[target]] = [arr[target], arr[idx]];
      return { ...prev, [field]: arr };
    });
  };

  const removeOrdered = (field: 'ingress' | 'egress', id: string) => {
    setForm((prev) => ({ ...prev, [field]: prev[field].filter((x) => x !== id) }));
  };

  const ingressPlugins = plugins.filter((p) => p.phase === 'ingress');
  const egressPlugins = plugins.filter((p) => p.phase === 'egress');

  return (
    <div className="space-y-5">
      <PageHeader
        title="Routes"
        description="L7 HTTP/HTTPS routing rules binding listeners, upstreams, and ordered ingress/egress plugin chains."
        actions={
          <Button variant="primary" onClick={openCreate}>
            <Plus className="h-4 w-4" /> Create Route
          </Button>
        }
      />

      {/* Filter bar */}
      <div className="flex flex-wrap items-center gap-2.5">
        <div className="relative w-64">
          <Search className="pointer-events-none absolute left-3 top-2.5 h-3.5 w-3.5 text-slate-400" />
          <Input
            value={hostFilter}
            onChange={(e) => {
              setOffset(0);
              setHostFilter(e.target.value);
            }}
            placeholder="Filter exact host (e.g. api.example.com)"
            className="pl-8"
          />
        </div>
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
          <div className="p-10 text-center text-xs text-slate-400">Loading routes…</div>
        ) : items.length === 0 ? (
          <EmptyState
            icon={<Waypoints className="h-5 w-5" />}
            title="No routes configured"
            description="Create an L7 route to match host + path and attach listeners, upstreams, and plugins."
            action={
              <Button variant="primary" size="sm" onClick={openCreate}>
                <Plus className="h-3.5 w-3.5" /> Create Route
              </Button>
            }
          />
        ) : (
          <>
            <div className="overflow-x-auto">
              <table className="w-full text-left text-[13px]">
                <thead className="border-b border-slate-200 bg-slate-50/70 text-[11px] font-semibold uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                  <tr>
                    <th className="px-5 py-3">Route</th>
                    <th className="px-4 py-3">Host & Path</th>
                    <th className="px-4 py-3">Upstream</th>
                    <th className="px-4 py-3">Plugins</th>
                    <th className="px-4 py-3">Priority</th>
                    <th className="px-4 py-3">Enabled</th>
                    <th className="px-5 py-3 text-right">Actions</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-[#24282E]">
                  {items.map((rt) => (
                    <tr key={rt.id} className="hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60">
                      <td className="px-5 py-3">
                        <div className="font-medium text-slate-900 dark:text-[#F0F2F5]">{rt.name || rt.id}</div>
                        <div className="text-[11px] text-slate-400 mono">
                          {rt.id} · v{rt.version}
                        </div>
                      </td>
                      <td className="px-4 py-3">
                        <div className="mono text-xs text-slate-800 dark:text-[#F0F2F5]">
                          <span className="font-semibold text-[#3871DC] dark:text-[#6E9FFF]">{rt.host}</span>
                          <span>{rt.path}</span>
                        </div>
                        <div className="mt-1 flex flex-wrap gap-1">
                          {(rt.listener_ids ?? []).map((lid) => (
                            <Badge key={lid} tone="cyan" className="mono text-[10px]">
                              {lid}
                            </Badge>
                          ))}
                          {rt.websocket && <Badge tone="violet">WS</Badge>}
                          {rt.strip_path && <Badge tone="neutral">strip</Badge>}
                        </div>
                      </td>
                      <td className="px-4 py-3 mono text-xs">
                        {rt.upstream_id ? (
                          <Badge tone="neutral">{rt.upstream_id}</Badge>
                        ) : (
                          <span className="text-slate-400">—</span>
                        )}
                      </td>
                      <td className="px-4 py-3">
                        <div className="flex flex-wrap gap-1">
                          {(rt.ingress ?? []).map((pid) => (
                            <Badge key={`in-${pid}`} tone="indigo" className="mono text-[10px]">
                              in:{pid}
                            </Badge>
                          ))}
                          {(rt.egress ?? []).map((pid) => (
                            <Badge key={`eg-${pid}`} tone="emerald" className="mono text-[10px]">
                              eg:{pid}
                            </Badge>
                          ))}
                          {rt.ingress.length === 0 && rt.egress.length === 0 && (
                            <span className="text-xs text-slate-400">None</span>
                          )}
                        </div>
                      </td>
                      <td className="px-4 py-3 mono text-xs tabular-nums">{rt.priority}</td>
                      <td className="px-4 py-3">
                        <Switch
                          checked={rt.enabled}
                          onChange={(next) => void handleToggle(rt, next)}
                          label={`Toggle ${rt.id}`}
                        />
                      </td>
                      <td className="px-5 py-3 text-right">
                        <div className="inline-flex items-center gap-1">
                          <Button size="sm" variant="ghost" onClick={() => openEdit(rt)}>
                            <Pencil className="h-3.5 w-3.5" />
                          </Button>
                          <Button size="sm" variant="ghost" onClick={() => setDeleteTarget(rt)}>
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
        title={editing ? `Edit Route: ${editing.id}` : 'Create Route'}
        subtitle={editing ? `version ${editing.version} · optimistic lock active` : 'L7 routing entry'}
        footer={
          <>
            <Button variant="secondary" onClick={() => setDrawerOpen(false)}>
              Cancel
            </Button>
            <Button variant="primary" onClick={handleSave} disabled={saving}>
              {saving ? 'Saving…' : editing ? 'Save Changes' : 'Create Route'}
            </Button>
          </>
        }
      >
        <form onSubmit={handleSave} className="space-y-4">
          <div className="grid grid-cols-2 gap-3.5">
            <Field label="Route ID" hint={editing ? 'Immutable' : 'Optional slug'}>
              <Input
                value={form.id}
                onChange={(e) => setForm({ ...form, id: e.target.value })}
                disabled={!!editing}
                placeholder="api-orders-v1"
                className="mono"
              />
            </Field>
            <Field label="Display Name">
              <Input
                value={form.name}
                onChange={(e) => setForm({ ...form, name: e.target.value })}
                placeholder="Orders API v1"
              />
            </Field>
          </div>

          <div className="grid grid-cols-3 gap-3.5">
            <Field label="Host" required>
              <Input
                value={form.host}
                onChange={(e) => setForm({ ...form, host: e.target.value })}
                placeholder="api.example.com or *"
                className="mono"
                required
              />
            </Field>
            <Field label="Path Prefix" required>
              <Input
                value={form.path}
                onChange={(e) => setForm({ ...form, path: e.target.value })}
                placeholder="/api/v1"
                className="mono"
                required
              />
            </Field>
            <Field label="Priority" hint="Higher wins">
              <Input
                type="number"
                value={form.priority}
                onChange={(e) => setForm({ ...form, priority: Number(e.target.value) })}
                className="mono"
              />
            </Field>
          </div>

          <Field label="L7 Listeners" hint="Leave empty to bind all HTTP/HTTPS listeners">
            <div className="space-y-2">
              <Select
                value=""
                onChange={(e) => addListener(e.target.value)}
                className="w-full mono"
              >
                <option value="">
                  {listeners.length === 0
                    ? 'No L7 listeners configured'
                    : '+ Select L7 listener…'}
                </option>
                {listeners
                  .filter((l) => !form.listener_ids.includes(l.id))
                  .map((l) => (
                    <option key={l.id} value={l.id}>
                      {l.id} ({l.protocol}://{l.bind}:{l.port})
                    </option>
                  ))}
              </Select>
              {form.listener_ids.length > 0 && (
                <div className="flex flex-wrap gap-1.5">
                  {form.listener_ids.map((lid) => {
                    const meta = listeners.find((l) => l.id === lid);
                    return (
                      <span
                        key={lid}
                        className="inline-flex items-center gap-1.5 rounded bg-[#3871DC]/15 px-2 py-1 text-xs mono text-[#6E9FFF] ring-1 ring-[#5794F2]/35"
                      >
                        {lid}
                        {meta ? ` (${meta.protocol}:${meta.port})` : ''}
                        <button
                          type="button"
                          onClick={() => removeListener(lid)}
                          className="text-[#8E95A5] hover:text-[#FF6B7B] cursor-pointer"
                        >
                          <X className="h-3 w-3" />
                        </button>
                      </span>
                    );
                  })}
                </div>
              )}
            </div>
          </Field>

          <div className="grid grid-cols-2 gap-3.5">
            <Field label="Primary Upstream">
              <Select
                value={form.upstream_id}
                onChange={(e) => setForm({ ...form, upstream_id: e.target.value })}
                className="w-full mono"
              >
                <option value="">None (plugin-terminated / echo)</option>
                {upstreams.map((u) => (
                  <option key={u.id} value={u.id}>
                    {u.id} ({u.servers.length} servers)
                  </option>
                ))}
              </Select>
            </Field>
            <Field label="Max Compress Body (bytes)" hint="0 = default">
              <Input
                type="number"
                min={0}
                value={form.max_compress_body_bytes}
                onChange={(e) => setForm({ ...form, max_compress_body_bytes: Number(e.target.value) })}
                className="mono"
              />
            </Field>
          </div>

          {/* Ordered Ingress chain */}
          <Field label="Ingress Plugin Chain" hint="Executed top-to-bottom on request">
            <div className="space-y-2">
              <Select
                value=""
                onChange={(e) => addOrderedPlugin('ingress', e.target.value)}
                className="w-full"
              >
                <option value="">+ Add ingress plugin…</option>
                {ingressPlugins
                  .filter((p) => !form.ingress.includes(p.id))
                  .map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.id} ({p.kind})
                    </option>
                  ))}
              </Select>
              {form.ingress.length > 0 && (
                <div className="space-y-1.5 rounded-lg border border-slate-200 p-2 dark:border-[#2C3235]">
                  {form.ingress.map((pid, idx) => (
                    <div
                      key={pid}
                      className="flex items-center justify-between rounded-md bg-indigo-50/70 px-2.5 py-1.5 text-xs dark:bg-indigo-950/40"
                    >
                      <span className="mono font-medium text-indigo-800 dark:text-indigo-300">
                        {idx + 1}. {pid}
                      </span>
                      <div className="flex items-center gap-1">
                        <button type="button" onClick={() => moveOrdered('ingress', idx, -1)} className="p-0.5 text-slate-500 hover:text-slate-900 dark:hover:text-white cursor-pointer">
                          <ArrowUp className="h-3.5 w-3.5" />
                        </button>
                        <button type="button" onClick={() => moveOrdered('ingress', idx, 1)} className="p-0.5 text-slate-500 hover:text-slate-900 dark:hover:text-white cursor-pointer">
                          <ArrowDown className="h-3.5 w-3.5" />
                        </button>
                        <button type="button" onClick={() => removeOrdered('ingress', pid)} className="p-0.5 text-rose-500 hover:text-rose-700 cursor-pointer">
                          <X className="h-3.5 w-3.5" />
                        </button>
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </div>
          </Field>

          {/* Ordered Egress chain */}
          <Field label="Egress Plugin Chain" hint="Executed on response headers/body">
            <div className="space-y-2">
              <Select
                value=""
                onChange={(e) => addOrderedPlugin('egress', e.target.value)}
                className="w-full"
              >
                <option value="">+ Add egress plugin…</option>
                {egressPlugins
                  .filter((p) => !form.egress.includes(p.id))
                  .map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.id} ({p.kind})
                    </option>
                  ))}
              </Select>
              {form.egress.length > 0 && (
                <div className="space-y-1.5 rounded-lg border border-slate-200 p-2 dark:border-[#2C3235]">
                  {form.egress.map((pid, idx) => (
                    <div
                      key={pid}
                      className="flex items-center justify-between rounded-md bg-emerald-50/70 px-2.5 py-1.5 text-xs dark:bg-emerald-950/40"
                    >
                      <span className="mono font-medium text-emerald-800 dark:text-emerald-300">
                        {idx + 1}. {pid}
                      </span>
                      <div className="flex items-center gap-1">
                        <button type="button" onClick={() => moveOrdered('egress', idx, -1)} className="p-0.5 text-slate-500 hover:text-slate-900 dark:hover:text-white cursor-pointer">
                          <ArrowUp className="h-3.5 w-3.5" />
                        </button>
                        <button type="button" onClick={() => moveOrdered('egress', idx, 1)} className="p-0.5 text-slate-500 hover:text-slate-900 dark:hover:text-white cursor-pointer">
                          <ArrowDown className="h-3.5 w-3.5" />
                        </button>
                        <button type="button" onClick={() => removeOrdered('egress', pid)} className="p-0.5 text-rose-500 hover:text-rose-700 cursor-pointer">
                          <X className="h-3.5 w-3.5" />
                        </button>
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </div>
          </Field>

          <div className="flex flex-wrap items-center gap-6 pt-1">
            <label className="flex items-center gap-2 text-xs font-medium text-slate-700 dark:text-[#CCCCDC] cursor-pointer">
              <Switch checked={form.strip_path} onChange={(v) => setForm({ ...form, strip_path: v })} />
              Strip path prefix
            </label>
            <label className="flex items-center gap-2 text-xs font-medium text-slate-700 dark:text-[#CCCCDC] cursor-pointer">
              <Switch checked={form.websocket} onChange={(v) => setForm({ ...form, websocket: v })} />
              WebSocket upgrade
            </label>
            <label className="flex items-center gap-2 text-xs font-medium text-slate-700 dark:text-[#CCCCDC] cursor-pointer">
              <Switch checked={form.enabled} onChange={(v) => setForm({ ...form, enabled: v })} />
              Enabled
            </label>
          </div>
        </form>
      </Drawer>

      <ConfirmDialog
        open={!!deleteTarget}
        title="Delete route?"
        message={`Route "${deleteTarget?.id}" (${deleteTarget?.host}${deleteTarget?.path}) will be removed from the next Spec v5 compile.`}
        confirmLabel="Delete Route"
        onCancel={() => setDeleteTarget(null)}
        onConfirm={() => void handleDelete()}
      />
    </div>
  );
}
