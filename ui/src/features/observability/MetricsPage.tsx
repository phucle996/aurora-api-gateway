import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router-dom';
import { Activity, BarChart3, Play, PlugZap, Terminal } from 'lucide-react';
import { toast } from 'sonner';
import { apiRequest, formatError } from '@/api/client';
import type { MetricsQueryResponse, MetricsSeries, ObsConnection } from '@/api/types';
import { useAuth } from '@/features/auth/AuthContext';
import { Badge, Button, Card, EmptyState, Input, PageHeader, Select } from '@/components/ui';
import {
  TIME_RANGE_SECONDS,
  TimeRangeToolbar,
  TimeSeriesChart,
  formatNum,
  type TimeRangeKey,
} from './charts';

interface DashboardData {
  rpsByStatus: MetricsSeries[];
  latencyQuantiles: MetricsSeries[];
  gwVsUpstream: MetricsSeries[];
  bandwidth: MetricsSeries[];
  inFlight: number | null;
  activeGen: number | null;
  errorRatePct: number | null;
  totalRps: number | null;
  p95Ms: number | null;
}

const RATE_INTERVAL: Record<TimeRangeKey, string> = {
  '15m': '15s',
  '1h': '30s',
  '6h': '2m',
  '24h': '5m',
  '7d': '15m',
};

const PROMQL_PRESETS: Array<{ label: string; query: string; unit?: string }> = [
  { label: 'RPS by Status', query: 'sum by (code) (irate(aurora_http_requests_total[30s]))', unit: 'rps' },
  { label: 'RPS by Source', query: 'sum by (source) (irate(aurora_http_requests_total[30s]))', unit: 'rps' },
  {
    label: 'P95 Request Latency (ms)',
    query: 'histogram_quantile(0.95, sum by (le) (rate(aurora_request_duration_nanoseconds_bucket[5m]))) / 1e6',
    unit: 'ms',
  },
  {
    label: 'P99 Gateway Overhead (ms)',
    query: 'histogram_quantile(0.99, sum by (le) (rate(aurora_gateway_duration_nanoseconds_bucket[5m]))) / 1e6',
    unit: 'ms',
  },
  { label: 'Requests In-Flight', query: 'aurora_requests_in_flight' },
  { label: 'Cache Hits / s', query: 'rate(aurora_cache_hits_total[1m])' },
  { label: 'Bandwidth Out (B/s)', query: 'rate(aurora_bytes_out_total[1m])', unit: 'bytes' },
  { label: 'Ingress Rejected / s', query: 'rate(aurora_ingress_rejected_total[1m])' },
  { label: 'Active Generation', query: 'aurora_active_generation' },
  { label: 'Targets Up', query: 'up' },
];

