import { useEffect, useId, useMemo, useRef, useState } from 'react';
import { Clock, RefreshCw } from 'lucide-react';
import type { LogHistogramBucket, MetricsSeries } from '@/api/types';
import { Button, Select, cn } from '@/components/ui';

export const GRAFANA_PALETTE = [
  '#73BF69', // Grafana emerald
  '#5794F2', // Grafana blue
  '#FF9830', // Grafana orange
  '#F2495C', // Grafana rose
  '#B877D9', // Grafana purple
  '#FADE2A', // Grafana yellow
  '#8AB8FF',
  '#96D98D',
];

export type TimeRangeKey = '15m' | '1h' | '6h' | '24h' | '7d';

export const TIME_RANGE_SECONDS: Record<TimeRangeKey, number> = {
  '15m': 15 * 60,
  '1h': 60 * 60,
  '6h': 6 * 60 * 60,
  '24h': 24 * 60 * 60,
  '7d': 7 * 24 * 60 * 60,
};

export function formatNum(v: number, unit?: string): string {
  if (!Number.isFinite(v)) return '—';
  if (unit === 'bytes') {
    const abs = Math.abs(v);
    if (abs >= 1e9) return `${(v / 1e9).toFixed(2)} GB/s`;
    if (abs >= 1e6) return `${(v / 1e6).toFixed(2)} MB/s`;
    if (abs >= 1e3) return `${(v / 1e3).toFixed(1)} KB/s`;
    return `${v.toFixed(0)} B/s`;
  }
  if (unit === 'ms') {
    if (v >= 1000) return `${(v / 1000).toFixed(2)} s`;
    if (v >= 10) return `${v.toFixed(1)} ms`;
    if (v === 0) return '0 ms';
    return `${v.toFixed(2)} ms`;
  }
  if (unit === 'rps') {
    const abs = Math.abs(v);
    if (abs >= 1e6) return `${(v / 1e6).toFixed(2)}M/s`;
    if (abs >= 1e3) return `${(v / 1e3).toFixed(1)}K/s`;
    if (abs === 0) return '0';
    return `${Number(v.toFixed(1))}/s`;
  }
  if (unit === '%') return `${v.toFixed(2)}%`;
  const abs = Math.abs(v);
  if (abs >= 1e6) return `${(v / 1e6).toFixed(2)}M`;
  if (abs >= 1e3) return `${(v / 1e3).toFixed(2)}K`;
  if (abs === 0) return '0';
  if (abs < 0.01) return v.toExponential(1);
  if (Number.isInteger(v)) return String(v);
  if (abs < 10) return Number(v.toFixed(2)).toString();
  return Number(v.toFixed(1)).toString();
}

export function formatShortTime(ms: number, spanSec?: number): string {
  const d = new Date(ms);
  if (spanSec && spanSec >= 86400) {
    return d.toLocaleString([], { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false });
  }
  return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: spanSec && spanSec <= 1800 ? '2-digit' : undefined, hour12: false });
}

function computeNiceScale(rawMin: number, rawMax: number, targetTicks = 4): { min: number; max: number; ticks: number[] } {
  let min = rawMin;
  let max = rawMax;
  if (min > 0) min = 0;
  if (max <= min) max = min + 1;

  const range = max - min;
  const roughStep = range / targetTicks;
  const mag = Math.pow(10, Math.floor(Math.log10(roughStep)));
  const norm = roughStep / mag;
  let niceNorm = 1;
  if (norm <= 1) niceNorm = 1;
  else if (norm <= 2) niceNorm = 2;
  else if (norm <= 2.5) niceNorm = 2.5;
  else if (norm <= 5) niceNorm = 5;
  else niceNorm = 10;

  const step = niceNorm * mag;
  const niceMin = Math.floor(min / step) * step;
  const niceMax = Math.ceil(max / step) * step;

  const ticks: number[] = [];
  for (let v = niceMin; v <= niceMax + step * 0.001; v += step) {
    const clean = Math.abs(v) < step * 1e-9 ? 0 : Number(v.toPrecision(10));
    ticks.push(clean);
  }
  return { min: niceMin, max: niceMax, ticks };
}

