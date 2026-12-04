import React, { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { Plus, Pencil, Trash2, Blocks, Info } from 'lucide-react';
import { apiRequest, buildQuery, formatError } from '@/api/client';
import type { ETPItem, PageResponse, PluginItem, PluginKindSpec, PluginUpsert } from '@/api/types';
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
  cn,
} from '@/components/ui';
import { JsonEditor } from '@/components/JsonEditor';

const PAGE_SIZE = 25;

const phaseTone = {
  ingress: 'indigo',
  egress: 'emerald',
  background: 'amber',
} as const;

const starterConfigs: Record<string, Record<string, unknown>> = {
  rate_limit: {
    algorithm: 'token_bucket',
    etp_id: '',
    rate_per_second: 100,
    burst_capacity: 200,
    key_strategy: 'ip',
  },
  cors: {
    allow_origins: ['*'],
    allow_methods: ['GET', 'POST', 'PUT', 'DELETE', 'OPTIONS'],
    allow_headers: ['Authorization', 'Content-Type'],
    max_age_secs: 600,
  },
  health_probe: {
    listen: '0.0.0.0:19081',
    liveness_path: '/healthz',
    readiness_path: '/readyz',
    check_interval_ms: 1000,
    timeout_ms: 500,
  },
  metrics_exporter: {
    listen: '0.0.0.0:19090',
    path: '/metrics',
  },
  ip_filter: {
    mode: 'allow',
    cidrs: ['10.0.0.0/8'],
  },
};

