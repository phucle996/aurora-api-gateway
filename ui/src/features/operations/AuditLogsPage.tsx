import { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { ScrollText, RefreshCw, Search } from 'lucide-react';
import { apiRequest, buildQuery, formatError, formatRelativeTime } from '@/api/client';
import type { AuditEntry, PageResponse } from '@/api/types';
import { Badge, Button, Card, EmptyState, Input, PageHeader, Pagination, Select } from '@/components/ui';

const PAGE_SIZE = 30;

const methodTone = (m: string) => {
  switch (m) {
    case 'POST':
      return 'emerald' as const;
    case 'PUT':
      return 'cyan' as const;
    case 'PATCH':
      return 'amber' as const;
    case 'DELETE':
      return 'rose' as const;
    default:
      return 'neutral' as const;
  }
};

export function AuditLogsPage() {
  const [items, setItems] = useState<AuditEntry[]>([]);
  const [total, setTotal] = useState(0);
  const [offset, setOffset] = useState(0);
  const [resource, setResource] = useState('');
  const [actor, setActor] = useState('');
  const [loading, setLoading] = useState(true);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const q = buildQuery({
        limit: PAGE_SIZE,
        offset,
        resource: resource || undefined,
        actor: actor.trim() || undefined,
      });
      const res = await apiRequest<PageResponse<AuditEntry>>(`/api/v1/audit/logs${q}`);
      setItems(res.items ?? []);
      setTotal(res.total);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setLoading(false);
    }
  }, [offset, resource, actor]);

  useEffect(() => {
    void load();
  }, [load]);

  return (
    <div className="space-y-5">
      <PageHeader
        title="Audit Logs"
        description="Automatic mutation audit trail for all admin API writes (retains latest 2,000 events)."
        actions={
          <Button variant="secondary" onClick={() => void load()} disabled={loading}>
            <RefreshCw className={`h-4 w-4 ${loading ? 'animate-spin' : ''}`} /> Refresh
          </Button>
        }
      />

      <div className="flex flex-wrap items-center gap-2.5">
        <Select
          value={resource}
          onChange={(e) => {
            setOffset(0);
            setResource(e.target.value);
          }}
        >
          <option value="">All resources</option>
          <option value="routes">routes</option>
          <option value="listeners">listeners</option>
          <option value="upstreams">upstreams</option>
          <option value="plugins">plugins</option>
          <option value="etps">etps</option>
          <option value="ssls">ssls</option>
          <option value="config">config</option>
          <option value="backup">backup</option>
          <option value="sync">sync</option>
          <option value="auth">auth</option>
          <option value="obs">obs</option>
          <option value="changes">changes</option>
          <option value="auth_tokens">auth_tokens</option>
        </Select>
        <div className="relative w-56">
          <Search className="pointer-events-none absolute left-3 top-2.5 h-3.5 w-3.5 text-slate-400" />
          <Input
            value={actor}
            onChange={(e) => {
              setOffset(0);
              setActor(e.target.value);
            }}
            placeholder="Filter by actor name"
            className="pl-8"
          />
        </div>
      </div>

      <Card className="overflow-hidden">
        {loading ? (
          <div className="p-10 text-center text-xs text-slate-400">Loading audit logs…</div>
        ) : items.length === 0 ? (
          <EmptyState
            icon={<ScrollText className="h-5 w-5" />}
            title="No audit events match"
            description="Admin POST, PUT, PATCH, and DELETE calls are automatically recorded here."
          />
        ) : (
          <>
            <div className="overflow-x-auto">
              <table className="w-full text-left text-[13px]">
                <thead className="border-b border-slate-200 bg-slate-50/70 text-[11px] font-semibold uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                  <tr>
                    <th className="px-5 py-3">Time</th>
                    <th className="px-4 py-3">Actor</th>
                    <th className="px-4 py-3">Action</th>
                    <th className="px-4 py-3">Resource</th>
                    <th className="px-4 py-3">Status</th>
                    <th className="px-5 py-3 text-right">Client IP</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-[#24282E]">
                  {items.map((e) => (
                    <tr key={e.id} className="hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60">
                      <td className="px-5 py-2.5 text-xs text-slate-500 dark:text-[#8E95A5] whitespace-nowrap">
                        {formatRelativeTime(e.created_at)}
                      </td>
                      <td className="px-4 py-2.5">
                        <div className="text-xs font-medium text-slate-900 dark:text-[#F0F2F5]">{e.actor_name}</div>
                        <div className="text-[10px] text-slate-400 mono">{e.actor_type}</div>
                      </td>
                      <td className="px-4 py-2.5">
                        <div className="flex items-center gap-2">
                          <Badge tone={methodTone(e.method)} className="mono text-[10px]">
                            {e.method}
                          </Badge>
                          <span className="mono text-xs text-slate-700 dark:text-[#CCCCDC]">{e.path}</span>
                        </div>
                      </td>
                      <td className="px-4 py-2.5">
                        <Badge tone="neutral" className="mono text-[11px]">
                          {e.resource}
                          {e.resource_id ? `:${e.resource_id}` : ''}
                        </Badge>
                      </td>
                      <td className="px-4 py-2.5">
                        <Badge tone={e.status < 300 ? 'emerald' : e.status < 500 ? 'amber' : 'rose'} className="mono">
                          {e.status}
                        </Badge>
                      </td>
                      <td className="px-5 py-2.5 text-right mono text-xs text-slate-500 dark:text-[#8E95A5]">
                        {e.client_ip || '—'}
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
    </div>
  );
}
