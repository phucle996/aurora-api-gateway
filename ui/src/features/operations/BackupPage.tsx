import { useState } from 'react';
import { toast } from 'sonner';
import { HardDriveDownload, UploadCloud, ShieldCheck } from 'lucide-react';
import { apiRequest, formatError } from '@/api/client';
import type { RestoreBackupResponse } from '@/api/types';
import { Badge, Button, Card, ConfirmDialog, PageHeader } from '@/components/ui';

const MAX_BYTES = 64 * 1024 * 1024;

export function BackupPage() {
  const [downloading, setDownloading] = useState(false);
  const [selectedFile, setSelectedFile] = useState<File | null>(null);
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [restoring, setRestoring] = useState(false);
  const [lastRestore, setLastRestore] = useState<RestoreBackupResponse | null>(null);

  const handleDownload = async () => {
    setDownloading(true);
    try {
      const res = await fetch('/api/v1/backup/download', { credentials: 'include' });
      if (!res.ok) {
        const txt = await res.text();
        throw new Error(txt || res.statusText);
      }
      const blob = await res.blob();
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `aurora-control-plane-${new Date().toISOString().slice(0, 19).replace(/[:T]/g, '-')}.db`;
      a.click();
      URL.revokeObjectURL(url);
      toast.success('SQLite snapshot downloaded');
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setDownloading(false);
    }
  };

  const handleRestore = async () => {
    if (!selectedFile) return;
    if (selectedFile.size > MAX_BYTES) {
      toast.error('Backup file exceeds 64 MiB limit');
      return;
    }
    setRestoring(true);
    try {
      const buf = await selectedFile.arrayBuffer();
      const res = await apiRequest<RestoreBackupResponse>('/api/v1/backup/restore', {
        method: 'POST',
        rawBody: buf,
        contentType: 'application/octet-stream',
      });
      setLastRestore(res);
      setConfirmOpen(false);
      setSelectedFile(null);
      toast.success(
        `Backup restored cleanly${res.release ? ` → published Spec v5 Gen #${res.release.generation}` : ''}`,
      );
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setRestoring(false);
    }
  };

  return (
    <div className="space-y-5">
      <PageHeader
        title="SQLite Backup & Verified Restore"
        description="Hot WAL-safe SQLite snapshots via VACUUM INTO and verified atomic restores via ATTACH DATABASE without swapping live file descriptors."
      />

      <div className="grid gap-5 md:grid-cols-2">
        <Card className="p-6 flex flex-col justify-between space-y-4">
          <div className="space-y-2">
            <div className="inline-flex rounded-xl bg-blue-50 p-2.5 text-[#3871DC] dark:bg-[#3871DC]/15 dark:text-[#5794F2]">
              <HardDriveDownload className="h-5 w-5" />
            </div>
            <h2 className="text-base font-semibold text-slate-900 dark:text-[#F0F2F5]">
              Download Consistent Backup
            </h2>
            <p className="text-xs leading-relaxed text-slate-500 dark:text-[#8E95A5]">
              Executes <code className="mono">VACUUM INTO</code> on the live WAL database to produce a clean,
              self-contained SQLite 3 snapshot file.
            </p>
          </div>
          <div>
            <Button variant="primary" onClick={() => void handleDownload()} disabled={downloading}>
              <HardDriveDownload className="h-4 w-4" />
              {downloading ? 'Creating Snapshot…' : 'Download .db Snapshot'}
            </Button>
          </div>
        </Card>

        <Card className="p-6 flex flex-col justify-between space-y-4">
          <div className="space-y-2">
            <div className="inline-flex rounded-xl bg-amber-50 p-2.5 text-amber-600 dark:bg-amber-950/60 dark:text-amber-400">
              <UploadCloud className="h-5 w-5" />
            </div>
            <h2 className="text-base font-semibold text-slate-900 dark:text-[#F0F2F5]">
              Restore Verified Snapshot
            </h2>
            <p className="text-xs leading-relaxed text-slate-500 dark:text-[#8E95A5]">
              Validates SQLite magic header, runs <code className="mono">PRAGMA integrity_check</code>, restores the 6
              configuration tables atomically, preserves active auth sessions &amp; audit trail, and bumps Spec v5
              generation monotonically.
            </p>
          </div>

          <div className="space-y-3">
            <label className="flex flex-col items-center justify-center rounded-xl border border-dashed border-slate-300 bg-slate-50/70 px-4 py-5 text-center hover:border-aurora-500 cursor-pointer dark:border-[#2C3235] dark:bg-[#141619]">
              <UploadCloud className="h-5 w-5 text-slate-400" />
              <span className="mt-1.5 text-xs font-medium text-slate-700 dark:text-[#CCCCDC]">
                {selectedFile ? `${selectedFile.name} (${(selectedFile.size / 1024).toFixed(1)} KiB)` : 'Choose SQLite .db file (≤ 64 MiB)'}
              </span>
              <input
                type="file"
                accept=".db,.sqlite,.sqlite3"
                className="hidden"
                onChange={(e) => setSelectedFile(e.target.files?.[0] ?? null)}
              />
            </label>

            <Button
              variant="danger"
              disabled={!selectedFile || restoring}
              onClick={() => setConfirmOpen(true)}
            >
              Restore Snapshot
            </Button>
          </div>
        </Card>
      </div>

      {lastRestore && (
        <Card className="border-emerald-200 bg-emerald-50/40 p-4 dark:border-emerald-900/60 dark:bg-emerald-950/20">
          <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
            <div className="flex items-center gap-2">
              <ShieldCheck className="h-4 w-4 text-emerald-600 dark:text-emerald-400" />
              <span className="font-semibold text-emerald-900 dark:text-emerald-200">Restore succeeded:</span>
              <span className="mono text-slate-700 dark:text-[#CCCCDC]">
                ssls={lastRestore.restored.ssls} upstreams={lastRestore.restored.upstreams} etps=
                {lastRestore.restored.etps} listeners={lastRestore.restored.listeners} plugins=
                {lastRestore.restored.plugins} routes={lastRestore.restored.routes}
              </span>
            </div>
            {lastRestore.release && (
              <Badge tone="teal" className="mono">
                Gen #{lastRestore.release.generation}
              </Badge>
            )}
          </div>
        </Card>
      )}

      <ConfirmDialog
        open={confirmOpen}
        title="Restore configuration from SQLite backup?"
        message={`All 6 object tables will be replaced with contents from "${selectedFile?.name}". Your admin login session and monotonic Spec v5 generation history will be preserved.`}
        confirmLabel="Verify & Restore"
        busy={restoring}
        onCancel={() => setConfirmOpen(false)}
        onConfirm={() => void handleRestore()}
      />
    </div>
  );
}
