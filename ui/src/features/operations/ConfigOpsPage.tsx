import { useState } from 'react';
import { toast } from 'sonner';
import { Download, Play, Upload, FileCode2 } from 'lucide-react';
import { apiRequest, formatError } from '@/api/client';
import type { ApplyConfigResponse } from '@/api/types';
import { Badge, Button, Card, ConfirmDialog, Field, PageHeader, Select, Switch } from '@/components/ui';
import { JsonEditor } from '@/components/JsonEditor';

export function ConfigOpsPage() {
  const [includeSecrets, setIncludeSecrets] = useState(false);
  const [mode, setMode] = useState<'merge' | 'replace'>('merge');
  const [payloadText, setPayloadText] = useState(
    JSON.stringify(
      {
        upstreams: [],
        listeners: [],
        routes: [],
      },
      null,
      2,
    ),
  );
  const [busyExport, setBusyExport] = useState(false);
  const [busyApply, setBusyApply] = useState(false);
  const [confirmReplace, setConfirmReplace] = useState(false);
  const [lastResult, setLastResult] = useState<ApplyConfigResponse | null>(null);

  const handleExport = async (downloadFile: boolean) => {
    setBusyExport(true);
    try {
      const doc = await apiRequest<Record<string, unknown>>(
        `/api/v1/config/export?include_secrets=${includeSecrets ? 'true' : 'false'}`,
      );
      const formatted = JSON.stringify(doc, null, 2);
      setPayloadText(formatted);
      if (downloadFile) {
        const blob = new Blob([formatted], { type: 'application/json' });
        const url = URL.createObjectURL(blob);
        const a = document.createElement('a');
        a.href = url;
        a.download = `aurora-config-${new Date().toISOString().slice(0, 10)}.json`;
        a.click();
        URL.revokeObjectURL(url);
        toast.success('Exported declarative configuration file');
      } else {
        toast.success('Loaded live configuration into editor');
      }
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setBusyExport(false);
    }
  };

  const executeApply = async () => {
    let parsed: Record<string, unknown>;
    try {
      parsed = JSON.parse(payloadText.trim() || '{}') as Record<string, unknown>;
    } catch (err) {
      toast.error(`Invalid JSON: ${err instanceof Error ? err.message : String(err)}`);
      return;
    }

    setBusyApply(true);
    try {
      const res = await apiRequest<ApplyConfigResponse>('/api/v1/config/apply', {
        method: 'POST',
        body: { ...parsed, mode },
      });
      setLastResult(res);
      setConfirmReplace(false);
      toast.success(
        `Applied (${res.mode})${res.release ? ` → Spec v5 Gen #${res.release.generation}` : ''}`,
      );
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setBusyApply(false);
    }
  };

  const onApplyClick = () => {
    if (mode === 'replace') {
      setConfirmReplace(true);
    } else {
      void executeApply();
    }
  };

  const handleFileImport = (file: File | undefined) => {
    if (!file) return;
    file
      .text()
      .then((t) => {
        setPayloadText(t);
        toast.success(`Loaded "${file.name}" into editor`);
      })
      .catch(() => toast.error('Failed to read JSON file'));
  };

  return (
    <div className="space-y-5">
      <PageHeader
        title="Declarative Config (Export / Apply)"
        description="GitOps-friendly full snapshot export and single-transaction atomic bulk apply with full cross-reference validation."
      />

      <Card className="p-5 space-y-4">
        <div className="flex flex-wrap items-center justify-between gap-3 border-b border-slate-200 pb-4 dark:border-[#2C3235]">
          <div className="flex flex-wrap items-center gap-3">
            <Button variant="secondary" onClick={() => void handleExport(false)} disabled={busyExport}>
              <FileCode2 className="h-4 w-4 text-[#FF780A] dark:text-[#FF9830]" /> Load Live Snapshot
            </Button>
            <Button variant="secondary" onClick={() => void handleExport(true)} disabled={busyExport}>
              <Download className="h-4 w-4" /> Download JSON
            </Button>
            <label className="inline-flex items-center gap-1.5 rounded-lg bg-white px-3 py-2 text-[13px] font-medium text-slate-700 ring-1 ring-inset ring-slate-200 hover:bg-slate-50 cursor-pointer dark:bg-[#181B1F] dark:text-[#F0F2F5] dark:ring-slate-700 dark:hover:bg-[#22252B]">
              <Upload className="h-4 w-4" /> Import File
              <input
                type="file"
                accept=".json"
                className="hidden"
                onChange={(e) => handleFileImport(e.target.files?.[0])}
              />
            </label>
          </div>
          <label className="flex items-center gap-2 text-xs font-medium text-slate-600 dark:text-[#8E95A5] cursor-pointer">
            <Switch checked={includeSecrets} onChange={setIncludeSecrets} />
            Include private keys in export
          </label>
        </div>

        <Field label="Declarative Document JSON" hint="Every object must include a stable slug id">
          <JsonEditor value={payloadText} onChange={setPayloadText} rows={20} />
        </Field>

        <div className="flex flex-wrap items-center justify-between gap-3 pt-1">
          <div className="flex items-center gap-2.5">
            <span className="text-xs font-semibold text-slate-600 dark:text-[#CCCCDC]">Apply Mode:</span>
            <Select value={mode} onChange={(e) => setMode(e.target.value as 'merge' | 'replace')}>
              <option value="merge">merge — Upsert provided objects, keep existing</option>
              <option value="replace">replace — Atomically replace all 6 tables</option>
            </Select>
          </div>
          <Button variant={mode === 'replace' ? 'danger' : 'primary'} onClick={onApplyClick} disabled={busyApply}>
            <Play className="h-4 w-4" />
            {busyApply ? 'Applying…' : `Apply (${mode})`}
          </Button>
        </div>
      </Card>

      {lastResult && (
        <Card className="border-emerald-200 bg-emerald-50/40 p-4 dark:border-emerald-900/60 dark:bg-emerald-950/20">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-center gap-2 text-xs">
              <Badge tone="emerald">Applied ({lastResult.mode})</Badge>
              <span className="mono text-slate-700 dark:text-[#CCCCDC]">
                ssls={lastResult.applied.ssls} upstreams={lastResult.applied.upstreams} etps={lastResult.applied.etps}{' '}
                listeners={lastResult.applied.listeners} plugins={lastResult.applied.plugins} routes=
                {lastResult.applied.routes}
              </span>
            </div>
            {lastResult.release && (
              <Badge tone="teal" className="mono">
                Gen #{lastResult.release.generation} · {lastResult.release.digest.slice(0, 12)}
              </Badge>
            )}
          </div>
        </Card>
      )}

      <ConfirmDialog
        open={confirmReplace}
        title="Replace entire gateway configuration?"
        message="Mode 'replace' clears all 6 object tables and replaces them with the JSON document above in a single atomic transaction. Any validation or reference error rolls back cleanly."
        confirmLabel="Replace & Publish"
        busy={busyApply}
        onCancel={() => setConfirmReplace(false)}
        onConfirm={() => void executeApply()}
      />
    </div>
  );
}
