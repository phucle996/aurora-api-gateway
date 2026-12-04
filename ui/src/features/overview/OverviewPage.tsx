import { useCallback, useEffect, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { toast } from 'sonner';
import {
  Waypoints,
  Radio,
  Server,
  Blocks,
  Cable,
  ShieldCheck,
  CheckCircle2,
  XCircle,
  Activity,
  RefreshCw,
  ArrowUpRight,
  ShieldAlert,
} from 'lucide-react';
import { apiRequest, formatError, formatRelativeTime } from '@/api/client';
import type { PageResponse, SyncStatus } from '@/api/types';
import { Badge, Button, Card, PageHeader } from '@/components/ui';

interface Counts {
  routes: number;
  listeners: number;
  upstreams: number;
  plugins: number;
  etps: number;
  ssls: number;
}

export function OverviewPage() {
  const navigate = useNavigate();
  const [status, setStatus] = useState<SyncStatus | null>(null);
  const [counts, setCounts] = useState<Counts>({
    routes: 0,
    listeners: 0,
    upstreams: 0,
    plugins: 0,
    etps: 0,
    ssls: 0,
  });
  const [loading, setLoading] = useState(true);
  const [validating, setValidating] = useState(false);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const [st, r, l, u, p, e, s] = await Promise.all([
        apiRequest<SyncStatus>('/api/v1/sync/status'),
        apiRequest<PageResponse<unknown>>('/api/v1/routes?limit=1'),
        apiRequest<PageResponse<unknown>>('/api/v1/listeners?limit=1'),
        apiRequest<PageResponse<unknown>>('/api/v1/upstreams?limit=1'),
        apiRequest<PageResponse<unknown>>('/api/v1/plugins?limit=1'),
        apiRequest<PageResponse<unknown>>('/api/v1/etps?limit=1'),
        apiRequest<PageResponse<unknown>>('/api/v1/ssls?limit=1'),
      ]);
      setStatus(st);
      setCounts({
        routes: r.total,
        listeners: l.total,
        upstreams: u.total,
        plugins: p.total,
        etps: e.total,
        ssls: s.total,
      });
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const runValidate = async () => {
    setValidating(true);
    try {
      const res = await apiRequest<{ valid: boolean; content_digest: string }>('/api/v1/sync/validate', {
        method: 'POST',
      });
      toast.success(`Spec v5 dry-run valid (digest ${res.content_digest.slice(0, 12)})`);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setValidating(false);
    }
  };

  const tiles = [
    { label: 'Routes', count: counts.routes, to: '/routes', icon: Waypoints, color: 'text-[#5794F2]' },
    { label: 'Listeners', count: counts.listeners, to: '/listeners', icon: Radio, color: 'text-[#FF9830]' },
    { label: 'Upstreams', count: counts.upstreams, to: '/upstreams', icon: Server, color: 'text-[#73BF69]' },
    { label: 'Plugins', count: counts.plugins, to: '/plugins', icon: Blocks, color: 'text-[#CA95E5]' },
    { label: 'ETPs', count: counts.etps, to: '/etps', icon: Cable, color: 'text-[#FADE2A]' },
    { label: 'SSL Certs', count: counts.ssls, to: '/ssls', icon: ShieldCheck, color: 'text-[#5794F2]' },
  ];

  const rel = status?.active_release;
  const reports = status?.recent_reports ?? [];

  return (
    <div className="space-y-5">
      <PageHeader
        title="Control Plane Overview"
        description="Active Spec v5 release telemetry and stateless dataplane apply reports."
        actions={
          <>
            <Button variant="secondary" onClick={runValidate} disabled={validating}>
              <CheckCircle2 className="h-3.5 w-3.5 text-[#73BF69]" />
              {validating ? 'Validating…' : 'Dry-Run Validate'}
            </Button>
            <Button variant="secondary" onClick={() => void load()} disabled={loading}>
              <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} />
              Refresh
            </Button>
          </>
        }
      />

      {/* Grafana-style Active Spec Panel */}
      <Card className="overflow-hidden">
        <div className="flex items-center justify-between border-b border-[#DCE1E7] bg-[#F4F5F5] px-4 py-2 text-xs font-medium dark:border-[#2C3235] dark:bg-[#141619]">
          <div className="flex items-center gap-2 text-[#24292E] dark:text-[#CCCCDC]">
            <Activity className="h-3.5 w-3.5 text-[#73BF69]" />
            <span>Active Spec v5 Release</span>
          </div>
          {rel && (
            <span className="text-[11px] text-slate-500 dark:text-[#8E95A5]">
              Published {formatRelativeTime(rel.created_at)}
            </span>
          )}
        </div>
        <div className="flex flex-wrap items-center justify-between gap-4 px-5 py-4">
          <div className="space-y-1.5">
            <div className="flex flex-wrap items-baseline gap-3">
              <span className="text-[28px] font-semibold tracking-tight text-[#24292E] dark:text-[#F0F2F5] tabular-nums">
                Generation #{rel?.generation ?? 0}
              </span>
              {rel && (
                <code className="rounded border border-[#DCE1E7] bg-[#F4F5F5] px-2 py-0.5 text-xs text-[#24292E] dark:border-[#2C3235] dark:bg-[#111217] dark:text-[#FF9830]">
                  sha256:{(rel.hash ?? '').slice(0, 16)}
                </code>
              )}
            </div>
            <p className="text-xs text-slate-500 dark:text-[#8E95A5] mono">
              {rel?.summary || 'No release compiled yet'}
            </p>
          </div>
          <div className="flex items-center gap-2">
            <Button variant="secondary" size="sm" onClick={() => navigate('/releases')}>
              Release History <ArrowUpRight className="h-3.5 w-3.5" />
            </Button>
            <Button variant="primary" size="sm" onClick={() => navigate('/config')}>
              Declarative Apply
            </Button>
          </div>
        </div>
      </Card>

      {/* Grafana Stat Panel Grid */}
      <div className="grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-6">
        {tiles.map((t) => {
          const Icon = t.icon;
          return (
            <button
              key={t.label}
              type="button"
              onClick={() => navigate(t.to)}
              className="group flex flex-col justify-between rounded-md border border-[#DCE1E7] bg-white p-3.5 text-left transition-colors hover:border-[#3871DC] cursor-pointer dark:border-[#2C3235] dark:bg-[#181B1F] dark:hover:border-[#5794F2]"
            >
              <div className="flex items-center justify-between">
                <span className="text-xs font-medium text-slate-500 dark:text-[#8E95A5]">{t.label}</span>
                <Icon className={`h-4 w-4 ${t.color}`} />
              </div>
              <div className="mt-3 flex items-baseline justify-between">
                <span className="text-[26px] font-semibold leading-none text-[#24292E] dark:text-[#F0F2F5] tabular-nums">
                  {t.count}
                </span>
                <ArrowUpRight className="h-3.5 w-3.5 text-slate-300 group-hover:text-[#5794F2] dark:text-[#343942]" />
              </div>
            </button>
          );
        })}
      </div>

      {/* Dataplane Sync Reports Panel */}
      <Card className="overflow-hidden">
        <div className="flex items-center justify-between border-b border-[#DCE1E7] bg-[#F4F5F5] px-4 py-2.5 dark:border-[#2C3235] dark:bg-[#141619]">
          <div>
            <h2 className="text-xs font-semibold text-[#24292E] dark:text-[#F0F2F5]">
              Recent Dataplane Sync Reports
            </h2>
          </div>
          <Badge tone="neutral" className="mono">
            {reports.length} events
          </Badge>
        </div>

        {reports.length === 0 ? (
          <div className="flex flex-col items-center justify-center px-6 py-10 text-center">
            <ShieldAlert className="h-5 w-5 text-[#8E95A5]" />
            <p className="mt-2 text-xs text-slate-500 dark:text-[#8E95A5]">
              No dataplane reports recorded yet. Point <code className="mono">aurora-control-worker</code> to{' '}
              <code className="mono">/api/v1/sync/spec</code>.
            </p>
          </div>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-left text-[13px]">
              <thead className="border-b border-[#DCE1E7] bg-slate-50 text-[11px] font-medium uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                <tr>
                  <th className="px-4 py-2">Status</th>
                  <th className="px-4 py-2">Release</th>
                  <th className="px-4 py-2">Spec Hash</th>
                  <th className="px-4 py-2">Message</th>
                  <th className="px-4 py-2 text-right">Reported</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-[#24282E]">
                {reports.map((rep) => (
                  <tr key={rep.id} className="hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60">
                    <td className="px-4 py-2">
                      {rep.status === 'applied' ? (
                        <Badge tone="emerald">
                          <CheckCircle2 className="h-3 w-3" /> applied
                        </Badge>
                      ) : (
                        <Badge tone="rose">
                          <XCircle className="h-3 w-3" /> {rep.status}
                        </Badge>
                      )}
                    </td>
                    <td className="px-4 py-2 mono text-xs">#{rep.release_id}</td>
                    <td className="px-4 py-2 mono text-xs text-slate-600 dark:text-[#CCCCDC]">
                      {rep.hash.slice(0, 14)}
                    </td>
                    <td className="px-4 py-2 text-xs text-slate-600 dark:text-[#8E95A5] max-w-md truncate">
                      {rep.message || '—'}
                    </td>
                    <td className="px-4 py-2 text-right text-xs text-slate-500 dark:text-[#8E95A5] whitespace-nowrap">
                      {formatRelativeTime(rep.reported_at)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Card>
    </div>
  );
}
