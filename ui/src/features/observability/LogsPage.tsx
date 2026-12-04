import { Fragment, useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router-dom';
import { ChevronDown, ChevronRight, FileSearch, Play, PlugZap, Search } from 'lucide-react';
import { toast } from 'sonner';
import { apiRequest, formatError } from '@/api/client';
import type { LogsQueryResponse, ObsConnection } from '@/api/types';
import { useAuth } from '@/features/auth/AuthContext';
import { Badge, Button, Card, EmptyState, Input, PageHeader, Select } from '@/components/ui';
import { LogHistogramChart, TIME_RANGE_SECONDS, TimeRangeToolbar, type TimeRangeKey } from './charts';

const LOKI_PRESETS = [
  { label: 'Aurora Edge All', query: '{service_name="aurora-edge"}' },
  { label: '5xx Errors', query: '{service_name="aurora-edge"} |= "50"' },
  { label: 'WAF / Blocked', query: '{service_name="aurora-edge"} |= "403"' },
  { label: 'Rate Limited', query: '{service_name="aurora-edge"} |= "429"' },
];

export function LogsPage() {
  const { can } = useAuth();
  const [connections, setConnections] = useState<ObsConnection[]>([]);
  const [connId, setConnId] = useState('');
  const [connLoading, setConnLoading] = useState(true);

  const [range, setRange] = useState<TimeRangeKey>('1h');
  const [autoRefreshSec, setAutoRefreshSec] = useState(0);
  const [limit, setLimit] = useState(200);
  const [query, setQuery] = useState('{service_name="aurora-edge"}');
  const [search, setSearch] = useState('');
  const [level, setLevel] = useState<'all' | 'error' | 'warn' | 'info'>('all');

  const [loading, setLoading] = useState(false);
  const [res, setRes] = useState<LogsQueryResponse | null>(null);
  const [expandedIdx, setExpandedIdx] = useState<number | null>(null);

  useEffect(() => {
    setConnLoading(true);
    apiRequest<{ items: ObsConnection[] }>('/api/v1/obs/connections?signal=logs')
      .then((data) => {
        const enabled = (data.items ?? []).filter((c) => c.enabled);
        setConnections(enabled);
        const def = enabled.find((c) => c.is_default) ?? enabled[0];
        if (def) {
          setConnId(def.id);
          if (def.provider !== 'loki') setQuery('');
        }
      })
      .catch((err) => toast.error(formatError(err)))
      .finally(() => setConnLoading(false));
  }, []);

  const selectedConn = useMemo(() => connections.find((c) => c.id === connId), [connections, connId]);

  const runQuery = useCallback(async () => {
    if (!connId) return;
    setLoading(true);
    setExpandedIdx(null);
    const end = Math.floor(Date.now() / 1000);
    const start = end - TIME_RANGE_SECONDS[range];
    try {
      const data = await apiRequest<LogsQueryResponse>('/api/v1/obs/logs/query', {
        method: 'POST',
        body: {
          connection_id: connId,
          query: query.trim() || undefined,
          search: search.trim() || undefined,
          level: level === 'all' ? undefined : level,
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
  }, [connId, query, search, level, range, limit]);

  useEffect(() => {
    if (connId) void runQuery();
  }, [connId, range, level, limit]);

  useEffect(() => {
    if (!autoRefreshSec || !connId) return;
    const t = window.setInterval(() => void runQuery(), autoRefreshSec * 1000);
    return () => window.clearInterval(t);
  }, [autoRefreshSec, connId, runQuery]);

  if (!connLoading && connections.length === 0) {
    return (
      <div className="space-y-5">
        <PageHeader
          title="Logs Explorer"
          description="Query live Aurora Gateway access logs from Loki, ClickHouse, or Elasticsearch."
        />
        <Card>
          <EmptyState
            icon={<FileSearch className="h-5 w-5" />}
            title="No Logs datasource connected"
            description="Connect Grafana Loki, ClickHouse (aurora_access_logs), or Elasticsearch to explore live access logs with volume histograms."
            action={
              can('obs:connections:read') && (
                <Link to="/observability/connections">
                  <Button variant="primary" size="sm">
                    <PlugZap className="h-3.5 w-3.5" /> Configure Logs Connection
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
        title="Logs Explorer"
        description="Grafana-style structured log exploration across Loki, ClickHouse, and Elasticsearch."
        actions={
          <div className="flex flex-wrap items-center gap-2">
            <Select
              value={connId}
              onChange={(e) => {
                const next = e.target.value;
                setConnId(next);
                const c = connections.find((x) => x.id === next);
                if (c?.provider === 'loki' && !query) setQuery('{service_name="aurora-edge"}');
                if (c && c.provider !== 'loki' && query.startsWith('{')) setQuery('');
              }}
              className="h-[30px] py-0 text-xs"
            >
              {connections.map((c) => (
                <option key={c.id} value={c.id}>
                  {c.name} ({c.provider})
                </option>
              ))}
            </Select>
            <Select
              value={String(limit)}
              onChange={(e) => setLimit(Number(e.target.value))}
              className="h-[30px] py-0 text-xs"
              aria-label="Log limit"
            >
              <option value="100">Limit: 100</option>
              <option value="200">Limit: 200</option>
              <option value="500">Limit: 500</option>
              <option value="1000">Limit: 1000</option>
            </Select>
            <TimeRangeToolbar
              range={range}
              onRangeChange={setRange}
              autoRefreshSec={autoRefreshSec}
              onAutoRefreshChange={setAutoRefreshSec}
              onRefresh={() => void runQuery()}
              loading={loading}
            />
          </div>
        }
      />

      {/* Query bar */}
      <Card className="p-4 space-y-3">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void runQuery();
          }}
          className="flex flex-wrap gap-2"
        >
          {selectedConn?.provider === 'loki' && (
            <Input
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder='LogQL stream selector, e.g. {service_name="aurora-edge"}'
              className="min-w-[260px] flex-1 mono text-xs"
            />
          )}
          <div className="relative min-w-[220px] flex-1">
            <Search className="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-slate-400" />
            <Input
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder={
                selectedConn?.provider === 'elasticsearch'
                  ? 'Lucene query (e.g. status:>=500 AND path:/api/*)'
                  : 'Filter text / path / route_id / peer_ip'
              }
              className="pl-8 mono text-xs"
            />
          </div>
          <Button variant="primary" type="submit" disabled={loading}>
            <Play className="h-3.5 w-3.5" /> Run Query
          </Button>
        </form>

        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-1.5">
            {(['all', 'error', 'warn', 'info'] as const).map((lvl) => (
              <button
                key={lvl}
                type="button"
                onClick={() => setLevel(lvl)}
                className={`rounded px-2.5 py-0.5 text-[11px] font-medium capitalize transition-colors cursor-pointer ${
                  level === lvl
                    ? 'bg-[#3871DC] text-white'
                    : 'border border-[#DCE1E7] bg-[#F4F5F5] text-slate-600 hover:text-slate-900 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5] dark:hover:text-[#F0F2F5]'
                }`}
              >
                {lvl === 'all' ? 'All Levels' : lvl}
              </button>
            ))}
          </div>

          {selectedConn?.provider === 'loki' && (
            <div className="flex flex-wrap gap-1.5">
              {LOKI_PRESETS.map((p) => (
                <button
                  key={p.label}
                  type="button"
                  onClick={() => setQuery(p.query)}
                  className="rounded border border-[#DCE1E7] bg-[#F4F5F5] px-2 py-0.5 text-[11px] text-slate-600 hover:border-[#3871DC] dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5] dark:hover:border-[#5794F2] cursor-pointer"
                >
                  {p.label}
                </button>
              ))}
            </div>
          )}
        </div>
      </Card>

      {/* Log Volume Histogram */}
      {res && res.histogram.length > 0 && (
        <Card className="p-4">
          <div className="mb-2 flex items-center justify-between text-xs">
            <span className="font-semibold text-[#24292E] dark:text-[#F0F2F5]">
              Log Volume · {res.total} lines
            </span>
            <span className="mono text-[11px] text-slate-400 dark:text-[#8E95A5]">
              {res.provider} · {res.elapsed_ms}ms
            </span>
          </div>
          <LogHistogramChart buckets={res.histogram} />
        </Card>
      )}

      {/* Log Lines Table */}
      <Card className="overflow-hidden">
        {loading && !res ? (
          <div className="p-10 text-center text-xs text-slate-400">Querying logs…</div>
        ) : !res || res.entries.length === 0 ? (
          <div className="p-10 text-center text-xs text-slate-400 dark:text-[#8E95A5]">
            No log entries matched the selected range and filters.
          </div>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-left text-xs">
              <thead className="border-b border-[#DCE1E7] bg-[#F4F5F5] text-[11px] font-semibold uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                <tr>
                  <th className="w-6 px-2 py-2" />
                  <th className="px-3 py-2 whitespace-nowrap">Timestamp</th>
                  <th className="px-3 py-2">Level</th>
                  <th className="px-3 py-2">Service / Route</th>
                  <th className="px-3 py-2">Message</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-[#DCE1E7] dark:divide-[#24282E]">
                {res.entries.map((entry, idx) => {
                  const isOpen = expandedIdx === idx;
                  const levelTone =
                    entry.level === 'error' ? 'rose' : entry.level === 'warn' ? 'amber' : 'emerald';
                  return (
                    <Fragment key={`${entry.timestamp_ms}-${idx}`}>
                      <tr
                        onClick={() => setExpandedIdx(isOpen ? null : idx)}
                        className="cursor-pointer hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60"
                      >
                        <td className="px-2 py-2 text-slate-400">
                          {isOpen ? (
                            <ChevronDown className="h-3.5 w-3.5" />
                          ) : (
                            <ChevronRight className="h-3.5 w-3.5" />
                          )}
                        </td>
                        <td className="px-3 py-2 whitespace-nowrap mono text-[11px] text-slate-500 dark:text-[#8E95A5]">
                          {new Date(entry.timestamp_ms).toISOString().replace('T', ' ').slice(0, 23)}
                        </td>
                        <td className="px-3 py-2">
                          <Badge tone={levelTone} className="uppercase mono text-[10px]">
                            {entry.level}
                          </Badge>
                        </td>
                        <td className="px-3 py-2 whitespace-nowrap mono text-[11px] text-slate-600 dark:text-[#CCCCDC]">
                          {entry.service || '—'}
                        </td>
                        <td className="px-3 py-2 mono text-[11px] text-[#24292E] dark:text-[#F0F2F5] break-all">
                          {entry.message}
                        </td>
                      </tr>
                      {isOpen && (
                        <tr className="bg-[#F4F5F5]/70 dark:bg-[#141619]">
                          <td colSpan={5} className="px-6 py-3 space-y-2">
                            {entry.labels && Object.keys(entry.labels).length > 0 && (
                              <div className="flex flex-wrap gap-1.5">
                                {Object.entries(entry.labels).map(([k, v]) => (
                                  <Badge key={k} tone="neutral" className="mono text-[10px]">
                                    {k}={v}
                                  </Badge>
                                ))}
                              </div>
                            )}
                            {entry.fields && (
                              <pre className="overflow-x-auto rounded border border-[#DCE1E7] bg-white p-2.5 mono text-[11px] text-slate-700 dark:border-[#2C3235] dark:bg-[#111217] dark:text-[#CCCCDC]">
                                {JSON.stringify(entry.fields, null, 2)}
                              </pre>
                            )}
                          </td>
                        </tr>
                      )}
                    </Fragment>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </Card>
    </div>
  );
}
