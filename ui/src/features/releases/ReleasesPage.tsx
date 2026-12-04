import { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { History, Eye, RotateCcw, RefreshCw, Sparkles } from 'lucide-react';
import { apiRequest, formatError, formatRelativeTime } from '@/api/client';
import type { ReleaseInfo } from '@/api/types';
import { Badge, Button, Card, ConfirmDialog, Drawer, EmptyState, PageHeader } from '@/components/ui';
import { JsonEditor } from '@/components/JsonEditor';

export function ReleasesPage() {
  const [items, setItems] = useState<ReleaseInfo[]>([]);
  const [loading, setLoading] = useState(true);
  const [inspectGen, setInspectGen] = useState<number | null>(null);
  const [inspectSpec, setInspectSpec] = useState('');
  const [inspectLoading, setInspectLoading] = useState(false);
  const [rollbackGen, setRollbackGen] = useState<number | null>(null);
  const [rollingBack, setRollingBack] = useState(false);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const res = await apiRequest<{ items: ReleaseInfo[] }>('/api/v1/sync/releases?limit=50');
      setItems(res.items ?? []);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const openInspect = async (gen: number) => {
    setInspectGen(gen);
    setInspectSpec('');
    setInspectLoading(true);
    try {
      const res = await apiRequest<{ release: ReleaseInfo; spec: unknown }>(`/api/v1/sync/releases/${gen}`);
      setInspectSpec(JSON.stringify(res.spec, null, 2));
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setInspectLoading(false);
    }
  };

  const handleRollback = async () => {
    if (rollbackGen === null) return;
    setRollingBack(true);
    try {
      const res = await apiRequest<{ rolled_back_to: number; active_release: ReleaseInfo }>(
        `/api/v1/sync/releases/${rollbackGen}/rollback`,
        { method: 'POST' },
      );
      toast.success(
        `Rolled back to Gen #${res.rolled_back_to} → published new Gen #${res.active_release.generation}`,
      );
      setRollbackGen(null);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setRollingBack(false);
    }
  };

  const latestGen = items[0]?.generation;

  return (
    <div className="space-y-5">
      <PageHeader
        title="Spec v5 Releases & Rollback"
        description="Immutable Spec v5 release history. Rollback atomically restores all 6 object tables and publishes a new monotonic generation."
        actions={
          <Button variant="secondary" onClick={() => void load()} disabled={loading}>
            <RefreshCw className={`h-4 w-4 ${loading ? 'animate-spin' : ''}`} /> Refresh
          </Button>
        }
      />

      <Card className="overflow-hidden">
        {loading ? (
          <div className="p-10 text-center text-xs text-slate-400">Loading releases…</div>
        ) : items.length === 0 ? (
          <EmptyState
            icon={<History className="h-5 w-5" />}
            title="No releases published yet"
            description="Any mutation to your gateway objects automatically compiles a Spec v5 release."
          />
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-left text-[13px]">
              <thead className="border-b border-slate-200 bg-slate-50/70 text-[11px] font-semibold uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                <tr>
                  <th className="px-5 py-3">Generation</th>
                  <th className="px-4 py-3">SHA-256 Digest</th>
                  <th className="px-4 py-3">Summary</th>
                  <th className="px-4 py-3">Published</th>
                  <th className="px-5 py-3 text-right">Actions</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-[#24282E]">
                {items.map((rel) => {
                  const isActive = rel.generation === latestGen;
                  return (
                    <tr key={rel.generation} className="hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60">
                      <td className="px-5 py-3">
                        <div className="flex items-center gap-2">
                          <span className="font-display text-sm font-bold text-slate-900 dark:text-white tabular-nums">
                            #{rel.generation}
                          </span>
                          {isActive && (
                            <Badge tone="teal">
                              <Sparkles className="h-3 w-3" /> Active
                            </Badge>
                          )}
                        </div>
                      </td>
                      <td className="px-4 py-3 mono text-xs text-slate-600 dark:text-[#CCCCDC]">
                        {(rel.hash ?? '').slice(0, 16)}
                      </td>
                      <td className="px-4 py-3 mono text-xs text-slate-600 dark:text-[#8E95A5]">
                        {rel.summary}
                      </td>
                      <td className="px-4 py-3 text-xs text-slate-500 dark:text-[#8E95A5]">
                        {formatRelativeTime(rel.created_at)}
                      </td>
                      <td className="px-5 py-3 text-right">
                        <div className="inline-flex items-center gap-1.5">
                          <Button size="sm" variant="secondary" onClick={() => void openInspect(rel.generation)}>
                            <Eye className="h-3.5 w-3.5" /> Inspect
                          </Button>
                          {!isActive && (
                            <Button size="sm" variant="ghost" onClick={() => setRollbackGen(rel.generation)}>
                              <RotateCcw className="h-3.5 w-3.5 text-amber-600 dark:text-amber-400" /> Rollback
                            </Button>
                          )}
                        </div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </Card>

      <Drawer
        open={inspectGen !== null}
        onClose={() => setInspectGen(null)}
        title={`Spec v5 · Generation #${inspectGen ?? ''}`}
        subtitle="Compiled payload served to aurora-control-worker"
        width="max-w-3xl"
      >
        {inspectLoading ? (
          <div className="p-8 text-center text-xs text-slate-400">Loading Spec v5 JSON…</div>
        ) : (
          <JsonEditor value={inspectSpec} onChange={() => {}} rows={26} readOnly />
        )}
      </Drawer>

      <ConfirmDialog
        open={rollbackGen !== null}
        title={`Rollback to Generation #${rollbackGen}?`}
        message="All 6 configuration tables (SSLs, Upstreams, ETPs, Listeners, Plugins, Routes) will be atomically restored to that release snapshot and published as a new monotonic generation."
        confirmLabel="Rollback Now"
        danger={false}
        busy={rollingBack}
        onCancel={() => setRollbackGen(null)}
        onConfirm={() => void handleRollback()}
      />
    </div>
  );
}
