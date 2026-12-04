import React, { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import {
  GitPullRequest,
  GitCommitHorizontal,
  GitMerge,
  XCircle,
  Plus,
  Trash2,
  Lock,
  MessageSquare,
  AlertTriangle,
  FileCode2,
  FileDiff,
  Send,
  CheckCircle2,
  RefreshCw,
} from 'lucide-react';
import { apiRequest, buildQuery, formatError, formatRelativeTime } from '@/api/client';
import type { DiffItem, PullRequest, PullRequestDetail, SpecCommit } from '@/api/types';
import { useAuth } from '@/features/auth/AuthContext';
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
  Select,
  Textarea,
  cn,
} from '@/components/ui';
import { JsonEditor } from '@/components/JsonEditor';
import { SpecDiffView } from './SpecDiffView';

type MainTab = 'prs' | 'commits';
type DrawerTab = 'diff' | 'payload' | 'discussion';
type CommitEditorTab = 'edit' | 'diff';
interface DiffSummaryData {
  added: number;
  modified: number;
  removed: number;
  items: DiffItem[];
}

export function ChangesPage() {
  const { principal, can } = useAuth();
  const canWrite = can('spec:write');
  const canReadPR = can('pr:read');
  const canApply = can('spec:apply');

  const [tab, setTab] = useState<MainTab>(canReadPR ? 'prs' : 'commits');
  const [statusFilter, setStatusFilter] = useState<'open' | 'merged' | 'closed' | ''>('open');
  const [prs, setPRs] = useState<PullRequest[]>([]);
  const [commits, setCommits] = useState<SpecCommit[]>([]);
  const [loading, setLoading] = useState(false);

  /* New Private Commit Drawer */
  const [commitDrawerOpen, setCommitDrawerOpen] = useState(false);
  const [commitEditorTab, setCommitEditorTab] = useState<CommitEditorTab>('edit');
  const [commitMessage, setCommitMessage] = useState('');
  const [commitMode, setCommitMode] = useState<'merge' | 'replace'>('merge');
  const [commitPayloadText, setCommitPayloadText] = useState(
    JSON.stringify({ upstreams: [], listeners: [], routes: [] }, null, 2),
  );
  const [commitSaving, setCommitSaving] = useState(false);
  const [loadingSnapshot, setLoadingSnapshot] = useState(false);
  const [draftDiff, setDraftDiff] = useState<DiffSummaryData | null>(null);
  const [draftDiffLoading, setDraftDiffLoading] = useState(false);
  const [deleteCommitTarget, setDeleteCommitTarget] = useState<SpecCommit | null>(null);

  /* Saved Commit Diff Drawer */
  const [inspectCommit, setInspectCommit] = useState<SpecCommit | null>(null);
  const [inspectCommitDiff, setInspectCommitDiff] = useState<DiffSummaryData | null>(null);
  const [inspectCommitLoading, setInspectCommitLoading] = useState(false);

  /* Push New Commit to Open PR */
  const [pushCommitId, setPushCommitId] = useState('');
  const [pushBusy, setPushBusy] = useState(false);

  /* Open PR from Commit Drawer */
  const [prSourceCommit, setPRSourceCommit] = useState<SpecCommit | null>(null);
  const [prTitle, setPRTitle] = useState('');
  const [prDesc, setPRDesc] = useState('');
  const [prCreating, setPRCreating] = useState(false);

  /* PR Review Detail Drawer */
  const [activePR, setActivePR] = useState<PullRequestDetail | null>(null);
  const [prLoading, setPRLoading] = useState(false);
  const [drawerTab, setDrawerTab] = useState<DrawerTab>('diff');
  const [commentText, setCommentText] = useState('');
  const [commentBusy, setCommentBusy] = useState(false);
  const [reviewNote, setReviewNote] = useState('');
  const [confirmApply, setConfirmApply] = useState(false);
  const [actionBusy, setActionBusy] = useState(false);

  const loadPRs = useCallback(async () => {
    if (!canReadPR) return;
    setLoading(true);
    try {
      const q = buildQuery({ status: statusFilter || undefined });
      const res = await apiRequest<{ items: PullRequest[] }>(`/api/v1/changes/prs${q}`);
      setPRs(res.items ?? []);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setLoading(false);
    }
  }, [canReadPR, statusFilter]);

  const loadCommits = useCallback(async () => {
    if (!canWrite) return;
    setLoading(true);
    try {
      const res = await apiRequest<{ items: SpecCommit[] }>('/api/v1/changes/commits');
      setCommits(res.items ?? []);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setLoading(false);
    }
  }, [canWrite]);

  useEffect(() => {
    if (tab === 'prs') void loadPRs();
    else void loadCommits();
  }, [tab, loadPRs, loadCommits]);

  const loadLiveIntoCommit = async () => {
    setLoadingSnapshot(true);
    try {
      const doc = await apiRequest<Record<string, unknown>>('/api/v1/config/export?include_secrets=false');
      setCommitPayloadText(JSON.stringify(doc, null, 2));
      setDraftDiff(null);
      toast.success('Forked current live configuration into draft editor');
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setLoadingSnapshot(false);
    }
  };

  const previewDraftDiff = async () => {
    let parsed: unknown;
    try {
      parsed = JSON.parse(commitPayloadText.trim() || '{}');
    } catch (err) {
      toast.error(`Invalid JSON: ${err instanceof Error ? err.message : String(err)}`);
      return;
    }
    setCommitEditorTab('diff');
    setDraftDiffLoading(true);
    try {
      const res = await apiRequest<DiffSummaryData>('/api/v1/changes/diff', {
        method: 'POST',
        body: { mode: commitMode, payload: parsed },
      });
      setDraftDiff(res);
    } catch (err) {
      toast.error(formatError(err));
      setCommitEditorTab('edit');
    } finally {
      setDraftDiffLoading(false);
    }
  };

  const openCommitDiff = async (c: SpecCommit) => {
    setInspectCommit(c);
    setInspectCommitDiff(null);
    setInspectCommitLoading(true);
    try {
      const res = await apiRequest<DiffSummaryData>(`/api/v1/changes/commits/${encodeURIComponent(c.id)}/diff`);
      setInspectCommitDiff(res);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setInspectCommitLoading(false);
    }
  };

  const handlePushCommitToPR = async () => {
    if (!activePR || !pushCommitId) return;
    setPushBusy(true);
    try {
      await apiRequest(`/api/v1/changes/prs/${encodeURIComponent(activePR.id)}/commit`, {
        method: 'POST',
        body: { commit_id: pushCommitId },
      });
      toast.success(`Updated PR #${activePR.number} with new commit`);
      setPushCommitId('');
      await openPRDetail(activePR.id);
      void loadPRs();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setPushBusy(false);
    }
  };

  const handleCreateCommit = async (e: React.FormEvent) => {
    e.preventDefault();
    let parsed: unknown;
    try {
      parsed = JSON.parse(commitPayloadText.trim() || '{}');
    } catch (err) {
      toast.error(`Invalid JSON: ${err instanceof Error ? err.message : String(err)}`);
      return;
    }

    setCommitSaving(true);
    try {
      await apiRequest('/api/v1/changes/commits', {
        method: 'POST',
        body: {
          message: commitMessage.trim(),
          mode: commitMode,
          payload: parsed,
        },
      });
      toast.success('Saved private spec commit');
      setCommitDrawerOpen(false);
      setCommitMessage('');
      void loadCommits();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setCommitSaving(false);
    }
  };

  const handleDeleteCommit = async () => {
    if (!deleteCommitTarget) return;
    try {
      await apiRequest(`/api/v1/changes/commits/${encodeURIComponent(deleteCommitTarget.id)}`, {
        method: 'DELETE',
      });
      toast.success('Deleted private commit');
      setDeleteCommitTarget(null);
      void loadCommits();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  const openPRModal = (c: SpecCommit) => {
    setPRSourceCommit(c);
    setPRTitle(c.message);
    setPRDesc('');
  };

  const handleCreatePR = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!prSourceCommit) return;
    setPRCreating(true);
    try {
      const pr = await apiRequest<PullRequest>('/api/v1/changes/prs', {
        method: 'POST',
        body: {
          commit_id: prSourceCommit.id,
          title: prTitle.trim(),
          description: prDesc.trim(),
        },
      });
      toast.success(`Opened Pull Request #${pr.number}`);
      setPRSourceCommit(null);
      setTab('prs');
      setStatusFilter('open');
      void loadPRs();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setPRCreating(false);
    }
  };

  const openPRDetail = async (id: string) => {
    setPRLoading(true);
    setDrawerTab('diff');
    setReviewNote('');
    setCommentText('');
    setPushCommitId('');
    if (canWrite && commits.length === 0) {
      void loadCommits();
    }
    try {
      const detail = await apiRequest<PullRequestDetail>(`/api/v1/changes/prs/${encodeURIComponent(id)}`);
      setActivePR(detail);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setPRLoading(false);
    }
  };

  const handleAddComment = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activePR || !commentText.trim()) return;
    setCommentBusy(true);
    try {
      await apiRequest(`/api/v1/changes/prs/${encodeURIComponent(activePR.id)}/comments`, {
        method: 'POST',
        body: { body: commentText.trim() },
      });
      setCommentText('');
      await openPRDetail(activePR.id);
      void loadPRs();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setCommentBusy(false);
    }
  };

  const handleApplyPR = async () => {
    if (!activePR) return;
    setActionBusy(true);
    try {
      const res = await apiRequest<{
        pull_request: PullRequest;
        apply?: { release?: { generation: number } };
      }>(`/api/v1/changes/prs/${encodeURIComponent(activePR.id)}/apply`, {
        method: 'POST',
        body: { review_note: reviewNote.trim() || undefined },
      });
      const gen = res.apply?.release?.generation;
      toast.success(
        `PR #${activePR.number} merged & applied${gen ? ` → published Spec v5 Gen #${gen}` : ''}`,
      );
      setConfirmApply(false);
      await openPRDetail(activePR.id);
      void loadPRs();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setActionBusy(false);
    }
  };

  const handleClosePR = async () => {
    if (!activePR) return;
    setActionBusy(true);
    try {
      await apiRequest(`/api/v1/changes/prs/${encodeURIComponent(activePR.id)}/close`, {
        method: 'POST',
        body: { review_note: reviewNote.trim() || undefined },
      });
      toast.success(`PR #${activePR.number} closed`);
      await openPRDetail(activePR.id);
      void loadPRs();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setActionBusy(false);
    }
  };

  const statusBadge = (status: PullRequest['status']) => {
    switch (status) {
      case 'open':
        return (
          <Badge tone="emerald">
            <GitPullRequest className="h-3 w-3" /> Open
          </Badge>
        );
      case 'merged':
        return (
          <Badge tone="violet">
            <GitMerge className="h-3 w-3" /> Merged
          </Badge>
        );
      case 'closed':
        return (
          <Badge tone="rose">
            <XCircle className="h-3 w-3" /> Closed
          </Badge>
        );
    }
  };

  return (
    <div className="space-y-5">
      <PageHeader
        title="Change Requests (GitOps PR)"
        description="Draft private spec commits (spec:write), open Pull Requests for review (pr:read), and atomically merge to live Spec v5 (spec:apply)."
        actions={
          <>
            <Button
              variant="secondary"
              onClick={() => (tab === 'prs' ? void loadPRs() : void loadCommits())}
              disabled={loading}
            >
              <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} /> Refresh
            </Button>
            {canWrite && (
              <Button variant="primary" onClick={() => setCommitDrawerOpen(true)}>
                <Plus className="h-4 w-4" /> New Private Commit
              </Button>
            )}
          </>
        }
      />

      {/* Main tabs */}
      <div className="flex items-center justify-between border-b border-[#DCE1E7] dark:border-[#2C3235]">
        <div className="flex items-center gap-1">
          {canReadPR && (
            <button
              type="button"
              onClick={() => setTab('prs')}
              className={cn(
                'relative inline-flex items-center gap-2 px-3.5 py-2 text-[13px] font-medium transition-colors cursor-pointer',
                tab === 'prs'
                  ? 'text-[#24292E] dark:text-[#F0F2F5]'
                  : 'text-slate-500 hover:text-slate-800 dark:text-[#8E95A5] dark:hover:text-[#CCCCDC]',
              )}
            >
              <GitPullRequest className={cn('h-3.5 w-3.5', tab === 'prs' ? 'text-[#FF9830]' : '')} />
              Pull Requests
              {tab === 'prs' && (
                <span className="absolute inset-x-0 bottom-0 h-[2px] bg-gradient-to-r from-[#FF780A] to-[#FF9830]" />
              )}
            </button>
          )}
          {canWrite && (
            <button
              type="button"
              onClick={() => setTab('commits')}
              className={cn(
                'relative inline-flex items-center gap-2 px-3.5 py-2 text-[13px] font-medium transition-colors cursor-pointer',
                tab === 'commits'
                  ? 'text-[#24292E] dark:text-[#F0F2F5]'
                  : 'text-slate-500 hover:text-slate-800 dark:text-[#8E95A5] dark:hover:text-[#CCCCDC]',
              )}
            >
              <GitCommitHorizontal className={cn('h-3.5 w-3.5', tab === 'commits' ? 'text-[#FF9830]' : '')} />
              My Private Commits
              <Lock className="h-3 w-3 text-[#8E95A5]" />
              {tab === 'commits' && (
                <span className="absolute inset-x-0 bottom-0 h-[2px] bg-gradient-to-r from-[#FF780A] to-[#FF9830]" />
              )}
            </button>
          )}
        </div>

        {tab === 'prs' && (
          <div className="flex items-center gap-1 pb-1.5">
            {(['open', 'merged', 'closed', ''] as const).map((st) => (
              <button
                key={st || 'all'}
                type="button"
                onClick={() => setStatusFilter(st)}
                className={cn(
                  'rounded px-2.5 py-1 text-xs font-medium capitalize transition-colors cursor-pointer',
                  statusFilter === st
                    ? 'bg-[#3871DC] text-white'
                    : 'text-[#8E95A5] hover:bg-[#22252B] hover:text-[#F0F2F5]',
                )}
              >
                {st || 'All'}
              </button>
            ))}
          </div>
        )}
      </div>

      {/* TAB 1: PULL REQUESTS */}
      {tab === 'prs' && canReadPR && (
        <Card className="overflow-hidden">
          {loading ? (
            <div className="p-10 text-center text-xs text-[#8E95A5]">Loading pull requests…</div>
          ) : prs.length === 0 ? (
            <EmptyState
              icon={<GitPullRequest className="h-5 w-5" />}
              title={`No ${statusFilter || ''} pull requests`}
              description="Contributors with spec:write can commit private drafts and open Pull Requests for review."
              action={
                canWrite ? (
                  <Button variant="primary" size="sm" onClick={() => setCommitDrawerOpen(true)}>
                    <Plus className="h-3.5 w-3.5" /> New Private Commit
                  </Button>
                ) : undefined
              }
            />
          ) : (
            <div className="divide-y divide-slate-100 dark:divide-[#24282E]">
              {prs.map((pr) => (
                <button
                  key={pr.id}
                  type="button"
                  onClick={() => void openPRDetail(pr.id)}
                  className="flex w-full items-start justify-between gap-4 px-5 py-3.5 text-left transition-colors hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60 cursor-pointer"
                >
                  <div className="min-w-0 space-y-1">
                    <div className="flex flex-wrap items-center gap-2">
                      {statusBadge(pr.status)}
                      <span className="mono text-xs text-[#8E95A5]">#{pr.number}</span>
                      <span className="font-semibold text-[#24292E] dark:text-[#F0F2F5]">{pr.title}</span>
                      <Badge tone={pr.mode === 'replace' ? 'amber' : 'neutral'} className="mono text-[10px]">
                        {pr.mode}
                      </Badge>
                    </div>
                    <div className="flex flex-wrap items-center gap-2 text-xs text-[#8E95A5]">
                      <span>
                        opened by <strong className="text-[#CCCCDC]">{pr.author_name}</strong>{' '}
                        {formatRelativeTime(pr.created_at)}
                      </span>
                      <span>·</span>
                      <span className="mono">base Gen #{pr.base_generation}</span>
                      {pr.applied_generation ? (
                        <>
                          <span>→</span>
                          <span className="mono text-[#73BF69]">applied Gen #{pr.applied_generation}</span>
                        </>
                      ) : null}
                      <span>·</span>
                      <span className="mono text-[11px]">{pr.summary}</span>
                    </div>
                  </div>
                  <div className="flex shrink-0 items-center gap-3 text-xs text-[#8E95A5]">
                    <span className="inline-flex items-center gap-1 mono">
                      <MessageSquare className="h-3.5 w-3.5" /> {pr.comment_count}
                    </span>
                  </div>
                </button>
              ))}
            </div>
          )}
        </Card>
      )}

      {/* TAB 2: MY PRIVATE COMMITS */}
      {tab === 'commits' && canWrite && (
        <div className="space-y-4">
          <div className="flex items-center gap-2.5 rounded border border-[#2C3235] bg-[#181B1F] px-3.5 py-2.5 text-xs text-[#8E95A5]">
            <Lock className="h-4 w-4 shrink-0 text-[#FF9830]" />
            <span>
              <strong className="text-[#F0F2F5]">Private workspace:</strong> Commits here belong exclusively to{' '}
              <code className="mono text-[#FF9830]">{principal?.username}</code>. Nobody else (not even admins) can see
              them until you explicitly open a Pull Request.
            </span>
          </div>

          <Card className="overflow-hidden">
            {loading ? (
              <div className="p-10 text-center text-xs text-[#8E95A5]">Loading your private commits…</div>
            ) : commits.length === 0 ? (
              <EmptyState
                icon={<GitCommitHorizontal className="h-5 w-5" />}
                title="No private commits yet"
                description="Fork the live gateway snapshot, edit your proposed changes, and save a private commit."
                action={
                  <Button variant="primary" size="sm" onClick={() => setCommitDrawerOpen(true)}>
                    <Plus className="h-3.5 w-3.5" /> New Private Commit
                  </Button>
                }
              />
            ) : (
              <div className="overflow-x-auto">
                <table className="w-full text-left text-[13px]">
                  <thead className="border-b border-[#DCE1E7] bg-slate-50 text-[11px] font-medium uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                    <tr>
                      <th className="px-4 py-2.5">Commit</th>
                      <th className="px-4 py-2.5">Mode</th>
                      <th className="px-4 py-2.5">Base</th>
                      <th className="px-4 py-2.5">Summary</th>
                      <th className="px-4 py-2.5">Created</th>
                      <th className="px-4 py-2.5 text-right">Actions</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-slate-100 dark:divide-[#24282E]">
                    {commits.map((c) => (
                      <tr key={c.id} className="hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60">
                        <td className="px-4 py-2.5">
                          <div className="font-medium text-[#24292E] dark:text-[#F0F2F5]">{c.message}</div>
                          <div className="text-[11px] text-[#FF9830] mono">
                            {c.payload_hash.slice(0, 10)} · {c.id}
                          </div>
                        </td>
                        <td className="px-4 py-2.5">
                          <Badge tone={c.mode === 'replace' ? 'amber' : 'neutral'} className="mono">
                            {c.mode}
                          </Badge>
                        </td>
                        <td className="px-4 py-2.5 mono text-xs">Gen #{c.base_generation}</td>
                        <td className="px-4 py-2.5 mono text-xs text-[#8E95A5]">{c.summary}</td>
                        <td className="px-4 py-2.5 text-xs text-[#8E95A5]">{formatRelativeTime(c.created_at)}</td>
                        <td className="px-4 py-2.5 text-right">
                          <div className="inline-flex items-center gap-1.5">
                            <Button size="sm" variant="secondary" onClick={() => void openCommitDiff(c)}>
                              <FileDiff className="h-3.5 w-3.5" /> Diff
                            </Button>
                            <Button size="sm" variant="primary" onClick={() => openPRModal(c)}>
                              <GitPullRequest className="h-3.5 w-3.5" /> Open PR
                            </Button>
                            <Button size="sm" variant="ghost" onClick={() => setDeleteCommitTarget(c)}>
                              <Trash2 className="h-3.5 w-3.5 text-[#F2495C]" />
                            </Button>
                          </div>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </Card>
        </div>
      )}

      {/* NEW PRIVATE COMMIT DRAWER */}
      <Drawer
        open={commitDrawerOpen}
        onClose={() => {
          setCommitDrawerOpen(false);
          setCommitEditorTab('edit');
        }}
        title="New Private Spec Commit"
        subtitle="Saved privately under your account until you open a Pull Request"
        width="max-w-4xl"
        footer={
          <>
            <Button
              variant="secondary"
              onClick={() => {
                setCommitDrawerOpen(false);
                setCommitEditorTab('edit');
              }}
            >
              Cancel
            </Button>
            <Button variant="primary" onClick={handleCreateCommit} disabled={commitSaving || !commitMessage.trim()}>
              {commitSaving ? 'Committing…' : 'Save Private Commit'}
            </Button>
          </>
        }
      >
        <form onSubmit={handleCreateCommit} className="space-y-4">
          <div className="flex flex-wrap items-center justify-between gap-2 rounded border border-[#DCE1E7] bg-[#F4F5F5] p-3 dark:border-[#2C3235] dark:bg-[#141619]">
            <span className="text-xs text-slate-600 dark:text-[#8E95A5]">
              Start from live gateway state or author a minimal merge diff
            </span>
            <Button type="button" size="sm" variant="secondary" onClick={() => void loadLiveIntoCommit()} disabled={loadingSnapshot}>
              <FileCode2 className="h-3.5 w-3.5 text-[#FF9830]" />
              {loadingSnapshot ? 'Loading…' : 'Fork from Live Config'}
            </Button>
          </div>

          <div className="grid grid-cols-3 gap-3">
            <div className="col-span-2">
              <Field label="Commit Message" required>
                <Input
                  value={commitMessage}
                  onChange={(e) => setCommitMessage(e.target.value)}
                  placeholder="Add rate-limit plugin to orders-v1 route"
                  required
                />
              </Field>
            </div>
            <Field label="Apply Mode" required>
              <Select
                value={commitMode}
                onChange={(e) => {
                  setCommitMode(e.target.value as 'merge' | 'replace');
                  setDraftDiff(null);
                }}
                className="w-full"
              >
                <option value="merge">merge (upsert only)</option>
                <option value="replace">replace (full state)</option>
              </Select>
            </Field>
          </div>

          <div className="flex items-center justify-between border-b border-[#DCE1E7] dark:border-[#2C3235]">
            <div className="flex items-center gap-1">
              <button
                type="button"
                onClick={() => setCommitEditorTab('edit')}
                className={cn(
                  'relative px-3 py-2 text-xs font-medium cursor-pointer',
                  commitEditorTab === 'edit'
                    ? 'text-[#24292E] dark:text-[#F0F2F5]'
                    : 'text-slate-500 hover:text-slate-800 dark:text-[#8E95A5] dark:hover:text-[#CCCCDC]',
                )}
              >
                Edit Spec JSON
                {commitEditorTab === 'edit' && (
                  <span className="absolute inset-x-0 bottom-0 h-[2px] bg-[#5794F2]" />
                )}
              </button>
              <button
                type="button"
                onClick={() => void previewDraftDiff()}
                className={cn(
                  'relative inline-flex items-center gap-1.5 px-3 py-2 text-xs font-medium cursor-pointer',
                  commitEditorTab === 'diff'
                    ? 'text-[#24292E] dark:text-[#F0F2F5]'
                    : 'text-slate-500 hover:text-slate-800 dark:text-[#8E95A5] dark:hover:text-[#CCCCDC]',
                )}
              >
                <FileDiff className="h-3.5 w-3.5" /> Diff vs Live
                {commitEditorTab === 'diff' && (
                  <span className="absolute inset-x-0 bottom-0 h-[2px] bg-[#5794F2]" />
                )}
              </button>
            </div>
            {commitEditorTab === 'diff' && (
              <Button type="button" size="sm" variant="ghost" onClick={() => void previewDraftDiff()} disabled={draftDiffLoading}>
                <RefreshCw className={cn('h-3 w-3', draftDiffLoading && 'animate-spin')} /> Recompute
              </Button>
            )}
          </div>

          {commitEditorTab === 'edit' ? (
            <Field label="Spec Payload JSON" hint="Declarative format ({ssls, upstreams, etps, listeners, plugins, routes})">
              <JsonEditor value={commitPayloadText} onChange={setCommitPayloadText} rows={18} />
            </Field>
          ) : draftDiffLoading || !draftDiff ? (
            <div className="p-8 text-center text-xs text-slate-400 dark:text-[#8E95A5]">
              Computing live diff against active gateway state…
            </div>
          ) : (
            <SpecDiffView diff={draftDiff} />
          )}
        </form>
      </Drawer>

      {/* INSPECT SAVED COMMIT DIFF DRAWER */}
      <Drawer
        open={!!inspectCommit}
        onClose={() => setInspectCommit(null)}
        title={inspectCommit ? `Commit Diff: ${inspectCommit.message}` : 'Commit Diff'}
        subtitle={
          inspectCommit
            ? `${inspectCommit.payload_hash.slice(0, 10)} · mode=${inspectCommit.mode} · base Gen #${inspectCommit.base_generation}`
            : ''
        }
        width="max-w-4xl"
        footer={
          <>
            <Button variant="secondary" onClick={() => setInspectCommit(null)}>
              Close
            </Button>
            {inspectCommit && (
              <Button
                variant="primary"
                onClick={() => {
                  const target = inspectCommit;
                  setInspectCommit(null);
                  openPRModal(target);
                }}
              >
                <GitPullRequest className="h-4 w-4" /> Open Pull Request
              </Button>
            )}
          </>
        }
      >
        {inspectCommitLoading || !inspectCommitDiff ? (
          <div className="p-8 text-center text-xs text-slate-400 dark:text-[#8E95A5]">Computing commit diff…</div>
        ) : (
          <SpecDiffView diff={inspectCommitDiff} />
        )}
      </Drawer>

      {/* OPEN PR FROM COMMIT DRAWER */}
      <Drawer
        open={!!prSourceCommit}
        onClose={() => setPRSourceCommit(null)}
        title="Open Pull Request"
        subtitle={prSourceCommit ? `from commit ${prSourceCommit.payload_hash.slice(0, 10)} (${prSourceCommit.mode})` : ''}
        width="max-w-lg"
        footer={
          <>
            <Button variant="secondary" onClick={() => setPRSourceCommit(null)}>
              Cancel
            </Button>
            <Button variant="primary" onClick={handleCreatePR} disabled={prCreating || !prTitle.trim()}>
              <GitPullRequest className="h-4 w-4" />
              {prCreating ? 'Opening…' : 'Create Pull Request'}
            </Button>
          </>
        }
      >
        <form onSubmit={handleCreatePR} className="space-y-4">
          <Field label="Pull Request Title" required>
            <Input
              value={prTitle}
              onChange={(e) => setPRTitle(e.target.value)}
              placeholder="Expose Payments API v1 on HTTPS listener"
              required
            />
          </Field>
          <Field label="Description" hint="Explain motivation, rollout impact, and verification notes">
            <Textarea
              rows={5}
              value={prDesc}
              onChange={(e) => setPRDesc(e.target.value)}
              placeholder="Summary of changes for reviewers…"
            />
          </Field>
        </form>
      </Drawer>

      {/* PR REVIEW DETAIL DRAWER */}
      <Drawer
        open={!!activePR || prLoading}
        onClose={() => setActivePR(null)}
        title={activePR ? `#${activePR.number} ${activePR.title}` : 'Loading Pull Request…'}
        subtitle={
          activePR
            ? `${activePR.author_name} · ${activePR.mode} · base Gen #${activePR.base_generation} (live Gen #${activePR.live_generation})`
            : ''
        }
        width="max-w-4xl"
        footer={
          activePR && activePR.status === 'open' ? (
            <div className="flex w-full flex-wrap items-center justify-between gap-2">
              <Input
                value={reviewNote}
                onChange={(e) => setReviewNote(e.target.value)}
                placeholder="Optional review / merge note…"
                className="max-w-sm"
              />
              <div className="flex items-center gap-2">
                {(canApply || (canWrite && activePR.author_id === principal?.id)) && (
                  <Button variant="danger" onClick={() => void handleClosePR()} disabled={actionBusy}>
                    <XCircle className="h-4 w-4" /> {canApply ? 'Reject / Close' : 'Close PR'}
                  </Button>
                )}
                {canApply && (
                  <Button variant="primary" onClick={() => setConfirmApply(true)} disabled={actionBusy}>
                    <GitMerge className="h-4 w-4" /> Approve &amp; Apply
                  </Button>
                )}
              </div>
            </div>
          ) : (
            <Button variant="secondary" onClick={() => setActivePR(null)}>
              Close
            </Button>
          )
        }
      >
        {prLoading || !activePR ? (
          <div className="p-8 text-center text-xs text-[#8E95A5]">Computing live diff…</div>
        ) : (
          <div className="space-y-4">
            <div className="flex flex-wrap items-center gap-2">
              {statusBadge(activePR.status)}
              <Badge tone={activePR.mode === 'replace' ? 'amber' : 'neutral'} className="mono">
                mode={activePR.mode}
              </Badge>
              <Badge tone="emerald" className="mono">
                +{activePR.diff.added} added
              </Badge>
              <Badge tone="amber" className="mono">
                ~{activePR.diff.modified} modified
              </Badge>
              <Badge tone="rose" className="mono">
                -{activePR.diff.removed} removed
              </Badge>
              {activePR.applied_generation ? (
                <Badge tone="violet" className="mono">
                  Applied Gen #{activePR.applied_generation}
                </Badge>
              ) : null}
            </div>

            {activePR.description && (
              <div className="rounded border border-[#DCE1E7] bg-[#F4F5F5] p-3 text-xs leading-relaxed text-slate-700 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#CCCCDC]">
                {activePR.description}
              </div>
            )}

            {activePR.stale_base && (
              <div className="flex items-start gap-2 rounded border border-amber-300 bg-amber-50 p-3 text-xs text-amber-900 dark:border-[#FF9830]/35 dark:bg-[#FF9830]/10 dark:text-[#FFD19A]">
                <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-[#FF9830]" />
                <span>
                  Base generation drifted (PR forked at <strong>Gen #{activePR.base_generation}</strong>, live is now{' '}
                  <strong>Gen #{activePR.live_generation}</strong>). Review the live diff carefully before applying.
                </span>
              </div>
            )}

            {activePR.status === 'open' && canWrite && activePR.author_id === principal?.id && commits.length > 0 && (
              <div className="flex flex-wrap items-center gap-2 rounded border border-[#DCE1E7] bg-[#F4F5F5] px-3 py-2 text-xs dark:border-[#2C3235] dark:bg-[#141619]">
                <span className="font-medium text-slate-700 dark:text-[#CCCCDC]">Push newer commit:</span>
                <Select
                  value={pushCommitId}
                  onChange={(e) => setPushCommitId(e.target.value)}
                  className="flex-1 min-w-[200px] text-xs"
                >
                  <option value="">Select one of your private commits…</option>
                  {commits
                    .filter((c) => c.id !== activePR.commit_id)
                    .map((c) => (
                      <option key={c.id} value={c.id}>
                        {c.payload_hash.slice(0, 8)} — {c.message} ({c.mode})
                      </option>
                    ))}
                </Select>
                <Button
                  size="sm"
                  variant="secondary"
                  disabled={!pushCommitId || pushBusy}
                  onClick={() => void handlePushCommitToPR()}
                >
                  {pushBusy ? 'Updating…' : 'Update PR'}
                </Button>
              </div>
            )}

            {activePR.reviewer_name && activePR.status !== 'open' && (
              <div className="flex items-center gap-2 rounded border border-[#DCE1E7] bg-[#F4F5F5] px-3 py-2 text-xs text-slate-600 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                <CheckCircle2 className="h-4 w-4 text-[#73BF69]" />
                <span>
                  {activePR.status === 'merged' ? 'Merged' : 'Closed'} by{' '}
                  <strong className="text-[#24292E] dark:text-[#F0F2F5]">{activePR.reviewer_name}</strong>
                  {activePR.review_note ? ` — "${activePR.review_note}"` : ''}
                </span>
              </div>
            )}

            {/* Drawer sub-tabs */}
            <div className="flex items-center gap-1 border-b border-[#DCE1E7] dark:border-[#2C3235]">
              {(
                [
                  {
                    k: 'diff',
                    label: `${activePR.status === 'merged' ? 'Applied Diff' : 'Live Diff'} (${activePR.diff.items.length})`,
                  },
                  { k: 'payload', label: 'Full Spec JSON' },
                  { k: 'discussion', label: `Discussion (${activePR.comments.length})` },
                ] as const
              ).map((t) => (
                <button
                  key={t.k}
                  type="button"
                  onClick={() => setDrawerTab(t.k)}
                  className={cn(
                    'relative px-3 py-2 text-xs font-medium cursor-pointer',
                    drawerTab === t.k
                      ? 'text-[#24292E] dark:text-[#F0F2F5]'
                      : 'text-slate-500 hover:text-slate-800 dark:text-[#8E95A5] dark:hover:text-[#CCCCDC]',
                  )}
                >
                  {t.label}
                  {drawerTab === t.k && (
                    <span className="absolute inset-x-0 bottom-0 h-[2px] bg-[#5794F2]" />
                  )}
                </button>
              ))}
            </div>

            {drawerTab === 'diff' && (
              <SpecDiffView
                diff={activePR.diff}
                emptyText={
                  activePR.status === 'merged'
                    ? 'Merged prior to diff-snapshot persistence (full spec available in Full Spec JSON tab).'
                    : 'No differences against current live gateway state.'
                }
              />
            )}

            {drawerTab === 'payload' && (
              <JsonEditor
                value={JSON.stringify(activePR.payload ?? {}, null, 2)}
                onChange={() => {}}
                rows={22}
                readOnly
              />
            )}

            {drawerTab === 'discussion' && (
              <div className="space-y-3">
                {activePR.comments.length === 0 ? (
                  <div className="rounded border border-[#2C3235] bg-[#141619] p-5 text-center text-xs text-[#8E95A5]">
                    No review comments yet.
                  </div>
                ) : (
                  activePR.comments.map((cm) => (
                    <div key={cm.id} className="rounded border border-[#2C3235] bg-[#141619] p-3 space-y-1">
                      <div className="flex items-center justify-between text-[11px]">
                        <span className="font-semibold text-[#F0F2F5]">{cm.author_name}</span>
                        <span className="text-[#8E95A5]">{formatRelativeTime(cm.created_at)}</span>
                      </div>
                      <p className="text-xs leading-relaxed text-[#CCCCDC] whitespace-pre-wrap">{cm.body}</p>
                    </div>
                  ))
                )}

                <form onSubmit={handleAddComment} className="space-y-2 pt-1">
                  <Textarea
                    rows={3}
                    value={commentText}
                    onChange={(e) => setCommentText(e.target.value)}
                    placeholder="Leave a review comment…"
                  />
                  <div className="flex justify-end">
                    <Button type="submit" size="sm" variant="secondary" disabled={commentBusy || !commentText.trim()}>
                      <Send className="h-3.5 w-3.5" /> {commentBusy ? 'Posting…' : 'Post Comment'}
                    </Button>
                  </div>
                </form>
              </div>
            )}
          </div>
        )}
      </Drawer>

      <ConfirmDialog
        open={confirmApply}
        title={`Approve & Apply PR #${activePR?.number ?? ''}?`}
        message={`This will atomically apply the proposed ${activePR?.mode} spec to live SQLite tables, compile Spec v5, and hot-reload all stateless dataplanes.`}
        confirmLabel="Approve & Apply"
        danger={activePR?.mode === 'replace'}
        busy={actionBusy}
        onCancel={() => setConfirmApply(false)}
        onConfirm={() => void handleApplyPR()}
      />

      <ConfirmDialog
        open={!!deleteCommitTarget}
        title="Delete private commit?"
        message={`Private commit "${deleteCommitTarget?.message}" will be permanently removed.`}
        confirmLabel="Delete Commit"
        onCancel={() => setDeleteCommitTarget(null)}
        onConfirm={() => void handleDeleteCommit()}
      />
    </div>
  );
}