export function TimeRangeToolbar({
  range,
  onRangeChange,
  autoRefreshSec,
  onAutoRefreshChange,
  onRefresh,
  loading,
}: {
  range: TimeRangeKey;
  onRangeChange: (next: TimeRangeKey) => void;
  autoRefreshSec?: number;
  onAutoRefreshChange?: (sec: number) => void;
  onRefresh: () => void;
  loading?: boolean;
}) {
  return (
    <div className="flex flex-wrap items-center gap-2">
      <div className="inline-flex items-center rounded border border-[#DCE1E7] bg-white p-0.5 dark:border-[#2C3235] dark:bg-[#111217]">
        <Clock className="ml-2 mr-1.5 h-3.5 w-3.5 text-slate-400 dark:text-[#8E95A5]" />
        {(['15m', '1h', '6h', '24h', '7d'] as TimeRangeKey[]).map((k) => (
          <button
            key={k}
            type="button"
            onClick={() => onRangeChange(k)}
            className={cn(
              'rounded px-2 py-1 text-[11px] font-medium transition-colors cursor-pointer mono',
              range === k
                ? 'bg-[#3871DC] text-white'
                : 'text-slate-600 hover:text-slate-900 dark:text-[#8E95A5] dark:hover:text-[#F0F2F5]',
            )}
          >
            {k}
          </button>
        ))}
      </div>

      {onAutoRefreshChange && (
        <Select
          value={String(autoRefreshSec ?? 0)}
          onChange={(e) => onAutoRefreshChange(Number(e.target.value))}
          className="h-[30px] py-0 text-xs"
          aria-label="Auto refresh interval"
        >
          <option value="0">Auto: Off</option>
          <option value="5">Auto: 5s</option>
          <option value="15">Auto: 15s</option>
          <option value="30">Auto: 30s</option>
        </Select>
      )}

      <Button variant="secondary" size="sm" onClick={onRefresh} disabled={loading}>
        <RefreshCw className={cn('h-3.5 w-3.5', loading && 'animate-spin')} />
        Refresh
      </Button>
    </div>
  );
}

