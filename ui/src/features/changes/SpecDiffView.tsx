import { useMemo, useState } from 'react';
import { Columns2, Rows3 } from 'lucide-react';
import type { DiffItem } from '@/api/types';
import { Badge, cn } from '@/components/ui';

export type DiffViewMode = 'unified' | 'split';

interface DiffLine {
  kind: 'ctx' | 'add' | 'del';
  oldNo: number | null;
  newNo: number | null;
  text: string;
}

interface SplitRow {
  left: { no: number | null; kind: 'ctx' | 'del' | 'empty'; text: string };
  right: { no: number | null; kind: 'ctx' | 'add' | 'empty'; text: string };
}

function computeLineDiff(beforeText: string, afterText: string): DiffLine[] {
  const a = beforeText ? beforeText.split('\n') : [];
  const b = afterText ? afterText.split('\n') : [];
  const n = a.length;
  const m = b.length;

  // Guard huge blobs from quadratic blowup while staying exact for typical JSON objects
  if (n * m > 250_000) {
    const out: DiffLine[] = [];
    a.forEach((line, i) => out.push({ kind: 'del', oldNo: i + 1, newNo: null, text: line }));
    b.forEach((line, i) => out.push({ kind: 'add', oldNo: null, newNo: i + 1, text: line }));
    return out;
  }

  const dp: Uint32Array[] = Array.from({ length: n + 1 }, () => new Uint32Array(m + 1));
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      if (a[i] === b[j]) dp[i][j] = dp[i + 1][j + 1] + 1;
      else dp[i][j] = dp[i + 1][j] >= dp[i][j + 1] ? dp[i + 1][j] : dp[i][j + 1];
    }
  }

  const lines: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (a[i] === b[j]) {
      lines.push({ kind: 'ctx', oldNo: i + 1, newNo: j + 1, text: a[i] });
      i++;
      j++;
    } else if (dp[i + 1][j] >= dp[i][j + 1]) {
      lines.push({ kind: 'del', oldNo: i + 1, newNo: null, text: a[i] });
      i++;
    } else {
      lines.push({ kind: 'add', oldNo: null, newNo: j + 1, text: b[j] });
      j++;
    }
  }
  while (i < n) {
    lines.push({ kind: 'del', oldNo: i + 1, newNo: null, text: a[i] });
    i++;
  }
  while (j < m) {
    lines.push({ kind: 'add', oldNo: null, newNo: j + 1, text: b[j] });
    j++;
  }
  return lines;
}

function toSplitRows(lines: DiffLine[]): SplitRow[] {
  const rows: SplitRow[] = [];
  let i = 0;
  while (i < lines.length) {
    if (lines[i].kind === 'ctx') {
      rows.push({
        left: { no: lines[i].oldNo, kind: 'ctx', text: lines[i].text },
        right: { no: lines[i].newNo, kind: 'ctx', text: lines[i].text },
      });
      i++;
      continue;
    }
    const dels: DiffLine[] = [];
    const adds: DiffLine[] = [];
    while (i < lines.length && lines[i].kind !== 'ctx') {
      if (lines[i].kind === 'del') dels.push(lines[i]);
      else adds.push(lines[i]);
      i++;
    }
    const maxLen = Math.max(dels.length, adds.length);
    for (let k = 0; k < maxLen; k++) {
      const d = dels[k];
      const a = adds[k];
      rows.push({
        left: d
          ? { no: d.oldNo, kind: 'del', text: d.text }
          : { no: null, kind: 'empty', text: '' },
        right: a
          ? { no: a.newNo, kind: 'add', text: a.text }
          : { no: null, kind: 'empty', text: '' },
      });
    }
  }
  return rows;
}

