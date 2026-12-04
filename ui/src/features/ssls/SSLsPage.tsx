import React, { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { Plus, Pencil, Trash2, ShieldCheck, Upload } from 'lucide-react';
import { apiRequest, buildQuery, formatError } from '@/api/client';
import type { PageResponse, SSLItem, SSLUpsert } from '@/api/types';
import {
  Badge,
  Button,
  Card,
  ConfirmDialog,
  Drawer,
  EmptyState,
  Field,
  Input,
  PageHeader,
  Pagination,
  Select,
  Switch,
  Textarea,
} from '@/components/ui';

const PAGE_SIZE = 25;

export function SSLsPage() {
  const [items, setItems] = useState<SSLItem[]>([]);
  const [total, setTotal] = useState(0);
  const [offset, setOffset] = useState(0);
  const [enabledFilter, setEnabledFilter] = useState('');
  const [loading, setLoading] = useState(true);

  const [drawerOpen, setDrawerOpen] = useState(false);
  const [editing, setEditing] = useState<SSLItem | null>(null);
  const [id, setId] = useState('');
  const [name, setName] = useState('');
  const [snisText, setSnisText] = useState('');
  const [certPEM, setCertPEM] = useState('');
  const [keyPEM, setKeyPEM] = useState('');
  const [mtlsEnabled, setMtlsEnabled] = useState(false);
  const [clientCAPEM, setClientCAPEM] = useState('');
  const [verifyDepth, setVerifyDepth] = useState(1);
  const [enabled, setEnabled] = useState(true);
  const [saving, setSaving] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<SSLItem | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const q = buildQuery({ limit: PAGE_SIZE, offset, enabled: enabledFilter || undefined });
      const res = await apiRequest<PageResponse<SSLItem>>(`/api/v1/ssls${q}`);
      setItems(res.items ?? []);
      setTotal(res.total);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setLoading(false);
    }
  }, [offset, enabledFilter]);

  useEffect(() => {
    void load();
  }, [load]);

  const openCreate = () => {
    setEditing(null);
    setId('');
    setName('');
    setSnisText('');
    setCertPEM('');
    setKeyPEM('');
    setMtlsEnabled(false);
    setClientCAPEM('');
    setVerifyDepth(1);
    setEnabled(true);
    setDrawerOpen(true);
  };

  const openEdit = (item: SSLItem) => {
    setEditing(item);
    setId(item.id);
    setName(item.name);
    setSnisText((item.snis ?? []).join(', '));
    setCertPEM(item.cert_pem);
    setKeyPEM('');
    setMtlsEnabled(item.mtls_enabled);
    setClientCAPEM(item.client_ca_pem ?? '');
    setVerifyDepth(item.verify_depth || 1);
    setEnabled(item.enabled);
    setDrawerOpen(true);
  };

  const loadPEMFile = (file: File | undefined, setter: (v: string) => void) => {
    if (!file) return;
    file.text().then(setter).catch(() => toast.error('Failed to read file'));
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    const snis = snisText
      .split(/[,\n]/)
      .map((s) => s.trim())
      .filter(Boolean);

    const payload: SSLUpsert = {
      name: name.trim(),
      snis: snis.length > 0 ? snis : undefined,
      cert_pem: certPEM.trim(),
      key_pem: keyPEM.trim() || undefined,
      mtls_enabled: mtlsEnabled,
      client_ca_pem: clientCAPEM.trim() || undefined,
      verify_depth: Number(verifyDepth) || 1,
      enabled,
    };

    setSaving(true);
    try {
      if (editing) {
        await apiRequest(`/api/v1/ssls/${encodeURIComponent(editing.id)}`, {
          method: 'PUT',
          ifMatch: editing.version,
          body: payload,
        });
        toast.success(`Updated SSL "${editing.id}"`);
      } else if (id.trim()) {
        await apiRequest(`/api/v1/ssls/${encodeURIComponent(id.trim())}`, {
          method: 'PUT',
          body: payload,
        });
        toast.success(`Created SSL "${id.trim()}"`);
      } else {
        await apiRequest('/api/v1/ssls', { method: 'POST', body: payload });
        toast.success('Created SSL certificate');
      }
      setDrawerOpen(false);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setSaving(false);
    }
  };

  const handleToggle = async (item: SSLItem, next: boolean) => {
    try {
      await apiRequest(`/api/v1/ssls/${encodeURIComponent(item.id)}/enabled`, {
        method: 'PATCH',
        ifMatch: item.version,
        body: { enabled: next },
      });
      toast.success(`SSL "${item.id}" ${next ? 'enabled' : 'disabled'}`);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  const handleDelete = async () => {
    if (!deleteTarget) return;
    try {
      await apiRequest(`/api/v1/ssls/${encodeURIComponent(deleteTarget.id)}`, { method: 'DELETE' });
      toast.success(`Deleted SSL "${deleteTarget.id}"`);
      setDeleteTarget(null);
      void load();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  return (
    <div className="space-y-5">
      <PageHeader
        title="SSL / mTLS Certificates"
        description="Server TLS keypairs, SNI matching, and optional client CA verification. Private keys are write-only."
        actions={
          <Button variant="primary" onClick={openCreate}>
            <Plus className="h-4 w-4" /> Add Certificate
          </Button>
        }
      />

      <div className="flex items-center gap-2.5">
        <Select
          value={enabledFilter}
          onChange={(e) => {
            setOffset(0);
            setEnabledFilter(e.target.value);
          }}
        >
          <option value="">All states</option>
          <option value="true">Enabled</option>
          <option value="false">Disabled</option>
        </Select>
      </div>

      <Card className="overflow-hidden">
        {loading ? (
          <div className="p-10 text-center text-xs text-slate-400">Loading certificates…</div>
        ) : items.length === 0 ? (
          <EmptyState
            icon={<ShieldCheck className="h-5 w-5" />}
            title="No SSL certificates configured"
            description="Upload a PEM certificate & private key pair to terminate HTTPS and HTTP/3 traffic."
            action={
              <Button variant="primary" size="sm" onClick={openCreate}>
                <Plus className="h-3.5 w-3.5" /> Add Certificate
              </Button>
            }
          />
        ) : (
          <>
            <div className="overflow-x-auto">
              <table className="w-full text-left text-[13px]">
                <thead className="border-b border-slate-200 bg-slate-50/70 text-[11px] font-semibold uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                  <tr>
                    <th className="px-5 py-3">Certificate</th>
                    <th className="px-4 py-3">SNIs</th>
                    <th className="px-4 py-3">Key / mTLS</th>
                    <th className="px-4 py-3">Enabled</th>
                    <th className="px-5 py-3 text-right">Actions</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-[#24282E]">
                  {items.map((s) => (
                    <tr key={s.id} className="hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60">
                      <td className="px-5 py-3">
                        <div className="font-medium text-slate-900 dark:text-[#F0F2F5]">{s.name || s.id}</div>
                        <div className="text-[11px] text-slate-400 mono">
                          {s.id} · v{s.version}
                        </div>
                      </td>
                      <td className="px-4 py-3">
                        <div className="flex flex-wrap gap-1">
                          {(s.snis ?? []).map((sni) => (
                            <Badge key={sni} tone="cyan" className="mono text-[11px]">
                              {sni}
                            </Badge>
                          ))}
                        </div>
                      </td>
                      <td className="px-4 py-3">
                        <div className="flex items-center gap-1.5">
                          {s.key_configured && <Badge tone="emerald">Key Stored</Badge>}
                          {s.mtls_enabled ? (
                            <Badge tone="teal">mTLS (depth {s.verify_depth})</Badge>
                          ) : (
                            <Badge tone="neutral">TLS</Badge>
                          )}
                        </div>
                      </td>
                      <td className="px-4 py-3">
                        <Switch checked={s.enabled} onChange={(next) => void handleToggle(s, next)} />
                      </td>
                      <td className="px-5 py-3 text-right">
                        <div className="inline-flex items-center gap-1">
                          <Button size="sm" variant="ghost" onClick={() => openEdit(s)}>
                            <Pencil className="h-3.5 w-3.5" />
                          </Button>
                          <Button size="sm" variant="ghost" onClick={() => setDeleteTarget(s)}>
                            <Trash2 className="h-3.5 w-3.5 text-rose-500" />
                          </Button>
                        </div>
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

      <Drawer
        open={drawerOpen}
        onClose={() => setDrawerOpen(false)}
        title={editing ? `Edit SSL: ${editing.id}` : 'Add SSL Certificate'}
        subtitle={editing ? `version ${editing.version} · leave Key PEM blank to keep existing key` : 'PEM keypair validated via X.509'}
        footer={
          <>
            <Button variant="secondary" onClick={() => setDrawerOpen(false)}>
              Cancel
            </Button>
            <Button variant="primary" onClick={handleSave} disabled={saving}>
              {saving ? 'Saving…' : editing ? 'Save Changes' : 'Save Certificate'}
            </Button>
          </>
        }
      >
        <form onSubmit={handleSave} className="space-y-4">
          <div className="grid grid-cols-2 gap-3.5">
            <Field label="SSL ID" hint={editing ? 'Immutable' : 'Optional slug'}>
              <Input
                value={id}
                onChange={(e) => setId(e.target.value)}
                disabled={!!editing}
                placeholder="edge-api-tls"
                className="mono"
              />
            </Field>
            <Field label="Display Name">
              <Input value={name} onChange={(e) => setName(e.target.value)} placeholder="Production API TLS" />
            </Field>
          </div>

          <Field label="SNIs (comma-separated)" hint="Leave blank to auto-extract SAN DNS names from certificate">
            <Input
              value={snisText}
              onChange={(e) => setSnisText(e.target.value)}
              placeholder="api.example.com, *.api.example.com"
              className="mono"
            />
          </Field>

          <Field label="Certificate PEM" required>
            <div className="space-y-1.5">
              <label className="inline-flex items-center gap-1.5 text-xs font-medium text-aurora-600 hover:underline cursor-pointer dark:text-aurora-400">
                <Upload className="h-3.5 w-3.5" /> Load .crt/.pem file
                <input
                  type="file"
                  accept=".pem,.crt,.cer"
                  className="hidden"
                  onChange={(e) => loadPEMFile(e.target.files?.[0], setCertPEM)}
                />
              </label>
              <Textarea
                rows={5}
                value={certPEM}
                onChange={(e) => setCertPEM(e.target.value)}
                placeholder="-----BEGIN CERTIFICATE-----"
                className="mono text-xs"
                required
              />
            </div>
          </Field>

          <Field
            label="Private Key PEM"
            hint={editing ? 'Optional on update (preserved if blank)' : 'Write-only, never returned in GET'}
            required={!editing}
          >
            <div className="space-y-1.5">
              <label className="inline-flex items-center gap-1.5 text-xs font-medium text-aurora-600 hover:underline cursor-pointer dark:text-aurora-400">
                <Upload className="h-3.5 w-3.5" /> Load .key/.pem file
                <input
                  type="file"
                  accept=".key,.pem"
                  className="hidden"
                  onChange={(e) => loadPEMFile(e.target.files?.[0], setKeyPEM)}
                />
              </label>
              <Textarea
                rows={4}
                value={keyPEM}
                onChange={(e) => setKeyPEM(e.target.value)}
                placeholder={editing ? '(unchanged)' : '-----BEGIN PRIVATE KEY-----'}
                className="mono text-xs"
                required={!editing}
              />
            </div>
          </Field>

          <div className="space-y-3 rounded-xl border border-slate-200 bg-slate-50/60 p-4 dark:border-[#2C3235] dark:bg-[#141619]">
            <div className="flex items-center justify-between">
              <span className="text-xs font-semibold text-slate-700 dark:text-[#CCCCDC]">Client Certificate mTLS</span>
              <Switch checked={mtlsEnabled} onChange={setMtlsEnabled} />
            </div>
            {mtlsEnabled && (
              <div className="space-y-3">
                <Field label="Client CA Bundle PEM" required>
                  <Textarea
                    rows={4}
                    value={clientCAPEM}
                    onChange={(e) => setClientCAPEM(e.target.value)}
                    placeholder="-----BEGIN CERTIFICATE-----"
                    className="mono text-xs"
                    required
                  />
                </Field>
                <Field label="Verify Depth" hint="1..10">
                  <Input
                    type="number"
                    min={1}
                    max={10}
                    value={verifyDepth}
                    onChange={(e) => setVerifyDepth(Number(e.target.value))}
                    className="mono w-32"
                  />
                </Field>
              </div>
            )}
          </div>

          <label className="flex items-center gap-2 text-xs font-medium cursor-pointer">
            <Switch checked={enabled} onChange={setEnabled} />
            Enabled
          </label>
        </form>
      </Drawer>

      <ConfirmDialog
        open={!!deleteTarget}
        title="Delete SSL certificate?"
        message={`Certificate "${deleteTarget?.id}" cannot be deleted while assigned as default_ssl_id on an HTTPS listener.`}
        confirmLabel="Delete Certificate"
        onCancel={() => setDeleteTarget(null)}
        onConfirm={() => void handleDelete()}
      />
    </div>
  );
}