export function PluginsPage() {
  const [items, setItems] = useState<PluginItem[]>([]);
  const [catalog, setCatalog] = useState<PluginKindSpec[]>([]);
  const [etps, setETPs] = useState<ETPItem[]>([]);
  const [total, setTotal] = useState(0);
  const [offset, setOffset] = useState(0);
  const [phaseFilter, setPhaseFilter] = useState('');
  const [kindFilter, setKindFilter] = useState('');
  const [enabledFilter, setEnabledFilter] = useState('');
  const [loading, setLoading] = useState(true);

  const [drawerOpen, setDrawerOpen] = useState(false);
  const [editing, setEditing] = useState<PluginItem | null>(null);
  const [id, setId] = useState('');
  const [kind, setKind] = useState('rate_limit');
  const [configText, setConfigText] = useState('{}');
  const [enabled, setEnabled] = useState(true);
  const [saving, setSaving] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<PluginItem | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const q = buildQuery({
        limit: PAGE_SIZE,
        offset,
        phase: phaseFilter || undefined,
        kind: kindFilter || undefined,
        enabled: enabledFilter || undefined,
      });
      const res = await apiRequest<PageResponse<PluginItem>>(`/api/v1/plugins${q}`);
      setItems(res.items ?? []);
      setTotal(res.total);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setLoading(false);
    }
  }, [offset, phaseFilter, kindFilter, enabledFilter]);

  useEffect(() => {
    apiRequest<{ items: PluginKindSpec[] }>('/api/v1/plugins/catalog')
      .then((res) => setCatalog(res.items ?? []))
      .catch(() => {});
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const loadETPs = () => {
    apiRequest<PageResponse<ETPItem>>('/api/v1/etps?limit=500')
      .then((res) => setETPs(res.items ?? []))
      .catch(() => {});
  };

  const openCreate = () => {
    setEditing(null);
    setId('');
    const defaultKind = catalog[0]?.kind ?? 'rate_limit';
    setKind(defaultKind);
    setConfigText(JSON.stringify(starterConfigs[defaultKind] ?? {}, null, 2));
    setEnabled(true);
    setDrawerOpen(true);
    loadETPs();
  };

  const openEdit = (item: PluginItem) => {
    setEditing(item);
    setId(item.id);
    setKind(item.kind);
    setConfigText(JSON.stringify(item.config ?? {}, null, 2));
    setEnabled(item.enabled);
    setDrawerOpen(true);
    loadETPs();
  };

  const handleKindChange = (nextKind: string) => {
    setKind(nextKind);
    if (!editing) {
      setConfigText(JSON.stringify(starterConfigs[nextKind] ?? {}, null, 2));
    }
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    let parsedCfg: Record<string, unknown>;
    try {
      parsedCfg = JSON.parse(configText.trim() || '{}') as Record<string, unknown>;
    } catch (err) {
      toast.error(`Invalid JSON config: ${err instanceof Error ? err.message : String(err)}`);
      return;
    }

    setSaving(true);
    const payload: PluginUpsert = { kind, config: parsedCfg, enabled };
    try {
      if (editing) {
        await apiRequest(`/api/v1/plugins/${encodeURIComponent(editing.id)}`, {
          method: 'PUT',
          ifMatch: editing.version,
          body: payload,
        });
        toast.success(`Updated plugin "${editing.id}"`);
      } else if (id.trim()) {
        await apiRequest(`/api/v1/plugins/${encodeURIComponent(id.trim())}`, {
          method: 'PUT',
          body: payload,
        });
        toast.success(`Created plugin "${id.trim()}"`);
      } else {
        await apiRequest('/api/v1/plugins', { method: 'POST', body: payload });
        toast.success('Created plugin');
      }
      setDrawerOpen(false);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setSaving(false);
    }
  };

  const handleToggle = async (item: PluginItem, next: boolean) => {
    try {
      await apiRequest(`/api/v1/plugins/${encodeURIComponent(item.id)}/enabled`, {
        method: 'PATCH',
        ifMatch: item.version,
        body: { enabled: next },
      });
      toast.success(`Plugin "${item.id}" ${next ? 'enabled' : 'disabled'}`);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  const handleDelete = async () => {
    if (!deleteTarget) return;
    try {
      await apiRequest(`/api/v1/plugins/${encodeURIComponent(deleteTarget.id)}`, { method: 'DELETE' });
      toast.success(`Deleted plugin "${deleteTarget.id}"`);
      setDeleteTarget(null);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  const activeSpec = catalog.find((c) => c.kind === kind);
  const compatibleETPs = activeSpec?.allowed_etp_kinds?.length
    ? etps.filter((e) => activeSpec.allowed_etp_kinds?.includes(e.kind))
    : [];

  return (
    <div className="space-y-5">
      <PageHeader
        title="Plugins"
        description={`32 strictly schema-validated plugins across Ingress, Egress, and Background phases.`}
        actions={
          <Button variant="primary" onClick={openCreate}>
            <Plus className="h-4 w-4" /> Create Plugin
          </Button>
        }
      />

      {/* Phase tabs & filters */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="inline-flex rounded-lg border border-slate-200 bg-white p-1 dark:border-[#2C3235] dark:bg-[#181B1F]">
          {[
            { value: '', label: 'All Phases' },
            { value: 'ingress', label: 'Ingress' },
            { value: 'egress', label: 'Egress' },
            { value: 'background', label: 'Background' },
          ].map((tab) => (
            <button
              key={tab.value}
              type="button"
              onClick={() => {
                setOffset(0);
                setPhaseFilter(tab.value);
              }}
              className={cn(
                'rounded-md px-3 py-1 text-xs font-medium transition-colors cursor-pointer',
                phaseFilter === tab.value
                  ? 'bg-[#3871DC] text-white dark:bg-[#3871DC] dark:text-white'
                  : 'text-slate-600 hover:text-slate-900 dark:text-[#8E95A5] dark:hover:text-slate-100',
              )}
            >
              {tab.label}
            </button>
          ))}
        </div>

        <div className="flex items-center gap-2">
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
                {c.kind} ({c.phase})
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
      </div>

      <Card className="overflow-hidden">
        {loading ? (
          <div className="p-10 text-center text-xs text-slate-400">Loading plugins…</div>
        ) : items.length === 0 ? (
          <EmptyState
            icon={<Blocks className="h-5 w-5" />}
            title="No plugins configured"
            description="Create reusable ingress, egress, or background plugin instances and attach them to routes."
            action={
              <Button variant="primary" size="sm" onClick={openCreate}>
                <Plus className="h-3.5 w-3.5" /> Create Plugin
              </Button>
            }
          />
        ) : (
          <>
            <div className="overflow-x-auto">
              <table className="w-full text-left text-[13px]">
                <thead className="border-b border-slate-200 bg-slate-50/70 text-[11px] font-semibold uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                  <tr>
                    <th className="px-5 py-3">Plugin ID</th>
                    <th className="px-4 py-3">Kind</th>
                    <th className="px-4 py-3">Phase</th>
                    <th className="px-4 py-3">Bound ETPs</th>
                    <th className="px-4 py-3">Enabled</th>
                    <th className="px-5 py-3 text-right">Actions</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-[#24282E]">
                  {items.map((p) => (
                    <tr key={p.id} className="hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60">
                      <td className="px-5 py-3">
                        <div className="mono font-medium text-slate-900 dark:text-[#F0F2F5]">{p.id}</div>
                        <div className="text-[11px] text-slate-400 mono">v{p.version}</div>
                      </td>
                      <td className="px-4 py-3 mono text-xs font-medium text-slate-700 dark:text-[#CCCCDC]">
                        {p.kind}
                      </td>
                      <td className="px-4 py-3">
                        <Badge tone={phaseTone[p.phase]}>{p.phase}</Badge>
                      </td>
                      <td className="px-4 py-3">
                        {(p.etp_ids?.length ?? 0) > 0 ? (
                          <div className="flex flex-wrap gap-1">
                            {p.etp_ids?.map((eid) => (
                              <Badge key={eid} tone="teal" className="mono text-[10px]">
                                {eid}
                              </Badge>
                            ))}
                          </div>
                        ) : (
                          <span className="text-xs text-slate-400">—</span>
                        )}
                      </td>
                      <td className="px-4 py-3">
                        <Switch checked={p.enabled} onChange={(next) => void handleToggle(p, next)} />
                      </td>
                      <td className="px-5 py-3 text-right">
                        <div className="inline-flex items-center gap-1">
                          <Button size="sm" variant="ghost" onClick={() => openEdit(p)}>
                            <Pencil className="h-3.5 w-3.5" />
                          </Button>
                          <Button size="sm" variant="ghost" onClick={() => setDeleteTarget(p)}>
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
        title={editing ? `Edit Plugin: ${editing.id}` : 'Create Plugin'}
        subtitle={editing ? `version ${editing.version} · ${editing.phase}` : 'Validated against Rust dataplane schema'}
        width="max-w-3xl"
        footer={
          <>
            <Button variant="secondary" onClick={() => setDrawerOpen(false)}>
              Cancel
            </Button>
            <Button variant="primary" onClick={handleSave} disabled={saving}>
              {saving ? 'Saving…' : editing ? 'Save Changes' : 'Create Plugin'}
            </Button>
          </>
        }
      >
        <form onSubmit={handleSave} className="space-y-4">
          <div className="grid grid-cols-2 gap-3.5">
            <Field label="Plugin ID" hint={editing ? 'Immutable' : 'Optional slug'}>
              <Input
                value={id}
                onChange={(e) => setId(e.target.value)}
                disabled={!!editing}
                placeholder="rl-public-api"
                className="mono"
              />
            </Field>
            <Field label="Plugin Kind" required>
              <Select value={kind} onChange={(e) => handleKindChange(e.target.value)} className="w-full mono">
                {(['ingress', 'egress', 'background'] as const).map((phase) => (
                  <optgroup key={phase} label={phase.toUpperCase()}>
                    {catalog
                      .filter((c) => c.phase === phase)
                      .map((c) => (
                        <option key={c.kind} value={c.kind}>
                          {c.kind}
                        </option>
                      ))}
                  </optgroup>
                ))}
              </Select>
            </Field>
          </div>

          {activeSpec && (
            <div className="flex items-start gap-2.5 rounded-xl border border-slate-200 bg-slate-50/80 p-3.5 text-xs dark:border-[#2C3235] dark:bg-[#141619]">
              <Info className="mt-0.5 h-4 w-4 shrink-0 text-[#FF780A] dark:text-[#FF9830]" />
              <div className="space-y-1">
                <div className="flex flex-wrap items-center gap-2">
                  <Badge tone={phaseTone[activeSpec.phase]}>{activeSpec.phase}</Badge>
                  <span className="text-slate-500 dark:text-[#8E95A5]">
                    ETP binding: <strong className="mono text-slate-700 dark:text-[#F0F2F5]">{activeSpec.etp_mode}</strong>
                  </span>
                </div>
                {activeSpec.allowed_etp_kinds && activeSpec.allowed_etp_kinds.length > 0 && (
                  <div className="text-[11px] text-slate-500 dark:text-[#8E95A5]">
                    Allowed ETP kinds:{' '}
                    <span className="mono text-slate-700 dark:text-[#CCCCDC]">
                      {activeSpec.allowed_etp_kinds.join(', ')}
                    </span>
                  </div>
                )}
                {compatibleETPs.length > 0 && (
                  <div className="pt-0.5 text-[11px] text-slate-500 dark:text-[#8E95A5]">
                    Available ETP IDs:{' '}
                    {compatibleETPs.map((e) => (
                      <code
                        key={e.id}
                        className="mr-1.5 rounded bg-orange-50 px-1.5 py-0.5 text-orange-700 dark:bg-[#FF780A]/15 dark:text-[#FF9830]"
                      >
                        {e.id} ({e.kind})
                      </code>
                    ))}
                  </div>
                )}
              </div>
            </div>
          )}

          <Field label="Configuration JSON" hint="Strict field & type validation enforced by Control Plane" required>
            <JsonEditor value={configText} onChange={setConfigText} rows={16} />
          </Field>

          <label className="flex items-center gap-2 text-xs font-medium cursor-pointer">
            <Switch checked={enabled} onChange={setEnabled} />
            Enabled
          </label>
        </form>
      </Drawer>

      <ConfirmDialog
        open={!!deleteTarget}
        title="Delete plugin?"
        message={`Plugin "${deleteTarget?.id}" (${deleteTarget?.kind}) cannot be deleted while attached to any route.`}
        confirmLabel="Delete Plugin"
        onCancel={() => setDeleteTarget(null)}
        onConfirm={() => void handleDelete()}
      />
    </div>
  );
}