export function MetricsPage() {
  const { can } = useAuth();
  const [connections, setConnections] = useState<ObsConnection[]>([]);
  const [connId, setConnId] = useState('');
  const [connLoading, setConnLoading] = useState(true);

  const [mode, setMode] = useState<'dashboard' | 'explore'>('dashboard');
  const [range, setRange] = useState<TimeRangeKey>('1h');
  const [autoRefreshSec, setAutoRefreshSec] = useState(0);
  const [loading, setLoading] = useState(false);

  // Built-in Aurora Dashboard state
  const [dash, setDash] = useState<DashboardData | null>(null);
  const [dashError, setDashError] = useState<string | null>(null);

  // PromQL Explore state
  const [query, setQuery] = useState('sum by (code) (irate(aurora_http_requests_total[30s]))');
  const [exploreUnit, setExploreUnit] = useState<string | undefined>('rps');
  const [exploreRes, setExploreRes] = useState<MetricsQueryResponse | null>(null);
  const [metricNames, setMetricNames] = useState<string[]>([]);

  useEffect(() => {
    setConnLoading(true);
    apiRequest<{ items: ObsConnection[] }>('/api/v1/obs/connections?signal=metrics')
      .then((res) => {
        const enabled = (res.items ?? []).filter((c) => c.enabled);
        setConnections(enabled);
        const def = enabled.find((c) => c.is_default) ?? enabled[0];
        if (def) setConnId(def.id);
      })
      .catch((err) => toast.error(formatError(err)))
      .finally(() => setConnLoading(false));
  }, []);

  useEffect(() => {
    if (!connId) return;
    apiRequest<{ names: string[] }>(`/api/v1/obs/metrics/names?connection_id=${encodeURIComponent(connId)}`)
      .then((res) => setMetricNames(res.names ?? []))
      .catch(() => setMetricNames([]));
  }, [connId]);

  const runProm = useCallback(
    async (promql: string, start: number, end: number, instant = false) => {
      return apiRequest<MetricsQueryResponse>('/api/v1/obs/metrics/query', {
        method: 'POST',
        body: {
          connection_id: connId || undefined,
          query: promql,
          start,
          end,
          instant,
        },
      });
    },
    [connId],
  );

  const loadDashboard = useCallback(async () => {
    if (!connId) return;
    setLoading(true);
    setDashError(null);
    const end = Math.floor(Date.now() / 1000);
    const start = end - TIME_RANGE_SECONDS[range];
    const ri = RATE_INTERVAL[range];
    const rpsQuery =
      range === '15m' || range === '1h'
        ? 'sum by (code) (irate(aurora_http_requests_total[30s]))'
        : `sum by (code) (rate(aurora_http_requests_total[${ri}]))`;
    try {
      const [rps, p50, p95, p99, gwP95, upP95, bwIn, bwOut, inFlight, activeGen] = await Promise.allSettled([
        runProm(rpsQuery, start, end),
        runProm(`histogram_quantile(0.50, sum by (le) (rate(aurora_request_duration_nanoseconds_bucket[${ri}]))) / 1e6`, start, end),
        runProm(`histogram_quantile(0.95, sum by (le) (rate(aurora_request_duration_nanoseconds_bucket[${ri}]))) / 1e6`, start, end),
        runProm(`histogram_quantile(0.99, sum by (le) (rate(aurora_request_duration_nanoseconds_bucket[${ri}]))) / 1e6`, start, end),
        runProm(`histogram_quantile(0.95, sum by (le) (rate(aurora_gateway_duration_nanoseconds_bucket[${ri}]))) / 1e6`, start, end),
        runProm(`histogram_quantile(0.95, sum by (le) (rate(aurora_upstream_duration_nanoseconds_bucket[${ri}]))) / 1e6`, start, end),
        runProm(`rate(aurora_bytes_in_total[${ri}])`, start, end),
        runProm(`rate(aurora_bytes_out_total[${ri}])`, start, end),
        runProm('sum(aurora_requests_in_flight)', start, end, true),
        runProm('max(aurora_active_generation)', start, end, true),
      ]);

      const firstRejected = [rps, p95, bwOut].find((r) => r.status === 'rejected');
      if (firstRejected && firstRejected.status === 'rejected') {
        setDashError(formatError(firstRejected.reason));
      }

      const relabel = (res: PromiseSettledResult<MetricsQueryResponse>, label: string): MetricsSeries[] => {
        if (res.status !== 'fulfilled') return [];
        return (res.value.series ?? []).map((s) => ({ ...s, label }));
      };

      const rpsSeries = rps.status === 'fulfilled' ? rps.value.series ?? [] : [];
      const p50Series = relabel(p50, 'p50');
      const p95Series = relabel(p95, 'p95');
      const p99Series = relabel(p99, 'p99');
      const gwSeries = relabel(gwP95, 'gateway p95');
      const upSeries = relabel(upP95, 'upstream p95');
      const bwSeries = [...relabel(bwIn, 'bytes_in/s'), ...relabel(bwOut, 'bytes_out/s')];

      let totalRps = 0;
      let err5xx = 0;
      for (const s of rpsSeries) {
        totalRps += s.last;
        if ((s.metric.code ?? '').startsWith('5')) err5xx += s.last;
      }

      setDash({
        rpsByStatus: rpsSeries,
        latencyQuantiles: [...p50Series, ...p95Series, ...p99Series],
        gwVsUpstream: [...gwSeries, ...upSeries],
        bandwidth: bwSeries,
        inFlight: inFlight.status === 'fulfilled' ? (inFlight.value.series?.[0]?.last ?? null) : null,
        activeGen: activeGen.status === 'fulfilled' ? (activeGen.value.series?.[0]?.last ?? null) : null,
        totalRps: rpsSeries.length > 0 ? totalRps : null,
        errorRatePct: totalRps > 0 ? (err5xx / totalRps) * 100 : rpsSeries.length > 0 ? 0 : null,
        p95Ms: p95Series[0]?.last ?? null,
      });
    } finally {
      setLoading(false);
    }
  }, [connId, range, runProm]);

  const loadExplore = useCallback(
    async (overrideQuery?: string) => {
      const q = (overrideQuery ?? query).trim();
      if (!connId || !q) return;
      setLoading(true);
      const end = Math.floor(Date.now() / 1000);
      const start = end - TIME_RANGE_SECONDS[range];
      try {
        const res = await runProm(q, start, end, false);
        setExploreRes(res);
      } catch (err) {
        toast.error(formatError(err));
      } finally {
        setLoading(false);
      }
    },
    [connId, query, range, runProm],
  );

  const refresh = useCallback(() => {
    if (mode === 'dashboard') void loadDashboard();
    else void loadExplore();
  }, [mode, loadDashboard, loadExplore]);

  useEffect(() => {
    if (!connId) return;
    refresh();
  }, [connId, range, mode]);

  useEffect(() => {
    if (!autoRefreshSec || !connId) return;
    const t = window.setInterval(refresh, autoRefreshSec * 1000);
    return () => window.clearInterval(t);
  }, [autoRefreshSec, connId, refresh]);

  const selectedConn = useMemo(() => connections.find((c) => c.id === connId), [connections, connId]);

  if (!connLoading && connections.length === 0) {
    return (
      <div className="space-y-5">
        <PageHeader
          title="Metrics"
          description="Built-in Aurora Gateway operational dashboards and PromQL explorer — no external Grafana required."
        />
        <Card>
          <EmptyState
            icon={<BarChart3 className="h-5 w-5" />}
            title="No Metrics datasource connected"
            description="Connect a Prometheus or VictoriaMetrics server scraping Aurora's metrics_exporter to unlock live gateway dashboards and PromQL exploration."
            action={
              can('obs:connections:read') && (
                <Link to="/observability/connections">
                  <Button variant="primary" size="sm">
                    <PlugZap className="h-3.5 w-3.5" /> Configure Metrics Connection
                  </Button>
                </Link>
              )
            }
          />
        </Card>
      </div>
    );
  }

  return (
    <div className="space-y-4">
      <PageHeader
        title="Metrics"
        description="Built-in Aurora Gateway golden signals (RPS, Latency, Errors, Bandwidth) and PromQL Explorer."
        actions={
          <div className="flex flex-wrap items-center gap-2">
            <Select
              value={connId}
              onChange={(e) => setConnId(e.target.value)}
              className="h-[30px] py-0 text-xs"
              aria-label="Metrics datasource"
            >
              {connections.map((c) => (
                <option key={c.id} value={c.id}>
                  {c.name} ({c.provider})
                </option>
              ))}
            </Select>
            <TimeRangeToolbar
              range={range}
              onRangeChange={setRange}
              autoRefreshSec={autoRefreshSec}
              onAutoRefreshChange={setAutoRefreshSec}
              onRefresh={refresh}
              loading={loading}
            />
          </div>
        }
      />

      {/* Mode switcher */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="inline-flex rounded border border-[#DCE1E7] bg-white p-0.5 dark:border-[#2C3235] dark:bg-[#141619]">
          <button
            type="button"
            onClick={() => setMode('dashboard')}
            className={`inline-flex items-center gap-1.5 rounded px-3 py-1 text-xs font-medium transition-colors cursor-pointer ${
              mode === 'dashboard'
                ? 'bg-[#3871DC] text-white'
                : 'text-slate-600 hover:text-slate-900 dark:text-[#8E95A5] dark:hover:text-[#F0F2F5]'
            }`}
          >
            <Activity className="h-3.5 w-3.5" /> Aurora Gateway Dashboard
          </button>
          <button
            type="button"
            onClick={() => setMode('explore')}
            className={`inline-flex items-center gap-1.5 rounded px-3 py-1 text-xs font-medium transition-colors cursor-pointer ${
              mode === 'explore'
                ? 'bg-[#3871DC] text-white'
                : 'text-slate-600 hover:text-slate-900 dark:text-[#8E95A5] dark:hover:text-[#F0F2F5]'
            }`}
          >
            <Terminal className="h-3.5 w-3.5" /> PromQL Explore
          </button>
        </div>
        {selectedConn && (
          <div className="flex items-center gap-2 text-[11px] text-slate-400 dark:text-[#8E95A5]">
            <Badge tone="emerald" className="mono">
              {selectedConn.provider}
            </Badge>
            <span className="mono">{selectedConn.base_url}</span>
          </div>
        )}
      </div>

      {mode === 'dashboard' ? (
        <div className="space-y-4">
          {dashError && (
            <div className="rounded border border-rose-200 bg-rose-50 px-3.5 py-2.5 text-xs text-rose-700 dark:border-[#5c232d] dark:bg-[#2a161a] dark:text-[#FF7383]">
              Upstream metrics error: {dashError}
            </div>
          )}

          {/* Golden Signal KPI Stats */}
          <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
            <Card className="p-4">
              <div className="text-[11px] font-medium uppercase tracking-wider text-slate-500 dark:text-[#8E95A5]">
                Request Rate
              </div>
              <div className="mt-1.5 text-2xl font-semibold mono text-[#73BF69] tabular-nums">
                {dash?.totalRps != null ? `${formatNum(dash.totalRps)} req/s` : '—'}
              </div>
              <div className="mt-1 text-[11px] text-slate-400 dark:text-[#6E7687] mono">
                aurora_http_requests_total
              </div>
            </Card>
            <Card className="p-4">
              <div className="text-[11px] font-medium uppercase tracking-wider text-slate-500 dark:text-[#8E95A5]">
                5xx Error Ratio
              </div>
              <div
                className={`mt-1.5 text-2xl font-semibold mono tabular-nums ${
                  (dash?.errorRatePct ?? 0) > 1 ? 'text-[#F2495C]' : 'text-[#73BF69]'
                }`}
              >
                {dash?.errorRatePct != null ? formatNum(dash.errorRatePct, '%') : '—'}
              </div>
              <div className="mt-1 text-[11px] text-slate-400 dark:text-[#6E7687] mono">code=~&quot;5..&quot;</div>
            </Card>
            <Card className="p-4">
              <div className="text-[11px] font-medium uppercase tracking-wider text-slate-500 dark:text-[#8E95A5]">
                P95 Latency
              </div>
              <div className="mt-1.5 text-2xl font-semibold mono text-[#5794F2] tabular-nums">
                {dash?.p95Ms != null ? formatNum(dash.p95Ms, 'ms') : '—'}
              </div>
              <div className="mt-1 text-[11px] text-slate-400 dark:text-[#6E7687] mono">
                aurora_request_duration_ns
              </div>
            </Card>
            <Card className="p-4">
              <div className="text-[11px] font-medium uppercase tracking-wider text-slate-500 dark:text-[#8E95A5]">
                In-Flight / Spec Gen
              </div>
              <div className="mt-1.5 flex items-baseline gap-2.5 text-2xl font-semibold mono text-[#FF9830] tabular-nums">
                <span>{dash?.inFlight != null ? formatNum(dash.inFlight) : '—'}</span>
                {dash?.activeGen != null && (
                  <span className="text-xs font-medium text-slate-400 dark:text-[#8E95A5]">
                    Gen #{Math.round(dash.activeGen)}
                  </span>
                )}
              </div>
              <div className="mt-1 text-[11px] text-slate-400 dark:text-[#6E7687] mono">
                aurora_requests_in_flight
              </div>
            </Card>
          </div>

          {/* 4 Grafana Time-Series Panels */}
          <div className="grid gap-4 lg:grid-cols-2">
            <Card className="p-4">
              <div className="mb-3 flex items-center justify-between">
                <div>
                  <h3 className="text-xs font-semibold text-[#24292E] dark:text-[#F0F2F5]">
                    HTTP Requests by Status Code (RPS)
                  </h3>
                  <p className="text-[11px] text-slate-400 dark:text-[#6E7687] mono">
                    {range === '15m' || range === '1h'
                      ? 'sum by (code) (irate(aurora_http_requests_total[30s]))'
                      : `sum by (code) (rate(aurora_http_requests_total[${RATE_INTERVAL[range]}]))`}
                  </p>
                </div>
              </div>
              <TimeSeriesChart series={dash?.rpsByStatus ?? []} height={210} unit="rps" />
            </Card>

            <Card className="p-4">
              <div className="mb-3 flex items-center justify-between">
                <div>
                  <h3 className="text-xs font-semibold text-[#24292E] dark:text-[#F0F2F5]">
                    End-to-End Request Latency (p50 / p95 / p99)
                  </h3>
                  <p className="text-[11px] text-slate-400 dark:text-[#6E7687] mono">
                    aurora_request_duration_nanoseconds_bucket
                  </p>
                </div>
              </div>
              <TimeSeriesChart series={dash?.latencyQuantiles ?? []} height={210} unit="ms" />
            </Card>

            <Card className="p-4">
              <div className="mb-3 flex items-center justify-between">
                <div>
                  <h3 className="text-xs font-semibold text-[#24292E] dark:text-[#F0F2F5]">
                    Gateway Overhead vs Upstream Latency (p95)
                  </h3>
                  <p className="text-[11px] text-slate-400 dark:text-[#6E7687] mono">
                    aurora_gateway_duration_ns vs aurora_upstream_duration_ns
                  </p>
                </div>
              </div>
              <TimeSeriesChart series={dash?.gwVsUpstream ?? []} height={210} unit="ms" />
            </Card>

            <Card className="p-4">
              <div className="mb-3 flex items-center justify-between">
                <div>
                  <h3 className="text-xs font-semibold text-[#24292E] dark:text-[#F0F2F5]">
                    Throughput Bandwidth (In / Out)
                  </h3>
                  <p className="text-[11px] text-slate-400 dark:text-[#6E7687] mono">
                    rate(aurora_bytes_in_total[1m]) &amp; rate(aurora_bytes_out_total[1m])
                  </p>
                </div>
              </div>
              <TimeSeriesChart series={dash?.bandwidth ?? []} height={210} unit="bytes" />
            </Card>
          </div>
        </div>
      ) : (
        /* PromQL Explore */
        <div className="space-y-4">
          <Card className="p-4 space-y-3">
            <form
              onSubmit={(e) => {
                e.preventDefault();
                void loadExplore();
              }}
              className="flex flex-wrap gap-2"
            >
              <Input
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                list="aurora-metric-names"
                placeholder="Enter PromQL expression (e.g. rate(aurora_http_requests_total[1m]))"
                className="flex-1 mono text-xs"
              />
              <datalist id="aurora-metric-names">
                {metricNames.slice(0, 300).map((n) => (
                  <option key={n} value={n} />
                ))}
              </datalist>
              <Button variant="primary" type="submit" disabled={loading}>
                <Play className="h-3.5 w-3.5" /> Run Query
              </Button>
            </form>

            <div className="flex flex-wrap gap-1.5">
              {PROMQL_PRESETS.map((p) => (
                <button
                  key={p.label}
                  type="button"
                  onClick={() => {
                    setQuery(p.query);
                    setExploreUnit(p.unit);
                    void loadExplore(p.query);
                  }}
                  className="rounded border border-[#DCE1E7] bg-[#F4F5F5] px-2 py-0.5 text-[11px] text-slate-600 hover:border-[#3871DC] hover:text-[#3871DC] dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5] dark:hover:border-[#5794F2] dark:hover:text-[#F0F2F5] cursor-pointer"
                >
                  {p.label}
                </button>
              ))}
            </div>
          </Card>

          <Card className="p-4">
            <div className="mb-3 flex items-center justify-between">
              <div className="text-xs font-semibold text-[#24292E] dark:text-[#F0F2F5]">
                Graph · {exploreRes ? `${exploreRes.series.length} series` : 'Ready'}
              </div>
              {exploreRes && (
                <span className="mono text-[11px] text-slate-400 dark:text-[#8E95A5]">
                  {exploreRes.result_type} · {exploreRes.elapsed_ms}ms
                </span>
              )}
            </div>
            <TimeSeriesChart series={exploreRes?.series ?? []} height={260} unit={exploreUnit} />
          </Card>

          {exploreRes && exploreRes.series.length > 0 && (
            <Card className="overflow-hidden">
              <div className="overflow-x-auto">
                <table className="w-full text-left text-xs">
                  <thead className="border-b border-[#DCE1E7] bg-[#F4F5F5] text-[11px] font-semibold uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                    <tr>
                      <th className="px-4 py-2">Series</th>
                      <th className="px-4 py-2 text-right">Min</th>
                      <th className="px-4 py-2 text-right">Avg</th>
                      <th className="px-4 py-2 text-right">Max</th>
                      <th className="px-4 py-2 text-right">Last</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-[#DCE1E7] dark:divide-[#24282E]">
                    {exploreRes.series.map((s) => (
                      <tr key={s.label} className="hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60">
                        <td className="px-4 py-2 mono text-slate-700 dark:text-[#CCCCDC]">{s.label}</td>
                        <td className="px-4 py-2 text-right mono tabular-nums">{formatNum(s.min, exploreUnit)}</td>
                        <td className="px-4 py-2 text-right mono tabular-nums">{formatNum(s.avg, exploreUnit)}</td>
                        <td className="px-4 py-2 text-right mono tabular-nums">{formatNum(s.max, exploreUnit)}</td>
                        <td className="px-4 py-2 text-right mono font-semibold tabular-nums text-[#24292E] dark:text-[#F0F2F5]">
                          {formatNum(s.last, exploreUnit)}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </Card>
          )}
        </div>
      )}
    </div>
  );
}
