import React, { useEffect, useState } from 'react';
import { NavLink, useLocation, useNavigate } from 'react-router-dom';
import {
  LayoutDashboard,
  Waypoints,
  Radio,
  Server,
  Blocks,
  Cable,
  ShieldCheck,
  History,
  GitPullRequest,
  FileCode2,
  HardDriveDownload,
  ScrollText,
  KeyRound,
  Sun,
  Moon,
  LogOut,
  Activity,
  BarChart3,
  FileSearch,
  GitBranch,
  PlugZap,
  Menu,
  X,
} from 'lucide-react';
import { useAuth } from '@/features/auth/AuthContext';
import { apiRequest } from '@/api/client';
import type { SyncStatus } from '@/api/types';
import { cn } from './ui';

interface NavGroup {
  label: string;
  items: Array<{
    to: string;
    label: string;
    perm?: string;
    icon: React.ComponentType<{ className?: string }>;
  }>;
}

const navGroups: NavGroup[] = [
  {
    label: 'Home',
    items: [{ to: '/', label: 'Dashboard', icon: LayoutDashboard }],
  },
  {
    label: 'Gateway Mesh',
    items: [
      { to: '/routes', label: 'Routes', perm: 'routes:read', icon: Waypoints },
      { to: '/listeners', label: 'Listeners', perm: 'listeners:read', icon: Radio },
      { to: '/upstreams', label: 'Upstreams', perm: 'upstreams:read', icon: Server },
      { to: '/plugins', label: 'Plugins', perm: 'plugins:read', icon: Blocks },
      { to: '/etps', label: 'ETP Transports', perm: 'etps:read', icon: Cable },
      { to: '/ssls', label: 'SSL / mTLS', perm: 'ssls:read', icon: ShieldCheck },
    ],
  },
  {
    label: 'Observability',
    items: [
      { to: '/observability/metrics', label: 'Metrics', perm: 'obs:metrics:read', icon: BarChart3 },
      { to: '/observability/logs', label: 'Logs', perm: 'obs:logs:read', icon: FileSearch },
      { to: '/observability/tracing', label: 'Tracing', perm: 'obs:traces:read', icon: GitBranch },
      { to: '/observability/connections', label: 'Connections', perm: 'obs:connections:read', icon: PlugZap },
    ],
  },
  {
    label: 'Administration',
    items: [
      { to: '/changes', label: 'Change Requests', perm: 'pr:read', icon: GitPullRequest },
      { to: '/releases', label: 'Spec v5 Releases', perm: 'releases:read', icon: History },
      { to: '/config', label: 'Declarative Config', perm: 'config:read', icon: FileCode2 },
      { to: '/backup', label: 'Backup & Restore', perm: 'backup:read', icon: HardDriveDownload },
      { to: '/audit', label: 'Audit Logs', perm: 'audit:read', icon: ScrollText },
      { to: '/access', label: 'Users & Access', icon: KeyRound },
    ],
  },
];

const routeTitles: Record<string, string> = {
  '/': 'Dashboard',
  '/routes': 'Routes',
  '/listeners': 'Listeners',
  '/upstreams': 'Upstreams',
  '/plugins': 'Plugins',
  '/etps': 'ETP Transports',
  '/ssls': 'SSL / mTLS',
  '/observability/metrics': 'Observability / Metrics',
  '/observability/logs': 'Observability / Logs',
  '/observability/tracing': 'Observability / Tracing',
  '/observability/connections': 'Observability / Connections',
  '/changes': 'Change Requests',
  '/releases': 'Spec v5 Releases',
  '/config': 'Declarative Config',
  '/backup': 'Backup & Restore',
  '/audit': 'Audit Logs',
  '/access': 'Users & Access',
};