function DiffItemCard({ item, mode }: { item: DiffItem; mode: DiffViewMode }) {
  const lines = useMemo(() => {
    const beforeStr = item.before !== undefined ? JSON.stringify(item.before, null, 2) : '';
    const afterStr = item.after !== undefined ? JSON.stringify(item.after, null, 2) : '';
    return computeLineDiff(beforeStr, afterStr);
  }, [item]);

  const splitRows = useMemo(() => (mode === 'split' ? toSplitRows(lines) : []), [lines, mode]);
  const addedCount = useMemo(() => lines.filter((l) => l.kind === 'add').length, [lines]);
  const deletedCount = useMemo(() => lines.filter((l) => l.kind === 'del').length, [lines]);

  return (
    <div className="overflow-hidden rounded border border-[#DCE1E7] bg-white dark:border-[#2C3235] dark:bg-[#141619]">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#DCE1E7] bg-[#F4F5F5] px-3 py-1.5 text-xs dark:border-[#2C3235] dark:bg-[#181B1F]">
        <div className="flex items-center gap-2">
          <Badge
            tone={item.action === 'added' ? 'emerald' : item.action === 'modified' ? 'amber' : 'rose'}
            className="uppercase text-[10px]"
          >
            {item.action}
          </Badge>
          <span className="mono font-semibold text-[#24292E] dark:text-[#F0F2F5]">
            {item.resource}/{item.id}
          </span>
        </div>
        <div className="flex items-center gap-2 mono text-[11px]">
          {addedCount > 0 && <span className="text-emerald-700 dark:text-[#73BF69]">+{addedCount}</span>}
          {deletedCount > 0 && <span className="text-rose-700 dark:text-[#FF7383]">-{deletedCount}</span>}
        </div>
      </div>

      {mode === 'unified' ? (
        <div className="overflow-x-auto mono text-[11px] leading-[1.55]">
          <table className="w-full border-collapse">
            <tbody>
              {lines.map((l, idx) => (
                <tr
                  key={idx}
                  className={cn(
                    l.kind === 'add' && 'bg-emerald-500/10 dark:bg-[#73BF69]/12',
                    l.kind === 'del' && 'bg-rose-500/10 dark:bg-[#F2495C]/12',
                  )}
                >
                  <td className="w-9 select-none border-r border-[#DCE1E7]/70 px-2 text-right text-[10px] text-slate-400 dark:border-[#262A31] dark:text-[#6E7687]">
                    {l.oldNo ?? ''}
                  </td>
                  <td className="w-9 select-none border-r border-[#DCE1E7]/70 px-2 text-right text-[10px] text-slate-400 dark:border-[#262A31] dark:text-[#6E7687]">
                    {l.newNo ?? ''}
                  </td>
                  <td
                    className={cn(
                      'w-5 select-none px-1.5 text-center font-bold',
                      l.kind === 'add' && 'text-emerald-700 dark:text-[#73BF69]',
                      l.kind === 'del' && 'text-rose-700 dark:text-[#FF7383]',
                      l.kind === 'ctx' && 'text-slate-400 dark:text-[#555B66]',
                    )}
                  >
                    {l.kind === 'add' ? '+' : l.kind === 'del' ? '-' : ' '}
                  </td>
                  <td
                    className={cn(
                      'whitespace-pre pr-3',
                      l.kind === 'add' && 'text-emerald-900 dark:text-[#C5F2BD]',
                      l.kind === 'del' && 'text-rose-900 dark:text-[#FFB3BC]',
                      l.kind === 'ctx' && 'text-slate-700 dark:text-[#CCCCDC]',
                    )}
                  >
                    {l.text}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ) : (
        <div className="overflow-x-auto mono text-[11px] leading-[1.55]">
          <table className="w-full table-fixed border-collapse">
            <colgroup>
              <col className="w-9" />
              <col className="w-[calc(50%-36px)]" />
              <col className="w-9" />
              <col className="w-[calc(50%-36px)]" />
            </colgroup>
            <tbody>
              {splitRows.map((row, idx) => (
                <tr key={idx}>
                  <td
                    className={cn(
                      'select-none border-r border-[#DCE1E7]/70 px-1.5 text-right text-[10px] text-slate-400 dark:border-[#262A31] dark:text-[#6E7687]',
                      row.left.kind === 'del' && 'bg-rose-500/12 dark:bg-[#F2495C]/15',
                      row.left.kind === 'empty' && 'bg-slate-50 dark:bg-[#111217]',
                    )}
                  >
                    {row.left.no ?? ''}
                  </td>
                  <td
                    className={cn(
                      'overflow-x-hidden text-ellipsis whitespace-pre border-r border-[#DCE1E7] px-2 dark:border-[#2C3235]',
                      row.left.kind === 'del' && 'bg-rose-500/10 text-rose-900 dark:bg-[#F2495C]/12 dark:text-[#FFB3BC]',
                      row.left.kind === 'ctx' && 'text-slate-700 dark:text-[#CCCCDC]',
                      row.left.kind === 'empty' && 'bg-slate-50 dark:bg-[#111217]',
                    )}
                  >
                    {row.left.kind === 'del' ? `- ${row.left.text}` : row.left.text}
                  </td>
                  <td
                    className={cn(
                      'select-none border-r border-[#DCE1E7]/70 px-1.5 text-right text-[10px] text-slate-400 dark:border-[#262A31] dark:text-[#6E7687]',
                      row.right.kind === 'add' && 'bg-emerald-500/12 dark:bg-[#73BF69]/15',
                      row.right.kind === 'empty' && 'bg-slate-50 dark:bg-[#111217]',
                    )}
                  >
                    {row.right.no ?? ''}
                  </td>
                  <td
                    className={cn(
                      'overflow-x-hidden text-ellipsis whitespace-pre px-2',
                      row.right.kind === 'add' && 'bg-emerald-500/10 text-emerald-900 dark:bg-[#73BF69]/12 dark:text-[#C5F2BD]',
                      row.right.kind === 'ctx' && 'text-slate-700 dark:text-[#CCCCDC]',
                      row.right.kind === 'empty' && 'bg-slate-50 dark:bg-[#111217]',
                    )}
                  >
                    {row.right.kind === 'add' ? `+ ${row.right.text}` : row.right.text}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}

export function SpecDiffView({
  diff,
  emptyText = 'No differences against current live gateway state.',
}: {
  diff: { added: number; modified: number; removed: number; items: DiffItem[] };
  emptyText?: string;
}) {
  const [mode, setMode] = useState<DiffViewMode>('unified');

  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-1.5">
          <Badge tone="emerald" className="mono">
            +{diff.added} added
          </Badge>
          <Badge tone="amber" className="mono">
            ~{diff.modified} modified
          </Badge>
          <Badge tone="rose" className="mono">
            -{diff.removed} removed
          </Badge>
        </div>

        <div className="inline-flex items-center rounded border border-[#DCE1E7] bg-white p-0.5 dark:border-[#2C3235] dark:bg-[#111217]">
          <button
            type="button"
            onClick={() => setMode('unified')}
            className={cn(
              'inline-flex items-center gap-1 rounded px-2.5 py-1 text-[11px] font-medium transition-colors cursor-pointer',
              mode === 'unified'
                ? 'bg-[#3871DC] text-white'
                : 'text-slate-600 hover:text-slate-900 dark:text-[#8E95A5] dark:hover:text-[#F0F2F5]',
            )}
          >
            <Rows3 className="h-3 w-3" /> Unified
          </button>
          <button
            type="button"
            onClick={() => setMode('split')}
            className={cn(
              'inline-flex items-center gap-1 rounded px-2.5 py-1 text-[11px] font-medium transition-colors cursor-pointer',
              mode === 'split'
                ? 'bg-[#3871DC] text-white'
                : 'text-slate-600 hover:text-slate-900 dark:text-[#8E95A5] dark:hover:text-[#F0F2F5]',
            )}
          >
            <Columns2 className="h-3 w-3" /> Split
          </button>
        </div>
      </div>

      {diff.items.length === 0 ? (
        <div className="rounded border border-[#DCE1E7] bg-[#F4F5F5] p-6 text-center text-xs text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
          {emptyText}
        </div>
      ) : (
        <div className="space-y-3">
          {diff.items.map((d, i) => (
            <DiffItemCard key={`${d.resource}-${d.id}-${i}`} item={d} mode={mode} />
          ))}
        </div>
      )}
    </div>
  );
}
