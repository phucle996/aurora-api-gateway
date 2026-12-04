import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router-dom';
import { AlertCircle, CheckCircle2, Copy, GitBranch, Play, PlugZap } from 'lucide-react';
import { toast } from 'sonner';
import { apiRequest, formatError } from '@/api/client';
import type { ObsConnection, TraceDetailResponse, TraceSpan, TracesSearchResponse } from '@/api/types';
import { useAuth } from '@/features/auth/AuthContext';
import { Badge, Button, Card, Drawer, EmptyState, Input, PageHeader, Select, Switch } from '@/components/ui';
import { GRAFANA_PALETTE, TIME_RANGE_SECONDS, TimeRangeToolbar, formatNum, type TimeRangeKey } from './charts';

export function TracingPage() {
  const { can } = useAuth();
  const [connections, setConnections] = useState<ObsConnection[]>([]);
  const [connId, setConnId] = useState('');
  const [connLoading, setConnLoading] = useState(true);

  const [range, setRange] = useState<TimeRangeKey>('1h');
  const [service, setService] = useState('aurora-edge');
  const [operation, setOperation] = useState('');
  const [minDuration, setMinDuration] = useState('');
  const [traceQL, setTraceQL] = useState('');
  const [errorsOnly, setErrorsOnly] = useState(false);
  const [limit, setLimit] = useState(50);

  const [loading, setLoading] = useState(false);
  const [res, setRes] = useState<TracesSearchResponse | null>(null);

  // Waterfall Drawer
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detail, setDetail] = useState<TraceDetailResponse | null>(null);
  const [selectedSpan, setSelectedSpan] = useState<TraceSpan | null>(null);

  useEffect(() => {
    setConnLoading(true);
    apiRequest<{ items: ObsConnection[] }>('/api/v1/obs/connections?signal=tracing')
      .then((data) => {
        const enabled = (data.items ?? []).filter((c) => c.enabled);
        setConnections(enabled);
        const def = enabled.find((c) => c.is_default) ?? enabled[0];
        if (def) setConnId(def.id);
      })
      .catch((err) => toast.error(formatError(err)))
      .finally(() => setConnLoading(false));
  }, []);

  const selectedConn = useMemo(() => connections.find((c) => c.id === connId), [connections, connId]);

  const runSearch = useCallback(async () => {
    if (!connId) return;
    setLoading(true);
    const end = Math.floor(Date.now() / 1000);
    const start = end - TIME_RANGE_SECONDS[range];
    try {
      const data = await apiRequest<TracesSearchResponse>('/api/v1/obs/traces/search', {
        method: 'POST',
        body: {
          connection_id: connId,
          query: traceQL.trim() || undefined,
          service: service.trim() || undefined,
          operation: operation.trim() || undefined,
          min_duration: minDuration.trim() || undefined,
          errors_only: errorsOnly,
          start,
          end,
          limit,
        },
      });
      setRes(data);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setLoading(false);
    }
  }, [connId, traceQL, service, operation, minDuration, errorsOnly, range, limit]);

  useEffect(() => {
    if (connId) void runSearch();
  }, [connId, range]);

  const openTrace = async (traceId: string) => {
    setDrawerOpen(true);
    setDetailLoading(true);
    setDetail(null);
    setSelectedSpan(null);
    try {
      const data = await apiRequest<TraceDetailResponse>(
        `/api/v1/obs/traces/${encodeURIComponent(traceId)}?connection_id=${encodeURIComponent(connId)}`,
      );
      setDetail(data);
      if (data.spans.length > 0) setSelectedSpan(data.spans[0]);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setDetailLoading(false);
    }
  };

  const maxTraceDuration = useMemo(
    () => Math.max(1, ...(res?.traces.map((t) => t.duration_ms) ?? [1])),
    [res],
  );

  const serviceColorMap = useMemo(() => {
    const map: Record<string, string> = {};
    (detail?.services ?? []).forEach((s, i) => {
      map[s] = GRAFANA_PALETTE[i % GRAFANA_PALETTE.length];
    });
    return map;
  }, [detail]);

  if (!connLoading && connections.length === 0) {
    return (
      <div className="space-y-5">
        <PageHeader
          title="Distributed Tracing"
          description="Search OTLP traces and inspect Tempo / Jaeger span waterfalls directly inside Aurora."
        />
        <Card>
          <EmptyState
            icon={<GitBranch className="h-5 w-5" />}
            title="No Tracing datasource connected"
            description="Connect Grafana Tempo or Jaeger receiving OTLP spans from Aurora's trace_exporter to inspect latency waterfalls."
            action={
              can('obs:connections:read') && (
                <Link to="/observability/connections">
                  <Button variant="primary" size="sm">
                    <PlugZap className="h-3.5 w-3.5" /> Configure Tracing Connection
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
        title="Distributed Tracing"
        description="Search traces by service, operation, duration, or TraceQL and inspect Gantt span waterfalls."
        actions={
          <div className="flex flex-wrap items-center gap-2">
            <Select
              value={connId}
              onChange={(e) => setConnId(e.target.value)}
              className="h-[30px] py-0 text-xs"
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
              onRefresh={() => void runSearch()}
              loading={loading}
            />
          </div>
        }
      />

      {/* Search Form */}
      <Card className="p-4">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void runSearch();
          }}
          className="grid gap-3 md:grid-cols-6"
        >
          <Input
            value={service}
            onChange={(e) => setService(e.target.value)}
            placeholder="Service (e.g. aurora-edge)"
            className="mono text-xs"
          />
          <Input
            value={operation}
            onChange={(e) => setOperation(e.target.value)}
            placeholder="Operation / Route"
            className="mono text-xs"
          />
          <Input
            value={minDuration}
            onChange={(e) => setMinDuration(e.target.value)}
            placeholder="Min duration (e.g. 50ms)"
            className="mono text-xs"
          />
          {selectedConn?.provider === 'tempo' ? (
            <Input
              value={traceQL}
              onChange={(e) => setTraceQL(e.target.value)}
              placeholder='TraceQL override, e.g. { status=error }'
              className="mono text-xs md:col-span-2"
            />
          ) : (
            <Select
              value={String(limit)}
              onChange={(e) => setLimit(Number(e.target.value))}
              className="text-xs md:col-span-2"
            >
              <option value="25">Limit: 25 traces</option>
              <option value="50">Limit: 50 traces</option>
              <option value="100">Limit: 100 traces</option>
            </Select>
          )}
          <div className="flex items-center justify-between gap-2">
            <label className="flex items-center gap-1.5 text-xs text-slate-600 dark:text-[#CCCCDC]">
              <Switch checked={errorsOnly} onChange={setErrorsOnly} />
              Errors
            </label>
            <Button variant="primary" type="submit" disabled={loading}>
              <Play className="h-3.5 w-3.5" /> Search
            </Button>
          </div>
        </form>
      </Card>

      {/* Trace List */}
      <Card className="overflow-hidden">
        {loading && !res ? (
          <div className="p-10 text-center text-xs text-slate-400">Searching traces…</div>
        ) : !res || res.traces.length === 0 ? (
          <div className="p-10 text-center text-xs text-slate-400 dark:text-[#8E95A5]">
            No traces found for the current filters.
          </div>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-left text-xs">
              <thead className="border-b border-[#DCE1E7] bg-[#F4F5F5] text-[11px] font-semibold uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                <tr>
                  <th className="px-4 py-2.5">Trace ID</th>
                  <th className="px-4 py-2.5">Root Service &amp; Operation</th>
                  <th className="px-4 py-2.5">Spans</th>
                  <th className="px-4 py-2.5 w-56">Duration</th>
                  <th className="px-4 py-2.5 text-right">Start Time</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-[#DCE1E7] dark:divide-[#24282E]">
                {res.traces.map((tr) => {
                  const pct = Math.max(4, (tr.duration_ms / maxTraceDuration) * 100);
                  return (
                    <tr
                      key={tr.trace_id}
                      onClick={() => void openTrace(tr.trace_id)}
                      className="cursor-pointer hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60"
                    >
                      <td className="px-4 py-2.5">
                        <Badge tone="cyan" className="mono">
                          {tr.trace_id.slice(0, 12)}
                        </Badge>
                      </td>
                      <td className="px-4 py-2.5">
                        <div className="flex items-center gap-2">
                          <span className="font-medium text-[#24292E] dark:text-[#F0F2F5]">
                            {tr.root_service || 'unknown'}
                          </span>
                          <span className="mono text-slate-500 dark:text-[#8E95A5]">{tr.root_operation}</span>
                          {tr.error_count > 0 && (
                            <Badge tone="rose">{tr.error_count} err</Badge>
                          )}
                        </div>
                      </td>
                      <td className="px-4 py-2.5 mono tabular-nums text-slate-600 dark:text-[#CCCCDC]">
                        {tr.span_count || '—'}
                      </td>
                      <td className="px-4 py-2.5">
                        <div className="flex items-center gap-2">
                          <div className="h-2 flex-1 overflow-hidden rounded-full bg-slate-100 dark:bg-[#22252B]">
                            <div
                              className={`h-full rounded-full ${
                                tr.error_count > 0 ? 'bg-[#F2495C]' : 'bg-[#5794F2]'
                              }`}
                              style={{ width: `${pct}%` }}
                            />
                          </div>
                          <span className="w-16 text-right mono font-medium tabular-nums text-[#24292E] dark:text-[#F0F2F5]">
                            {formatNum(tr.duration_ms, 'ms')}
                          </span>
                        </div>
                      </td>
                      <td className="px-4 py-2.5 text-right mono text-[11px] text-slate-500 dark:text-[#8E95A5]">
                        {tr.start_time_ms ? new Date(tr.start_time_ms).toLocaleTimeString() : '—'}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </Card>

      {/* Trace Gantt Waterfall Drawer */}
      <Drawer
        open={drawerOpen}
        onClose={() => setDrawerOpen(false)}
        title={detail ? `Trace ${detail.trace_id.slice(0, 16)}` : 'Loading Trace…'}
        subtitle={
          detail
            ? `${detail.root_service} · ${detail.span_count} spans · ${formatNum(detail.duration_ms, 'ms')}`
            : ''
        }
        width="max-w-4xl"
      >
        {detailLoading ? (
          <div className="p-10 text-center text-xs text-slate-400">Loading span waterfall…</div>
        ) : !detail ? (
          <div className="p-10 text-center text-xs text-slate-400">Trace not found.</div>
        ) : (
          <div className="space-y-4">
            {/* Trace summary bar */}
            <div className="flex flex-wrap items-center justify-between gap-2 rounded border border-[#DCE1E7] bg-[#F4F5F5] px-3.5 py-2.5 text-xs dark:border-[#2C3235] dark:bg-[#141619]">
              <div className="flex flex-wrap items-center gap-2">
                <span className="mono text-[11px] text-slate-600 dark:text-[#CCCCDC]">{detail.trace_id}</span>
                <button
                  type="button"
                  onClick={() => {
                    void navigator.clipboard.writeText(detail.trace_id);
                    toast.success('Copied Trace ID');
                  }}
                  className="rounded p-1 text-slate-400 hover:text-slate-700 dark:hover:text-[#F0F2F5] cursor-pointer"
                  title="Copy Trace ID"
                >
                  <Copy className="h-3.5 w-3.5" />
                </button>
              </div>
              <div className="flex flex-wrap items-center gap-2">
                {detail.services.map((svc) => (
                  <span key={svc} className="inline-flex items-center gap-1.5 text-[11px] mono">
                    <span
                      className="h-2 w-2 rounded-full"
                      style={{ backgroundColor: serviceColorMap[svc] }}
                    />
                    {svc}
                  </span>
                ))}
              </div>
            </div>

            {/* Timeline Ruler */}
            <div className="overflow-hidden rounded border border-[#DCE1E7] dark:border-[#2C3235]">
              <div className="grid grid-cols-12 border-b border-[#DCE1E7] bg-[#F4F5F5] px-3 py-1.5 text-[10px] font-semibold uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                <div className="col-span-5">Service &amp; Operation</div>
                <div className="col-span-7 flex justify-between mono">
                  <span>0ms</span>
                  <span>{formatNum(detail.duration_ms * 0.25, 'ms')}</span>
                  <span>{formatNum(detail.duration_ms * 0.5, 'ms')}</span>
                  <span>{formatNum(detail.duration_ms * 0.75, 'ms')}</span>
                  <span>{formatNum(detail.duration_ms, 'ms')}</span>
                </div>
              </div>

              {/* Span Rows */}
              <div className="divide-y divide-[#DCE1E7] dark:divide-[#24282E]">
                {detail.spans.map((sp) => {
                  const total = Math.max(detail.duration_ms, 0.001);
                  const leftPct = Math.max(0, Math.min(99, (sp.offset_ms / total) * 100));
                  const widthPct = Math.max(0.8, Math.min(100 - leftPct, (sp.duration_ms / total) * 100));
                  const color = sp.status === 'error' ? '#F2495C' : serviceColorMap[sp.service] ?? '#5794F2';
                  const isSel = selectedSpan?.span_id === sp.span_id;
                  return (
                    <button
                      key={sp.span_id}
                      type="button"
                      onClick={() => setSelectedSpan(sp)}
                      className={`grid w-full grid-cols-12 items-center px-3 py-2 text-left text-xs transition-colors cursor-pointer ${
                        isSel
                          ? 'bg-[#3871DC]/10 dark:bg-[#5794F2]/12'
                          : 'hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60'
                      }`}
                    >
                      <div
                        className="col-span-5 flex items-center gap-1.5 truncate pr-2"
                        style={{ paddingLeft: `${Math.min(sp.depth, 6) * 14}px` }}
                      >
                        <span className="h-2 w-2 shrink-0 rounded-full" style={{ backgroundColor: color }} />
                        <span className="shrink-0 font-medium text-[#24292E] dark:text-[#F0F2F5]">
                          {sp.service}
                        </span>
                        <span className="truncate mono text-[11px] text-slate-500 dark:text-[#8E95A5]">
                          {sp.operation}
                        </span>
                      </div>
                      <div className="col-span-7 relative h-5 flex items-center">
                        <div
                          className="absolute h-3.5 rounded-[2px]"
                          style={{
                            left: `${leftPct}%`,
                            width: `${widthPct}%`,
                            backgroundColor: color,
                            opacity: 0.9,
                          }}
                        />
                        <span
                          className="absolute mono text-[10px] font-medium text-slate-600 dark:text-[#CCCCDC]"
                          style={{
                            left: leftPct + widthPct > 78 ? undefined : `calc(${leftPct + widthPct}% + 6px)`,
                            right: leftPct + widthPct > 78 ? `calc(${100 - leftPct}% + 6px)` : undefined,
                          }}
                        >
                          {formatNum(sp.duration_ms, 'ms')}
                        </span>
                      </div>
                    </button>
                  );
                })}
              </div>
            </div>

            {/* Selected Span Inspector */}
            {selectedSpan && (
              <Card className="p-4 space-y-3">
                <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#DCE1E7] pb-2.5 dark:border-[#2C3235]">
                  <div className="flex items-center gap-2">
                    {selectedSpan.status === 'error' ? (
                      <AlertCircle className="h-4 w-4 text-[#F2495C]" />
                    ) : (
                      <CheckCircle2 className="h-4 w-4 text-[#73BF69]" />
                    )}
                    <span className="text-xs font-semibold text-[#24292E] dark:text-[#F0F2F5]">
                      {selectedSpan.service} · {selectedSpan.operation}
                    </span>
                  </div>
                  <div className="flex items-center gap-3 mono text-[11px] text-slate-500 dark:text-[#8E95A5]">
                    <span>span: {selectedSpan.span_id}</span>
                    <span>offset: +{formatNum(selectedSpan.offset_ms, 'ms')}</span>
                    <span className="font-semibold text-[#24292E] dark:text-[#F0F2F5]">
                      {formatNum(selectedSpan.duration_ms, 'ms')}
                    </span>
                  </div>
                </div>

                {selectedSpan.tags && Object.keys(selectedSpan.tags).length > 0 ? (
                  <div className="grid gap-1.5 sm:grid-cols-2">
                    {Object.entries(selectedSpan.tags)
                      .sort(([a], [b]) => a.localeCompare(b))
                      .map(([k, v]) => (
                        <div
                          key={k}
                          className="flex items-baseline justify-between gap-2 rounded bg-[#F4F5F5] px-2.5 py-1 text-[11px] mono dark:bg-[#141619]"
                        >
                          <span className="text-slate-500 dark:text-[#8E95A5]">{k}</span>
                          <span className="truncate font-medium text-[#24292E] dark:text-[#F0F2F5]" title={v}>
                            {v}
                          </span>
                        </div>
                      ))}
                  </div>
                ) : (
                  <div className="text-xs text-slate-400">No span attributes attached.</div>
                )}
              </Card>
            )}
          </div>
        )}
      </Drawer>
    </div>
  );
}