export function AppShell({ children }: { children: React.ReactNode }) {
  const { principal, can, logout } = useAuth();
  const location = useLocation();
  const navigate = useNavigate();
  const [mobileOpen, setMobileOpen] = useState(false);
  /* Grafana-style dark operational console by default */
  const [dark, setDark] = useState<boolean>(() => {
    const saved = localStorage.getItem('aurora_theme');
    if (saved) return saved === 'dark';
    return true;
  });
  const [genInfo, setGenInfo] = useState<{ gen: number; digest: string } | null>(null);

  useEffect(() => {
    document.documentElement.classList.toggle('dark', dark);
    document.documentElement.style.colorScheme = dark ? 'dark' : 'light';
    localStorage.setItem('aurora_theme', dark ? 'dark' : 'light');
  }, [dark]);

  useEffect(() => {
    let active = true;
    const poll = () => {
      apiRequest<SyncStatus>('/api/v1/sync/status', { skipAuthRedirect: true })
        .then((res) => {
          if (active && res.active_release) {
            setGenInfo({
              gen: res.active_release.generation,
              digest: (res.active_release.hash ?? '').slice(0, 10),
            });
          }
        })
        .catch(() => {});
    };
    poll();
    const timer = window.setInterval(poll, 12_000);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [location.pathname]);

  const pageLabel = routeTitles[location.pathname] ?? 'Console';

  const sidebarContent = (
    <div className="flex h-full flex-col bg-[#141619] text-[#CCCCDC] select-none border-r border-[#2C3235]">
      {/* Brand Header with subtle Grafana ember top accent */}
      <div className="h-[2px] w-full bg-gradient-to-r from-[#FF780A] via-[#FF9830] to-[#3871DC]" />
      <div className="flex h-12 items-center justify-between border-b border-[#2C3235] px-3.5">
        <button
          type="button"
          onClick={() => navigate('/')}
          className="flex items-center gap-2.5 text-left cursor-pointer"
        >
          <img src="/aurora.svg" alt="Aurora" className="h-6 w-6 rounded" />
          <div className="leading-none">
            <div className="flex items-center gap-1.5 text-[14px] font-semibold tracking-tight text-[#F0F2F5]">
              Aurora
              <span className="rounded bg-[#FF780A]/15 px-1.5 py-0.5 text-[10px] font-semibold text-[#FF9830] ring-1 ring-[#FF780A]/30">
                v5
              </span>
            </div>
            <div className="mt-0.5 text-[10px] text-[#8E95A5]">Control Plane</div>
          </div>
        </button>
        <button
          type="button"
          onClick={() => setMobileOpen(false)}
          className="rounded p-1 text-[#8E95A5] hover:bg-[#22252B] hover:text-white lg:hidden cursor-pointer"
        >
          <X className="h-4 w-4" />
        </button>
      </div>

      {/* Navigation */}
      <nav className="flex-1 overflow-y-auto px-2.5 py-3 space-y-4">
        {navGroups.map((group) => {
          const visibleItems = group.items.filter(
            (item) =>
              !item.perm ||
              can(item.perm) ||
              (item.to === '/changes' && can('spec:write')),
          );
          if (visibleItems.length === 0) return null;
          return (
            <div key={group.label}>
              <div className="px-2 pb-1 text-[10px] font-semibold tracking-[0.08em] text-[#6E7687] uppercase">
                {group.label}
              </div>
              <div className="space-y-0.5">
                {visibleItems.map((item) => {
                  const Icon = item.icon;
                  return (
                    <NavLink
                      key={item.to}
                      to={item.to}
                      end={item.to === '/'}
                      onClick={() => setMobileOpen(false)}
                      className={({ isActive }) =>
                        cn(
                          'group relative flex items-center gap-2.5 rounded px-2.5 py-1.5 text-[13px] font-medium transition-colors',
                          isActive
                            ? 'bg-[#22252B] text-[#F0F2F5]'
                            : 'text-[#8E95A5] hover:bg-[#1E2228] hover:text-[#CCCCDC]',
                        )
                      }
                    >
                      {({ isActive }) => (
                        <>
                          {isActive && (
                            <span className="absolute left-0 top-1 bottom-1 w-[3px] rounded-r bg-gradient-to-b from-[#FF9830] to-[#FF780A]" />
                          )}
                          <Icon
                            className={cn(
                              'h-4 w-4 shrink-0',
                              isActive ? 'text-[#FF9830]' : 'text-[#6E7687] group-hover:text-[#CCCCDC]',
                            )}
                          />
                          <span>{item.label}</span>
                        </>
                      )}
                    </NavLink>
                  );
                })}
              </div>
            </div>
          );
        })}
      </nav>

      {/* Principal Footer */}
      <div className="border-t border-[#2C3235] p-2.5">
        <div className="flex items-center justify-between gap-2 rounded bg-[#181B1F] px-2.5 py-2 ring-1 ring-[#2C3235]">
          <div className="min-w-0">
            <div className="truncate text-xs font-medium text-[#F0F2F5]">
              {principal?.username || principal?.name || principal?.id || 'admin'}
            </div>
            <div className="flex items-center gap-1.5 text-[11px] text-[#8E95A5]">
              <span className="h-1.5 w-1.5 rounded-full bg-[#73BF69]" />
              <span className="mono">{principal?.role || principal?.scope || 'admin'}</span>
            </div>
          </div>
          <button
            type="button"
            title="Sign out"
            onClick={() => void logout()}
            className="rounded p-1.5 text-[#8E95A5] hover:bg-[#22252B] hover:text-[#FF6B7B] cursor-pointer"
          >
            <LogOut className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>
  );

  return (
    <div className="flex h-full w-full overflow-hidden">
      <aside className="hidden w-[232px] shrink-0 lg:block">{sidebarContent}</aside>

      {mobileOpen && (
        <div className="fixed inset-0 z-50 flex lg:hidden">
          <div className="w-60 shadow-2xl">{sidebarContent}</div>
          <div className="flex-1 bg-black/60" onClick={() => setMobileOpen(false)} />
        </div>
      )}

      <div className="flex min-w-0 flex-1 flex-col overflow-hidden">
        {/* Compact 48px Grafana topbar */}
        <header className="flex h-12 shrink-0 items-center justify-between border-b border-[#DCE1E7] bg-white px-4 lg:px-6 dark:border-[#2C3235] dark:bg-[#141619]">
          <div className="flex items-center gap-2.5">
            <button
              type="button"
              onClick={() => setMobileOpen(true)}
              className="rounded p-1 text-slate-500 hover:bg-slate-100 lg:hidden dark:text-[#8E95A5] dark:hover:bg-[#22252B] cursor-pointer"
            >
              <Menu className="h-4 w-4" />
            </button>
            <div className="flex items-center gap-1.5 text-xs">
              <span className="text-slate-400 dark:text-[#6E7687]">Aurora</span>
              <span className="text-slate-300 dark:text-[#343942]">/</span>
              <span className="font-medium text-[#24292E] dark:text-[#F0F2F5]">{pageLabel}</span>
            </div>
          </div>

          <div className="flex items-center gap-2">
            {genInfo && (
              <button
                type="button"
                onClick={() => navigate('/releases')}
                className="hidden sm:inline-flex items-center gap-2 rounded border border-[#DCE1E7] bg-[#F4F5F5] px-2.5 py-1 text-xs font-medium text-[#24292E] hover:border-[#3871DC] transition-colors cursor-pointer dark:border-[#2C3235] dark:bg-[#181B1F] dark:text-[#CCCCDC] dark:hover:border-[#5794F2]"
              >
                <Activity className="h-3.5 w-3.5 text-[#73BF69]" />
                <span className="mono text-[#FF780A] dark:text-[#FF9830]">Gen #{genInfo.gen}</span>
                <span className="text-slate-300 dark:text-[#343942]">|</span>
                <span className="mono text-[11px] text-slate-500 dark:text-[#8E95A5]">{genInfo.digest}</span>
              </button>
            )}

            <button
              type="button"
              onClick={() => setDark((d) => !d)}
              title={dark ? 'Switch to light theme' : 'Switch to dark theme'}
              className="rounded border border-transparent p-1.5 text-slate-500 hover:bg-slate-100 hover:text-slate-900 dark:text-[#8E95A5] dark:hover:bg-[#22252B] dark:hover:text-[#F0F2F5] cursor-pointer"
            >
              {dark ? <Sun className="h-4 w-4" /> : <Moon className="h-4 w-4" />}
            </button>
          </div>
        </header>

        <main className="flex-1 overflow-y-auto px-4 py-5 lg:px-6">
          <div className="mx-auto max-w-[1440px]">{children}</div>
        </main>
      </div>
    </div>
  );
}
