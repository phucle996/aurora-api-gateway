import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { toast } from 'sonner';
import {
  Plus,
  Trash2,
  Copy,
  Check,
  KeyRound,
  LockKeyhole,
  Users,
  Shield,
  Pencil,
  RotateCcw,
  Eye,
  UserCog,
} from 'lucide-react';
import { apiRequest, formatError, formatRelativeTime } from '@/api/client';
import type { APIToken, CreateTokenResponse, PermissionSpec, RoleItem, UserItem } from '@/api/types';
import { useAuth } from './AuthContext';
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
  Switch,
  cn,
} from '@/components/ui';

type TabKey = 'users' | 'roles' | 'tokens' | 'account';

const roleBadgeTone = (roleID: string) => {
  switch (roleID) {
    case 'admin':
      return 'amber' as const;
    case 'operator':
      return 'cyan' as const;
    case 'contributor':
      return 'emerald' as const;
    case 'viewer':
      return 'neutral' as const;
    default:
      return 'violet' as const;
  }
};

export function AccessPage() {
  const { principal, can } = useAuth();
  const canUsersRead = can('users:read');
  const canUsersWrite = can('users:write');
  const canRolesRead = can('roles:read');
  const canRolesWrite = can('roles:write');
  const canTokensRead = can('tokens:read');
  const canTokensWrite = can('tokens:write');

  const defaultTab: TabKey = canUsersRead
    ? 'users'
    : canRolesRead
      ? 'roles'
      : canTokensRead
        ? 'tokens'
        : 'account';
  const [tab, setTab] = useState<TabKey>(defaultTab);

  /* Shared catalogs & datasets */
  const [permissions, setPermissions] = useState<PermissionSpec[]>([]);
  const [users, setUsers] = useState<UserItem[]>([]);
  const [roles, setRoles] = useState<RoleItem[]>([]);
  const [tokens, setTokens] = useState<APIToken[]>([]);
  const [loading, setLoading] = useState(false);

  /* User drawers */
  const [userCreateOpen, setUserCreateOpen] = useState(false);
  const [newUsername, setNewUsername] = useState('');
  const [newUserPassword, setNewUserPassword] = useState('');
  const [newUserRole, setNewUserRole] = useState('operator');
  const [newUserForceChange, setNewUserForceChange] = useState(true);
  const [userSaving, setUserSaving] = useState(false);

  const [editUser, setEditUser] = useState<UserItem | null>(null);
  const [editUserRole, setEditUserRole] = useState('viewer');
  const [editUserDisabled, setEditUserDisabled] = useState(false);

  const [resetUser, setResetUser] = useState<UserItem | null>(null);
  const [resetPassword, setResetPassword] = useState('');
  const [resetForceChange, setResetForceChange] = useState(true);

  const [deleteUserTarget, setDeleteUserTarget] = useState<UserItem | null>(null);

  /* Role drawers */
  const [roleDrawerOpen, setRoleDrawerOpen] = useState(false);
  const [editingRole, setEditingRole] = useState<RoleItem | null>(null);
  const [roleReadOnly, setRoleReadOnly] = useState(false);
  const [roleID, setRoleID] = useState('');
  const [roleName, setRoleName] = useState('');
  const [roleDesc, setRoleDesc] = useState('');
  const [rolePerms, setRolePerms] = useState<string[]>([]);
  const [roleSaving, setRoleSaving] = useState(false);
  const [deleteRoleTarget, setDeleteRoleTarget] = useState<RoleItem | null>(null);

  /* Token drawers */
  const [tokenDrawerOpen, setTokenDrawerOpen] = useState(false);
  const [tokenName, setTokenName] = useState('');
  const [tokenScope, setTokenScope] = useState<'sync' | 'admin'>('sync');
  const [tokenExpiresDays, setTokenExpiresDays] = useState('90');
  const [tokenSaving, setTokenSaving] = useState(false);
  const [createdSecret, setCreatedSecret] = useState<CreateTokenResponse | null>(null);
  const [copied, setCopied] = useState(false);
  const [revokeTarget, setRevokeTarget] = useState<APIToken | null>(null);

  /* My Account password */
  const [curPw, setCurPw] = useState('');
  const [newPw, setNewPw] = useState('');
  const [pwBusy, setPwBusy] = useState(false);

  const loadPermissions = useCallback(async () => {
    try {
      const res = await apiRequest<{ items: PermissionSpec[] }>('/api/v1/auth/permissions');
      setPermissions(res.items ?? []);
    } catch {
      // ignore
    }
  }, []);

  const loadUsersAndRoles = useCallback(async () => {
    setLoading(true);
    try {
      const [uRes, rRes] = await Promise.all([
        canUsersRead ? apiRequest<{ items: UserItem[] }>('/api/v1/auth/users') : Promise.resolve({ items: [] }),
        canRolesRead ? apiRequest<{ items: RoleItem[] }>('/api/v1/auth/roles') : Promise.resolve({ items: [] }),
      ]);
      setUsers(uRes.items ?? []);
      setRoles(rRes.items ?? []);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setLoading(false);
    }
  }, [canUsersRead, canRolesRead]);

  const loadTokens = useCallback(async () => {
    if (!canTokensRead) return;
    setLoading(true);
    try {
      const res = await apiRequest<{ items: APIToken[] }>('/api/v1/auth/tokens');
      setTokens(res.items ?? []);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setLoading(false);
    }
  }, [canTokensRead]);

  useEffect(() => {
    void loadPermissions();
  }, [loadPermissions]);

  useEffect(() => {
    if (tab === 'users' || tab === 'roles') {
      void loadUsersAndRoles();
    } else if (tab === 'tokens') {
      void loadTokens();
    }
  }, [tab, loadUsersAndRoles, loadTokens]);

  const groupedPermissions = useMemo(() => {
    const groups = new Map<string, PermissionSpec[]>();
    for (const p of permissions) {
      const list = groups.get(p.group) ?? [];
      list.push(p);
      groups.set(p.group, list);
    }
    return Array.from(groups.entries());
  }, [permissions]);

  /* ---- User handlers ---- */
  const handleCreateUser = async (e: React.FormEvent) => {
    e.preventDefault();
    setUserSaving(true);
    try {
      await apiRequest('/api/v1/auth/users', {
        method: 'POST',
        body: {
          username: newUsername.trim(),
          password: newUserPassword,
          role: newUserRole,
          must_change_password: newUserForceChange,
        },
      });
      toast.success(`Created user "${newUsername.trim()}"`);
      setUserCreateOpen(false);
      setNewUsername('');
      setNewUserPassword('');
      setNewUserRole('operator');
      setNewUserForceChange(true);
      void loadUsersAndRoles();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setUserSaving(false);
    }
  };

  const openEditUser = (u: UserItem) => {
    setEditUser(u);
    setEditUserRole(u.role);
    setEditUserDisabled(u.disabled);
  };

  const handleUpdateUser = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!editUser) return;
    setUserSaving(true);
    try {
      await apiRequest(`/api/v1/auth/users/${encodeURIComponent(editUser.id)}`, {
        method: 'PUT',
        body: { role: editUserRole, disabled: editUserDisabled },
      });
      toast.success(`Updated user "${editUser.username}"`);
      setEditUser(null);
      void loadUsersAndRoles();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setUserSaving(false);
    }
  };

  const handleResetUserPassword = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!resetUser) return;
    setUserSaving(true);
    try {
      await apiRequest(`/api/v1/auth/users/${encodeURIComponent(resetUser.id)}/reset-password`, {
        method: 'POST',
        body: { new_password: resetPassword, must_change_password: resetForceChange },
      });
      toast.success(`Password reset for "${resetUser.username}"; active sessions revoked`);
      setResetUser(null);
      setResetPassword('');
      void loadUsersAndRoles();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setUserSaving(false);
    }
  };

  const handleDeleteUser = async () => {
    if (!deleteUserTarget) return;
    try {
      await apiRequest(`/api/v1/auth/users/${encodeURIComponent(deleteUserTarget.id)}`, { method: 'DELETE' });
      toast.success(`Deleted user "${deleteUserTarget.username}"`);
      setDeleteUserTarget(null);
      void loadUsersAndRoles();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  /* ---- Role handlers ---- */
  const openCreateRole = () => {
    setEditingRole(null);
    setRoleReadOnly(false);
    setRoleID('');
    setRoleName('');
    setRoleDesc('');
    setRolePerms(['routes:read', 'listeners:read', 'upstreams:read']);
    setRoleDrawerOpen(true);
  };

  const openRoleDrawer = (r: RoleItem, readOnly: boolean) => {
    setEditingRole(r);
    setRoleReadOnly(readOnly);
    setRoleID(r.id);
    setRoleName(r.name);
    setRoleDesc(r.description);
    setRolePerms([...(r.permissions ?? [])]);
    setRoleDrawerOpen(true);
  };

  const togglePerm = (key: string) => {
    if (roleReadOnly) return;
    setRolePerms((prev) => (prev.includes(key) ? prev.filter((k) => k !== key) : [...prev, key]));
  };

  const setGroupPerms = (groupSpecs: PermissionSpec[], enable: boolean) => {
    if (roleReadOnly) return;
    const keys = groupSpecs.map((p) => p.key);
    setRolePerms((prev) => {
      const set = new Set(prev);
      for (const k of keys) {
        if (enable) set.add(k);
        else set.delete(k);
      }
      return Array.from(set);
    });
  };

  const handleSaveRole = async (e: React.FormEvent) => {
    e.preventDefault();
    if (roleReadOnly) return;
    setRoleSaving(true);
    try {
      const body = {
        id: roleID.trim() || undefined,
        name: roleName.trim(),
        description: roleDesc.trim(),
        permissions: rolePerms,
      };
      if (editingRole) {
        await apiRequest(`/api/v1/auth/roles/${encodeURIComponent(editingRole.id)}`, {
          method: 'PUT',
          body,
        });
        toast.success(`Updated role "${roleName.trim()}"`);
      } else if (roleID.trim()) {
        await apiRequest(`/api/v1/auth/roles/${encodeURIComponent(roleID.trim())}`, {
          method: 'PUT',
          body,
        });
        toast.success(`Created role "${roleName.trim()}"`);
      } else {
        await apiRequest('/api/v1/auth/roles', { method: 'POST', body });
        toast.success(`Created role "${roleName.trim()}"`);
      }
      setRoleDrawerOpen(false);
      void loadUsersAndRoles();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setRoleSaving(false);
    }
  };

  const handleDeleteRole = async () => {
    if (!deleteRoleTarget) return;
    try {
      await apiRequest(`/api/v1/auth/roles/${encodeURIComponent(deleteRoleTarget.id)}`, { method: 'DELETE' });
      toast.success(`Deleted role "${deleteRoleTarget.name}"`);
      setDeleteRoleTarget(null);
      void loadUsersAndRoles();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  /* ---- Token handlers ---- */
  const handleCreateToken = async (e: React.FormEvent) => {
    e.preventDefault();
    setTokenSaving(true);
    try {
      const days = Number(tokenExpiresDays);
      const res = await apiRequest<CreateTokenResponse>('/api/v1/auth/tokens', {
        method: 'POST',
        body: {
          name: tokenName.trim(),
          scope: tokenScope,
          expires_in_days: Number.isFinite(days) && days > 0 ? days : undefined,
        },
      });
      setCreatedSecret(res);
      setTokenDrawerOpen(false);
      setTokenName('');
      toast.success(`Issued ${res.scope} token "${res.name}"`);
      void loadTokens();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setTokenSaving(false);
    }
  };

  const handleRevokeToken = async () => {
    if (!revokeTarget) return;
    try {
      await apiRequest(`/api/v1/auth/tokens/${encodeURIComponent(revokeTarget.id)}`, { method: 'DELETE' });
      toast.success(`Revoked token "${revokeTarget.name}"`);
      setRevokeTarget(null);
      void loadTokens();
    } catch (err) {
      toast.error(formatError(err));
    }
  };

  const copyToken = async (text: string) => {
    await navigator.clipboard.writeText(text);
    setCopied(true);
    setTimeout(() => setCopied(false), 1800);
  };

  /* ---- Self password change ---- */
  const handleChangePassword = async (e: React.FormEvent) => {
    e.preventDefault();
    setPwBusy(true);
    try {
      await apiRequest('/api/v1/auth/password', {
        method: 'POST',
        body: { current_password: curPw, new_password: newPw },
      });
      setCurPw('');
      setNewPw('');
      toast.success('Password updated; other active sessions were revoked');
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setPwBusy(false);
    }
  };

  const tabs: Array<{ key: TabKey; label: string; icon: React.ComponentType<{ className?: string }>; visible: boolean }> = [
    { key: 'users', label: 'Users', icon: Users, visible: canUsersRead },
    { key: 'roles', label: 'Roles & Permissions', icon: Shield, visible: canRolesRead },
    { key: 'tokens', label: 'API Tokens', icon: KeyRound, visible: canTokensRead },
    { key: 'account', label: 'My Account', icon: UserCog, visible: true },
  ];

  return (
    <div className="space-y-5">
      <PageHeader
        title="Users & Access Control (RBAC)"
        description="Manage operator accounts, fine-grained role permissions, and least-privilege dataplane sync tokens."
        actions={
          <>
            {tab === 'users' && canUsersWrite && (
              <Button variant="primary" onClick={() => setUserCreateOpen(true)}>
                <Plus className="h-4 w-4" /> New User
              </Button>
            )}
            {tab === 'roles' && canRolesWrite && (
              <Button variant="primary" onClick={openCreateRole}>
                <Plus className="h-4 w-4" /> New Role
              </Button>
            )}
            {tab === 'tokens' && canTokensWrite && (
              <Button variant="primary" onClick={() => setTokenDrawerOpen(true)}>
                <Plus className="h-4 w-4" /> Issue Token
              </Button>
            )}
          </>
        }
      />

      {/* Grafana-style underline tab bar */}
      <div className="flex items-center gap-1 border-b border-[#DCE1E7] dark:border-[#2C3235]">
        {tabs
          .filter((t) => t.visible)
          .map((t) => {
            const Icon = t.icon;
            const active = tab === t.key;
            return (
              <button
                key={t.key}
                type="button"
                onClick={() => setTab(t.key)}
                className={cn(
                  'relative inline-flex items-center gap-2 px-3.5 py-2 text-[13px] font-medium transition-colors cursor-pointer',
                  active
                    ? 'text-[#24292E] dark:text-[#F0F2F5]'
                    : 'text-slate-500 hover:text-slate-800 dark:text-[#8E95A5] dark:hover:text-[#CCCCDC]',
                )}
              >
                <Icon className={cn('h-3.5 w-3.5', active ? 'text-[#FF9830]' : '')} />
                <span>{t.label}</span>
                {active && (
                  <span className="absolute inset-x-0 bottom-0 h-[2px] bg-gradient-to-r from-[#FF780A] to-[#FF9830]" />
                )}
              </button>
            );
          })}
      </div>

      {/* TAB 1: USERS */}
      {tab === 'users' && canUsersRead && (
        <Card className="overflow-hidden">
          {loading ? (
            <div className="p-10 text-center text-xs text-[#8E95A5]">Loading users…</div>
          ) : users.length === 0 ? (
            <EmptyState
              icon={<Users className="h-5 w-5" />}
              title="No users found"
              description="Create operator accounts with scoped RBAC roles."
            />
          ) : (
            <div className="overflow-x-auto">
              <table className="w-full text-left text-[13px]">
                <thead className="border-b border-[#DCE1E7] bg-slate-50 text-[11px] font-medium uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                  <tr>
                    <th className="px-4 py-2.5">Username</th>
                    <th className="px-4 py-2.5">Role</th>
                    <th className="px-4 py-2.5">Status</th>
                    <th className="px-4 py-2.5">Created</th>
                    {canUsersWrite && <th className="px-4 py-2.5 text-right">Actions</th>}
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-[#24282E]">
                  {users.map((u) => {
                    const isSelf = u.id === principal?.id;
                    return (
                      <tr key={u.id} className="hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60">
                        <td className="px-4 py-2.5">
                          <div className="flex items-center gap-2">
                            <span className="font-medium text-[#24292E] dark:text-[#F0F2F5]">{u.username}</span>
                            {isSelf && <Badge tone="cyan">you</Badge>}
                          </div>
                          <div className="text-[11px] text-[#8E95A5] mono">{u.id}</div>
                        </td>
                        <td className="px-4 py-2.5">
                          <Badge tone={roleBadgeTone(u.role)} className="mono">
                            {u.role_name || u.role}
                          </Badge>
                        </td>
                        <td className="px-4 py-2.5">
                          <div className="flex flex-wrap items-center gap-1.5">
                            {u.disabled ? (
                              <Badge tone="rose">Disabled</Badge>
                            ) : (
                              <Badge tone="emerald">Active</Badge>
                            )}
                            {u.must_change_password && <Badge tone="amber">Must change PW</Badge>}
                          </div>
                        </td>
                        <td className="px-4 py-2.5 text-xs text-[#8E95A5]">
                          {formatRelativeTime(u.created_at)}
                        </td>
                        {canUsersWrite && (
                          <td className="px-4 py-2.5 text-right">
                            <div className="inline-flex items-center gap-1">
                              <Button size="sm" variant="ghost" title="Edit role & status" onClick={() => openEditUser(u)}>
                                <Pencil className="h-3.5 w-3.5" />
                              </Button>
                              <Button
                                size="sm"
                                variant="ghost"
                                title="Reset password"
                                onClick={() => {
                                  setResetUser(u);
                                  setResetPassword('');
                                  setResetForceChange(true);
                                }}
                              >
                                <RotateCcw className="h-3.5 w-3.5 text-[#FF9830]" />
                              </Button>
                              {!isSelf && (
                                <Button size="sm" variant="ghost" title="Delete user" onClick={() => setDeleteUserTarget(u)}>
                                  <Trash2 className="h-3.5 w-3.5 text-[#F2495C]" />
                                </Button>
                              )}
                            </div>
                          </td>
                        )}
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          )}
        </Card>
      )}

      {/* TAB 2: ROLES & PERMISSIONS */}
      {tab === 'roles' && canRolesRead && (
        <div className="grid gap-3.5 md:grid-cols-2 lg:grid-cols-3">
          {roles.map((r) => (
            <Card key={r.id} className="flex flex-col justify-between p-4">
              <div className="space-y-2.5">
                <div className="flex items-start justify-between gap-2">
                  <div>
                    <div className="flex items-center gap-2">
                      <h3 className="text-sm font-semibold text-[#24292E] dark:text-[#F0F2F5]">{r.name}</h3>
                      {r.builtin ? (
                        <Badge tone="neutral">Built-in</Badge>
                      ) : (
                        <Badge tone="violet">Custom</Badge>
                      )}
                    </div>
                    <div className="mt-0.5 text-[11px] text-[#8E95A5] mono">
                      {r.id} · {r.user_count} {r.user_count === 1 ? 'user' : 'users'}
                    </div>
                  </div>
                </div>
                {r.description && (
                  <p className="text-xs leading-relaxed text-slate-500 dark:text-[#8E95A5]">{r.description}</p>
                )}
                <div className="flex flex-wrap gap-1 pt-1">
                  {r.permissions.includes('*') ? (
                    <Badge tone="amber" className="mono">
                      * (Full Administrator)
                    </Badge>
                  ) : (
                    <>
                      {r.permissions.slice(0, 8).map((p) => (
                        <Badge key={p} tone={p.endsWith(':write') || p.endsWith(':rollback') ? 'cyan' : 'neutral'} className="mono text-[10px]">
                          {p}
                        </Badge>
                      ))}
                      {r.permissions.length > 8 && (
                        <Badge tone="neutral" className="mono text-[10px]">
                          +{r.permissions.length - 8} more
                        </Badge>
                      )}
                    </>
                  )}
                </div>
              </div>

              <div className="mt-4 flex items-center justify-end gap-1.5 border-t border-[#DCE1E7] pt-3 dark:border-[#2C3235]">
                {r.builtin || !canRolesWrite ? (
                  <Button size="sm" variant="secondary" onClick={() => openRoleDrawer(r, true)}>
                    <Eye className="h-3.5 w-3.5" /> Inspect Permissions
                  </Button>
                ) : (
                  <>
                    <Button size="sm" variant="secondary" onClick={() => openRoleDrawer(r, false)}>
                      <Pencil className="h-3.5 w-3.5" /> Edit
                    </Button>
                    <Button size="sm" variant="ghost" onClick={() => setDeleteRoleTarget(r)}>
                      <Trash2 className="h-3.5 w-3.5 text-[#F2495C]" />
                    </Button>
                  </>
                )}
              </div>
            </Card>
          ))}
        </div>
      )}

      {/* TAB 3: API TOKENS */}
      {tab === 'tokens' && canTokensRead && (
        <div className="space-y-4">
          {createdSecret && (
            <Card className="border-orange-300 bg-orange-50/60 p-4 dark:border-[#FF780A]/40 dark:bg-[#FF780A]/10">
              <div className="flex flex-wrap items-start justify-between gap-3">
                <div>
                  <div className="text-xs font-semibold text-orange-900 dark:text-[#FF9830]">
                    Save this token now — it will not be shown again
                  </div>
                  <div className="mt-2 flex items-center gap-2">
                    <code className="rounded bg-white px-2.5 py-1.5 text-xs text-slate-900 ring-1 ring-orange-200 dark:bg-[#111217] dark:text-[#FF9830] dark:ring-[#FF780A]/30">
                      {createdSecret.token}
                    </code>
                    <Button size="sm" variant="secondary" onClick={() => void copyToken(createdSecret.token)}>
                      {copied ? <Check className="h-3.5 w-3.5 text-[#73BF69]" /> : <Copy className="h-3.5 w-3.5" />}
                      {copied ? 'Copied' : 'Copy'}
                    </Button>
                  </div>
                  {createdSecret.scope === 'sync' && (
                    <p className="mt-2 text-[11px] text-orange-800/80 dark:text-[#FFD19A] mono">
                      echo &apos;{createdSecret.token}&apos; | sudo tee /etc/aurora/sync.token
                    </p>
                  )}
                </div>
                <Button size="sm" variant="ghost" onClick={() => setCreatedSecret(null)}>
                  Dismiss
                </Button>
              </div>
            </Card>
          )}

          <Card className="overflow-hidden">
            {loading ? (
              <div className="p-8 text-center text-xs text-[#8E95A5]">Loading tokens…</div>
            ) : tokens.length === 0 ? (
              <EmptyState
                icon={<KeyRound className="h-5 w-5" />}
                title="No API tokens issued"
                description="Mint a sync-scoped token so aurora-control-worker instances can poll Spec v5."
                action={
                  canTokensWrite ? (
                    <Button variant="primary" size="sm" onClick={() => setTokenDrawerOpen(true)}>
                      <Plus className="h-3.5 w-3.5" /> Issue Token
                    </Button>
                  ) : undefined
                }
              />
            ) : (
              <div className="overflow-x-auto">
                <table className="w-full text-left text-[13px]">
                  <thead className="border-b border-[#DCE1E7] bg-slate-50 text-[11px] font-medium uppercase tracking-wider text-slate-500 dark:border-[#2C3235] dark:bg-[#141619] dark:text-[#8E95A5]">
                    <tr>
                      <th className="px-4 py-2.5">Name</th>
                      <th className="px-4 py-2.5">Scope</th>
                      <th className="px-4 py-2.5">Prefix</th>
                      <th className="px-4 py-2.5">Status</th>
                      <th className="px-4 py-2.5">Last Used</th>
                      <th className="px-4 py-2.5">Expires</th>
                      {canTokensWrite && <th className="px-4 py-2.5 text-right">Action</th>}
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-slate-100 dark:divide-[#24282E]">
                    {tokens.map((t) => (
                      <tr key={t.id} className="hover:bg-slate-50/70 dark:hover:bg-[#22252B]/60">
                        <td className="px-4 py-2.5 font-medium text-[#24292E] dark:text-[#F0F2F5]">
                          <div>{t.name}</div>
                          <div className="text-[11px] text-[#8E95A5] mono">{t.id}</div>
                        </td>
                        <td className="px-4 py-2.5">
                          <Badge tone={t.scope === 'admin' ? 'amber' : 'teal'}>{t.scope}</Badge>
                        </td>
                        <td className="px-4 py-2.5 mono text-xs text-[#CCCCDC]">{t.token_prefix}…</td>
                        <td className="px-4 py-2.5">
                          {t.revoked_at ? <Badge tone="rose">Revoked</Badge> : <Badge tone="emerald">Active</Badge>}
                        </td>
                        <td className="px-4 py-2.5 text-xs text-[#8E95A5]">
                          {t.last_used_at ? formatRelativeTime(t.last_used_at) : 'Never'}
                        </td>
                        <td className="px-4 py-2.5 text-xs text-[#8E95A5] mono">
                          {t.expires_at ? t.expires_at.slice(0, 10) : 'Never'}
                        </td>
                        {canTokensWrite && (
                          <td className="px-4 py-2.5 text-right">
                            {!t.revoked_at && (
                              <Button size="sm" variant="ghost" onClick={() => setRevokeTarget(t)}>
                                <Trash2 className="h-3.5 w-3.5 text-[#F2495C]" />
                              </Button>
                            )}
                          </td>
                        )}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </Card>
        </div>
      )}

      {/* TAB 4: MY ACCOUNT */}
      {tab === 'account' && (
        <div className="grid gap-5 lg:grid-cols-2">
          <Card className="p-5 space-y-4">
            <div className="flex items-center justify-between">
              <div>
                <h2 className="text-sm font-semibold text-[#24292E] dark:text-[#F0F2F5]">Current Operator Profile</h2>
                <p className="text-xs text-[#8E95A5]">Effective role and RBAC permissions for your active session</p>
              </div>
              <Badge tone={roleBadgeTone(principal?.role ?? 'admin')} className="mono">
                {principal?.role || principal?.scope || 'admin'}
              </Badge>
            </div>
            <div className="grid grid-cols-2 gap-3 rounded border border-[#DCE1E7] bg-[#F4F5F5] p-3 text-xs dark:border-[#2C3235] dark:bg-[#141619]">
              <div>
                <div className="text-[11px] text-[#8E95A5]">Username</div>
                <div className="mt-0.5 font-medium mono text-[#24292E] dark:text-[#F0F2F5]">
                  {principal?.username || principal?.name || '—'}
                </div>
              </div>
              <div>
                <div className="text-[11px] text-[#8E95A5]">Principal ID</div>
                <div className="mt-0.5 font-medium mono text-[#24292E] dark:text-[#F0F2F5]">{principal?.id}</div>
              </div>
            </div>
            <div>
              <div className="mb-2 text-xs font-medium text-[#CCCCDC]">Granted Permissions</div>
              <div className="flex flex-wrap gap-1.5">
                {(principal?.permissions ?? []).map((p) => (
                  <Badge key={p} tone={p === '*' ? 'amber' : p.endsWith(':write') ? 'cyan' : 'neutral'} className="mono text-[11px]">
                    {p}
                  </Badge>
                ))}
              </div>
            </div>
          </Card>

          <Card className="p-5">
            <div className="flex items-center gap-2 pb-3">
              <LockKeyhole className="h-4 w-4 text-[#FF9830]" />
              <h2 className="text-sm font-semibold text-[#24292E] dark:text-[#F0F2F5]">Change My Password</h2>
            </div>
            <form onSubmit={handleChangePassword} className="space-y-3.5">
              <Field label="Current Password" required>
                <Input type="password" value={curPw} onChange={(e) => setCurPw(e.target.value)} required />
              </Field>
              <Field label="New Password" hint="Min 12 chars" required>
                <Input
                  type="password"
                  value={newPw}
                  onChange={(e) => setNewPw(e.target.value)}
                  minLength={12}
                  required
                />
              </Field>
              <Button type="submit" variant="primary" disabled={pwBusy}>
                {pwBusy ? 'Updating…' : 'Update Password'}
              </Button>
            </form>
          </Card>
        </div>
      )}

      {/* CREATE USER DRAWER */}
      <Drawer
        open={userCreateOpen}
        onClose={() => setUserCreateOpen(false)}
        title="Create Operator User"
        subtitle="Argon2id credentials · RBAC enforced on every endpoint"
        width="max-w-md"
        footer={
          <>
            <Button variant="secondary" onClick={() => setUserCreateOpen(false)}>
              Cancel
            </Button>
            <Button variant="primary" onClick={handleCreateUser} disabled={userSaving}>
              {userSaving ? 'Creating…' : 'Create User'}
            </Button>
          </>
        }
      >
        <form onSubmit={handleCreateUser} className="space-y-4">
          <Field label="Username" hint="3..64 chars" required>
            <Input
              value={newUsername}
              onChange={(e) => setNewUsername(e.target.value)}
              placeholder="alice.ops"
              className="mono"
              required
            />
          </Field>
          <Field label="Initial Password" hint="Min 12 characters" required>
            <Input
              type="password"
              value={newUserPassword}
              onChange={(e) => setNewUserPassword(e.target.value)}
              placeholder="TemporaryStrongPass!2026"
              minLength={12}
              required
            />
          </Field>
          <Field label="RBAC Role" required>
            <Select value={newUserRole} onChange={(e) => setNewUserRole(e.target.value)} className="w-full">
              {roles.map((r) => (
                <option key={r.id} value={r.id}>
                  {r.name} ({r.id})
                </option>
              ))}
            </Select>
          </Field>
          <label className="flex items-center gap-2 text-xs font-medium cursor-pointer">
            <Switch checked={newUserForceChange} onChange={setNewUserForceChange} />
            Require password change on first login
          </label>
        </form>
      </Drawer>

      {/* EDIT USER DRAWER */}
      <Drawer
        open={!!editUser}
        onClose={() => setEditUser(null)}
        title={`Edit User: ${editUser?.username ?? ''}`}
        subtitle={editUser?.id}
        width="max-w-md"
        footer={
          <>
            <Button variant="secondary" onClick={() => setEditUser(null)}>
              Cancel
            </Button>
            <Button variant="primary" onClick={handleUpdateUser} disabled={userSaving}>
              {userSaving ? 'Saving…' : 'Save Changes'}
            </Button>
          </>
        }
      >
        <form onSubmit={handleUpdateUser} className="space-y-4">
          <Field label="Assigned Role" required>
            <Select value={editUserRole} onChange={(e) => setEditUserRole(e.target.value)} className="w-full">
              {roles.map((r) => (
                <option key={r.id} value={r.id}>
                  {r.name} ({r.id})
                </option>
              ))}
            </Select>
          </Field>
          <label className="flex items-center gap-2 text-xs font-medium cursor-pointer">
            <Switch checked={editUserDisabled} onChange={setEditUserDisabled} />
            Disable account (immediately revokes all active sessions)
          </label>
        </form>
      </Drawer>

      {/* RESET USER PASSWORD DRAWER */}
      <Drawer
        open={!!resetUser}
        onClose={() => setResetUser(null)}
        title={`Reset Password: ${resetUser?.username ?? ''}`}
        subtitle="All active sessions for this user will be immediately revoked"
        width="max-w-md"
        footer={
          <>
            <Button variant="secondary" onClick={() => setResetUser(null)}>
              Cancel
            </Button>
            <Button variant="primary" onClick={handleResetUserPassword} disabled={userSaving}>
              {userSaving ? 'Resetting…' : 'Reset Password'}
            </Button>
          </>
        }
      >
        <form onSubmit={handleResetUserPassword} className="space-y-4">
          <Field label="New Temporary Password" hint="Min 12 characters" required>
            <Input
              type="password"
              value={resetPassword}
              onChange={(e) => setResetPassword(e.target.value)}
              minLength={12}
              required
            />
          </Field>
          <label className="flex items-center gap-2 text-xs font-medium cursor-pointer">
            <Switch checked={resetForceChange} onChange={setResetForceChange} />
            Force user to change password on next login
          </label>
        </form>
      </Drawer>

      {/* CREATE / EDIT / INSPECT ROLE DRAWER */}
      <Drawer
        open={roleDrawerOpen}
        onClose={() => setRoleDrawerOpen(false)}
        title={
          roleReadOnly
            ? `Role Permissions: ${editingRole?.name ?? ''}`
            : editingRole
              ? `Edit Role: ${editingRole.name}`
              : 'Create Custom RBAC Role'
        }
        subtitle={roleReadOnly ? 'Built-in role (read-only)' : 'Select exact permissions granted to this role'}
        width="max-w-2xl"
        footer={
          roleReadOnly ? (
            <Button variant="secondary" onClick={() => setRoleDrawerOpen(false)}>
              Close
            </Button>
          ) : (
            <>
              <Button variant="secondary" onClick={() => setRoleDrawerOpen(false)}>
                Cancel
              </Button>
              <Button variant="primary" onClick={handleSaveRole} disabled={roleSaving || rolePerms.length === 0}>
                {roleSaving ? 'Saving…' : editingRole ? 'Save Role' : 'Create Role'}
              </Button>
            </>
          )
        }
      >
        <form onSubmit={handleSaveRole} className="space-y-4">
          <div className="grid grid-cols-2 gap-3.5">
            <Field label="Role ID" hint={editingRole ? 'Immutable' : 'Optional slug'}>
              <Input
                value={roleID}
                onChange={(e) => setRoleID(e.target.value)}
                disabled={!!editingRole || roleReadOnly}
                placeholder="release-auditor"
                className="mono"
              />
            </Field>
            <Field label="Display Name" required>
              <Input
                value={roleName}
                onChange={(e) => setRoleName(e.target.value)}
                disabled={roleReadOnly}
                placeholder="Release Auditor"
                required
              />
            </Field>
          </div>

          <Field label="Description">
            <Input
              value={roleDesc}
              onChange={(e) => setRoleDesc(e.target.value)}
              disabled={roleReadOnly}
              placeholder="Can inspect routes/releases and perform emergency rollbacks"
            />
          </Field>

          <div className="space-y-3">
            <div className="flex items-center justify-between">
              <span className="text-xs font-semibold text-[#24292E] dark:text-[#F0F2F5]">Permission Matrix</span>
              <Badge tone="neutral" className="mono">
                {rolePerms.includes('*') ? 'ALL (*)' : `${rolePerms.length} selected`}
              </Badge>
            </div>

            {groupedPermissions.map(([group, specs]) => {
              const isAllWildcard = rolePerms.includes('*');
              return (
                <div
                  key={group}
                  className="rounded border border-[#DCE1E7] bg-[#F4F5F5] p-3 dark:border-[#2C3235] dark:bg-[#141619]"
                >
                  <div className="mb-2 flex items-center justify-between">
                    <span className="text-[11px] font-semibold uppercase tracking-wider text-[#FF9830]">{group}</span>
                    {!roleReadOnly && !isAllWildcard && (
                      <div className="flex items-center gap-2 text-[11px]">
                        <button
                          type="button"
                          onClick={() => setGroupPerms(specs, true)}
                          className="text-[#5794F2] hover:underline cursor-pointer"
                        >
                          Select all
                        </button>
                        <button
                          type="button"
                          onClick={() => setGroupPerms(specs, false)}
                          className="text-[#8E95A5] hover:underline cursor-pointer"
                        >
                          Clear
                        </button>
                      </div>
                    )}
                  </div>
                  <div className="grid grid-cols-1 gap-1.5 sm:grid-cols-2">
                    {specs.map((spec) => {
                      const checked = isAllWildcard || rolePerms.includes(spec.key);
                      return (
                        <label
                          key={spec.key}
                          className={cn(
                            'flex items-start gap-2 rounded border px-2.5 py-2 text-xs transition-colors',
                            checked
                              ? 'border-[#3871DC]/40 bg-[#3871DC]/10 dark:border-[#5794F2]/40 dark:bg-[#3871DC]/15'
                              : 'border-[#DCE1E7] bg-white dark:border-[#2C3235] dark:bg-[#181B1F]',
                            roleReadOnly ? 'cursor-default' : 'cursor-pointer',
                          )}
                        >
                          <input
                            type="checkbox"
                            checked={checked}
                            disabled={roleReadOnly || isAllWildcard}
                            onChange={() => togglePerm(spec.key)}
                            className="mt-0.5 accent-[#3871DC]"
                          />
                          <div className="min-w-0">
                            <div className="mono font-medium text-[#24292E] dark:text-[#F0F2F5]">{spec.key}</div>
                            <div className="text-[11px] text-slate-500 dark:text-[#8E95A5]">{spec.description}</div>
                          </div>
                        </label>
                      );
                    })}
                  </div>
                </div>
              );
            })}
          </div>
        </form>
      </Drawer>

      {/* ISSUE TOKEN DRAWER */}
      <Drawer
        open={tokenDrawerOpen}
        onClose={() => setTokenDrawerOpen(false)}
        title="Issue API Token"
        subtitle="Opaque SHA-256 hashed token stored in SQLite"
        width="max-w-md"
        footer={
          <>
            <Button variant="secondary" onClick={() => setTokenDrawerOpen(false)}>
              Cancel
            </Button>
            <Button variant="primary" onClick={handleCreateToken} disabled={tokenSaving || !tokenName.trim()}>
              {tokenSaving ? 'Issuing…' : 'Issue Token'}
            </Button>
          </>
        }
      >
        <form onSubmit={handleCreateToken} className="space-y-4">
          <Field label="Token Name" required>
            <Input
              value={tokenName}
              onChange={(e) => setTokenName(e.target.value)}
              placeholder="edge-gw-prod-eu"
              required
            />
          </Field>
          <Field label="Scope" required>
            <Select
              value={tokenScope}
              onChange={(e) => setTokenScope(e.target.value as 'sync' | 'admin')}
              className="w-full"
            >
              <option value="sync">sync — Dataplane Spec v5 pull &amp; report only</option>
              <option value="admin">admin — Full Control Plane automation access</option>
            </Select>
          </Field>
          <Field label="Expiration (days)" hint="0 = no expiration">
            <Input
              type="number"
              min={0}
              max={3650}
              value={tokenExpiresDays}
              onChange={(e) => setTokenExpiresDays(e.target.value)}
            />
          </Field>
        </form>
      </Drawer>

      <ConfirmDialog
        open={!!deleteUserTarget}
        title="Delete user account?"
        message={`User "${deleteUserTarget?.username}" and all their active sessions will be permanently deleted.`}
        confirmLabel="Delete User"
        onCancel={() => setDeleteUserTarget(null)}
        onConfirm={() => void handleDeleteUser()}
      />

      <ConfirmDialog
        open={!!deleteRoleTarget}
        title="Delete custom role?"
        message={`Role "${deleteRoleTarget?.name}" (${deleteRoleTarget?.id}) cannot be deleted while assigned to any user.`}
        confirmLabel="Delete Role"
        onCancel={() => setDeleteRoleTarget(null)}
        onConfirm={() => void handleDeleteRole()}
      />

      <ConfirmDialog
        open={!!revokeTarget}
        title="Revoke API token?"
        message={`Token "${revokeTarget?.name}" (${revokeTarget?.token_prefix}…) will immediately stop working on all clients.`}
        confirmLabel="Revoke Token"
        onCancel={() => setRevokeTarget(null)}
        onConfirm={() => void handleRevokeToken()}
      />
    </div>
  );
}