export function TimeSeriesChart({
  series,
  height = 220,
  unit,
  emptyText = 'No time-series data in selected range',
}: {
  series: MetricsSeries[];
  height?: number;
  unit?: 'ms' | 'bytes' | '%' | string;
  emptyText?: string;
}) {
  const gradPrefix = useId().replace(/:/g, '');
  const wrapRef = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(640);
  const [hoverX, setHoverX] = useState<number | null>(null);
  const [hidden, setHidden] = useState<Record<string, boolean>>({});

  useEffect(() => {
    const el = wrapRef.current;
    if (!el) return;
    const measure = () => {
      const w = Math.floor(el.getBoundingClientRect().width);
      if (w > 120) setWidth(w);
    };
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const visibleSeries = useMemo(
    () => series.filter((s) => !hidden[s.label] && s.values.length > 0),
    [series, hidden],
  );

  const bounds = useMemo(() => {
    let minTs = Infinity;
    let maxTs = -Infinity;
    let maxVal = -Infinity;
    let minVal = 0;

    for (const s of visibleSeries) {
      for (const p of s.values) {
        if (p.ts < minTs) minTs = p.ts;
        if (p.ts > maxTs) maxTs = p.ts;
        if (p.v > maxVal) maxVal = p.v;
        if (p.v < minVal) minVal = p.v;
      }
    }
    if (!Number.isFinite(minTs) || !Number.isFinite(maxVal)) return null;
    if (maxTs === minTs) {
      minTs -= 30_000;
      maxTs += 30_000;
    }
    const yScale = computeNiceScale(minVal, maxVal, 4);
    let minStep = Infinity;
    for (const s of visibleSeries) {
      for (let i = 1; i < s.values.length; i++) {
        const d = s.values[i].ts - s.values[i - 1].ts;
        if (d > 0 && d < minStep) minStep = d;
      }
    }
    const stepMs = Number.isFinite(minStep) ? minStep : 15_000;
    return { minTs, maxTs, yScale, stepMs };
  }, [visibleSeries]);

  const padL = unit === 'bytes' || unit === 'ms' || unit === 'rps' ? 66 : 50;
  const padR = 16;
  const padT = 14;
  const padB = 26;
  const plotW = Math.max(80, width - padL - padR);
  const plotH = Math.max(60, height - padT - padB);

  const xOf = (ts: number) => {
    if (!bounds) return padL;
    return padL + ((ts - bounds.minTs) / (bounds.maxTs - bounds.minTs)) * plotW;
  };
  const yOf = (v: number) => {
    if (!bounds) return padT + plotH;
    const span = bounds.yScale.max - bounds.yScale.min || 1;
    return padT + plotH - ((v - bounds.yScale.min) / span) * plotH;
  };

  const hoverInfo = useMemo(() => {
    if (hoverX === null || !bounds || visibleSeries.length === 0) return null;
    const clampedX = Math.max(padL, Math.min(padL + plotW, hoverX));
    const ratio = (clampedX - padL) / plotW;
    const cursorTs = bounds.minTs + ratio * (bounds.maxTs - bounds.minTs);
    const snapToleranceMs = Math.max(bounds.stepMs * 1.6, (bounds.maxTs - bounds.minTs) * 0.025);

    let snappedTs: number | null = null;
    let minDiff = Infinity;
    for (const s of visibleSeries) {
      for (const p of s.values) {
        const d = Math.abs(p.ts - cursorTs);
        if (d < minDiff) {
          minDiff = d;
          snappedTs = p.ts;
        }
      }
    }

    const inData = snappedTs !== null && minDiff <= snapToleranceMs;
    const displayTs = inData ? snappedTs! : cursorTs;
    const lineX = inData ? xOf(displayTs) : clampedX;

    const items = visibleSeries.map((s) => {
      const color = GRAFANA_PALETTE[series.indexOf(s) % GRAFANA_PALETTE.length];
      let best = s.values[0];
      let bestDist = Math.abs(best.ts - displayTs);
      for (const p of s.values) {
        const d = Math.abs(p.ts - displayTs);
        if (d < bestDist) {
          best = p;
          bestDist = d;
        }
      }
      const matched = bestDist <= snapToleranceMs;
      return {
        label: s.label,
        color,
        value: matched ? best.v : null,
        cx: matched ? xOf(best.ts) : null,
        cy: matched ? yOf(best.v) : null,
      };
    });

    return { ts: displayTs, x: lineX, cursorX: clampedX, items };
  }, [hoverX, bounds, visibleSeries, series, plotW, plotH, padL]);

  const xTickCount = Math.max(3, Math.min(7, Math.floor(plotW / 120)));

  return (
    <div ref={wrapRef} className="w-full space-y-2">
      {!bounds || series.length === 0 ? (
        <div
          className="flex items-center justify-center rounded border border-dashed border-[#DCE1E7] text-xs text-slate-400 dark:border-[#262A31] dark:text-[#6E7687]"
          style={{ height }}
        >
          {emptyText}
        </div>
      ) : (
        <>
          <div className="relative w-full">
            <svg
              width={width}
              height={height}
              viewBox={`0 0 ${width} ${height}`}
              className="block w-full select-none"
              onMouseMove={(e) => {
                const rect = e.currentTarget.getBoundingClientRect();
                if (rect.width <= 0) return;
                const svgX = ((e.clientX - rect.left) / rect.width) * width;
                setHoverX(svgX);
              }}
              onMouseLeave={() => setHoverX(null)}
            >
              <defs>
                {visibleSeries.map((s) => {
                  const idx = series.indexOf(s);
                  const color = GRAFANA_PALETTE[idx % GRAFANA_PALETTE.length];
                  return (
                    <linearGradient key={idx} id={`${gradPrefix}-${idx}`} x1="0" y1="0" x2="0" y2="1">
                      <stop offset="0%" stopColor={color} stopOpacity={0.22} />
                      <stop offset="100%" stopColor={color} stopOpacity={0.01} />
                    </linearGradient>
                  );
                })}
                <clipPath id={`${gradPrefix}-clip`}>
                  <rect x={padL} y={padT - 2} width={plotW} height={plotH + 4} />
                </clipPath>
              </defs>

              {/* Vertical gridlines & X-axis ticks */}
              {Array.from({ length: xTickCount + 1 }, (_, i) => {
                const ratio = i / xTickCount;
                const ts = bounds.minTs + ratio * (bounds.maxTs - bounds.minTs);
                const x = padL + ratio * plotW;
                const spanSec = (bounds.maxTs - bounds.minTs) / 1000;
                return (
                  <g key={`x-${i}`}>
                    <line
                      x1={x}
                      x2={x}
                      y1={padT}
                      y2={padT + plotH}
                      className="stroke-slate-200/70 dark:stroke-[#23272E]"
                      strokeWidth={1}
                    />
                    <text
                      x={x}
                      y={height - 7}
                      textAnchor={i === 0 ? 'start' : i === xTickCount ? 'end' : 'middle'}
                      className="fill-slate-400 dark:fill-[#8E95A5] text-[10px] mono"
                    >
                      {formatShortTime(ts, spanSec)}
                    </text>
                  </g>
                );
              })}

              {/* Horizontal gridlines & nice Y-axis ticks */}
              {bounds.yScale.ticks.map((val, i) => {
                const y = yOf(val);
                return (
                  <g key={`y-${i}`}>
                    <line
                      x1={padL}
                      x2={padL + plotW}
                      y1={y}
                      y2={y}
                      className={i === 0 ? 'stroke-slate-300 dark:stroke-[#30353D]' : 'stroke-slate-200/80 dark:stroke-[#23272E]'}
                      strokeWidth={1}
                    />
                    <text
                      x={padL - 8}
                      y={y + 3.5}
                      textAnchor="end"
                      className="fill-slate-400 dark:fill-[#8E95A5] text-[10px] mono"
                    >
                      {formatNum(val, unit)}
                    </text>
                  </g>
                );
              })}

              {/* Clipped Series Area + Crisp Line (with gap breaking on missing samples) */}
              <g clipPath={`url(#${gradPrefix}-clip)`}>
                {visibleSeries.map((s) => {
                  const idx = series.indexOf(s);
                  const color = GRAFANA_PALETTE[idx % GRAFANA_PALETTE.length];
                  const gapThreshold = bounds.stepMs * 2.5;
                  const segments: Array<typeof s.values> = [];
                  let cur: typeof s.values = [];
                  for (const p of s.values) {
                    if (cur.length > 0 && p.ts - cur[cur.length - 1].ts > gapThreshold) {
                      segments.push(cur);
                      cur = [p];
                    } else {
                      cur.push(p);
                    }
                  }
                  if (cur.length > 0) segments.push(cur);
                  const baseY = (padT + plotH).toFixed(1);

                  return (
                    <g key={s.label}>
                      {segments.map((seg, si) => {
                        if (seg.length === 1) {
                          return (
                            <circle
                              key={si}
                              cx={xOf(seg[0].ts)}
                              cy={yOf(seg[0].v)}
                              r={3}
                              fill={color}
                            />
                          );
                        }
                        const pts = seg.map((p) => `${xOf(p.ts).toFixed(1)},${yOf(p.v).toFixed(1)}`);
                        const lineD = `M ${pts.join(' L ')}`;
                        const firstX = xOf(seg[0].ts).toFixed(1);
                        const lastX = xOf(seg[seg.length - 1].ts).toFixed(1);
                        const areaD = `${lineD} L ${lastX},${baseY} L ${firstX},${baseY} Z`;
                        return (
                          <g key={si}>
                            <path d={areaD} fill={`url(#${gradPrefix}-${idx})`} />
                            <path
                              d={lineD}
                              fill="none"
                              stroke={color}
                              strokeWidth={1.85}
                              strokeLinejoin="round"
                              strokeLinecap="round"
                            />
                          </g>
                        );
                      })}
                    </g>
                  );
                })}
              </g>

              {/* Hover crosshair + active point markers */}
              {hoverInfo && (
                <g>
                  <line
                    x1={hoverInfo.x}
                    x2={hoverInfo.x}
                    y1={padT}
                    y2={padT + plotH}
                    className="stroke-slate-400 dark:stroke-[#8E95A5]"
                    strokeDasharray="3 3"
                    strokeWidth={1}
                  />
                  {hoverInfo.items.map(
                    (it) =>
                      it.cx !== null &&
                      it.cy !== null && (
                        <circle
                          key={it.label}
                          cx={it.cx}
                          cy={it.cy}
                          r={4}
                          fill={it.color}
                          className="stroke-white dark:stroke-[#181B1F]"
                          strokeWidth={1.75}
                        />
                      ),
                  )}
                </g>
              )}
            </svg>

            {/* Floating Grafana Tooltip */}
            {hoverInfo && (
              <div
                className="pointer-events-none absolute top-2 z-20 min-w-[190px] max-w-[320px] rounded border border-[#DCE1E7] bg-white/95 px-2.5 py-2 text-[11px] shadow-xl backdrop-blur-xs dark:border-[#343942] dark:bg-[#141619]/95"
                style={{
                  left: hoverInfo.cursorX > width * 0.58 ? undefined : Math.min(width - 210, hoverInfo.cursorX + 14),
                  right: hoverInfo.cursorX > width * 0.58 ? Math.max(12, width - hoverInfo.cursorX + 14) : undefined,
                }}
              >
                <div className="mb-1 border-b border-[#DCE1E7] pb-1 mono text-[10px] text-slate-500 dark:border-[#2C3235] dark:text-[#8E95A5]">
                  {new Date(hoverInfo.ts).toLocaleString()}
                </div>
                <div className="space-y-1">
                  {hoverInfo.items.slice(0, 8).map((it) => (
                    <div key={it.label} className="flex items-center justify-between gap-3">
                      <span className="flex items-center gap-1.5 truncate text-slate-700 dark:text-[#CCCCDC]">
                        <span className="h-2 w-2 shrink-0 rounded-full" style={{ backgroundColor: it.color }} />
                        <span className="truncate mono">{it.label}</span>
                      </span>
                      <span className="shrink-0 font-semibold mono text-slate-900 dark:text-[#F0F2F5]">
                        {it.value !== null ? formatNum(it.value, unit) : '—'}
                      </span>
                    </div>
                  ))}
                </div>
              </div>
            )}
          </div>

          {/* Grafana interactive legend */}
          <div className="flex flex-wrap gap-x-4 gap-y-1 border-t border-[#DCE1E7] pt-2 text-[11px] dark:border-[#262A31]">
            {series.slice(0, 12).map((s, idx) => {
              const color = GRAFANA_PALETTE[idx % GRAFANA_PALETTE.length];
              const isHidden = !!hidden[s.label];
              return (
                <button
                  key={s.label}
                  type="button"
                  onClick={() => setHidden((prev) => ({ ...prev, [s.label]: !prev[s.label] }))}
                  className={cn(
                    'inline-flex items-center gap-1.5 rounded px-1.5 py-0.5 transition-opacity cursor-pointer hover:bg-slate-100 dark:hover:bg-[#22252B]',
                    isHidden && 'opacity-40 line-through',
                  )}
                >
                  <span className="h-1 w-3 rounded-xs" style={{ backgroundColor: color }} />
                  <span className="max-w-[260px] truncate mono text-slate-700 dark:text-[#CCCCDC]">{s.label}</span>
                  <span className="mono font-medium text-slate-900 dark:text-[#F0F2F5]">
                    {formatNum(s.last, unit)}
                  </span>
                </button>
              );
            })}
          </div>
        </>
      )}
    </div>
  );
}

export function LogHistogramChart({ buckets }: { buckets: LogHistogramBucket[] }) {
  const [hovered, setHovered] = useState<number | null>(null);
  const maxTotal = useMemo(
    () => Math.max(1, ...buckets.map((b) => b.info + b.warn + b.error)),
    [buckets],
  );

  if (buckets.length === 0) return null;

  return (
    <div className="space-y-1.5">
      <div className="relative flex h-24 items-end gap-[3px] px-1 pt-2">
        {buckets.map((b, idx) => {
          const total = b.info + b.warn + b.error;
          const hPct = total === 0 ? 0 : Math.max(4, (total / maxTotal) * 100);
          const errPct = total ? (b.error / total) * 100 : 0;
          const warnPct = total ? (b.warn / total) * 100 : 0;
          const infoPct = total ? (b.info / total) * 100 : 0;
          return (
            <div
              key={b.ts}
              className="group relative flex h-full flex-1 items-end"
              onMouseEnter={() => setHovered(idx)}
              onMouseLeave={() => setHovered(null)}
            >
              <div
                className="flex w-full flex-col overflow-hidden rounded-t-[2px] transition-opacity"
                style={{ height: `${hPct}%` }}
              >
                {b.error > 0 && <div className="w-full bg-[#F2495C]" style={{ height: `${errPct}%` }} />}
                {b.warn > 0 && <div className="w-full bg-[#FF9830]" style={{ height: `${warnPct}%` }} />}
                {b.info > 0 && <div className="w-full bg-[#73BF69]" style={{ height: `${infoPct}%` }} />}
              </div>
              {hovered === idx && total > 0 && (
                <div className="pointer-events-none absolute bottom-full left-1/2 z-20 mb-1.5 -translate-x-1/2 whitespace-nowrap rounded border border-[#DCE1E7] bg-white px-2 py-1 text-[10px] shadow-md dark:border-[#343942] dark:bg-[#141619]">
                  <div className="mono text-slate-500 dark:text-[#8E95A5]">{formatShortTime(b.ts)}</div>
                  <div className="mt-0.5 flex gap-2 mono">
                    <span className="text-[#73BF69]">info:{b.info}</span>
                    <span className="text-[#FF9830]">warn:{b.warn}</span>
                    <span className="text-[#F2495C]">err:{b.error}</span>
                  </div>
                </div>
              )}
            </div>
          );
        })}
      </div>
      <div className="flex items-center justify-between text-[10px] mono text-slate-400 dark:text-[#6E7687]">
        <span>{formatShortTime(buckets[0].ts)}</span>
        <span>{formatShortTime(buckets[Math.floor(buckets.length / 2)].ts)}</span>
        <span>{formatShortTime(buckets[buckets.length - 1].ts)}</span>
      </div>
    </div>
  );
}
