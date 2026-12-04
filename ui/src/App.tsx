import { useEffect, useState } from 'react';
import { BrowserRouter, Navigate, Route, Routes } from 'react-router-dom';
import { Toaster } from 'sonner';
import { AuthProvider, useAuth } from '@/features/auth/AuthContext';
import { LoginPage } from '@/features/auth/LoginPage';
import { ForcePasswordChangePage } from '@/features/auth/ForcePasswordChangePage';
import { AccessPage } from '@/features/auth/AccessPage';
import { AppShell } from '@/components/AppShell';
import { OverviewPage } from '@/features/overview/OverviewPage';
import { RoutesPage } from '@/features/routes/RoutesPage';
import { ListenersPage } from '@/features/listeners/ListenersPage';
import { UpstreamsPage } from '@/features/upstreams/UpstreamsPage';
import { PluginsPage } from '@/features/plugins/PluginsPage';
import { ETPsPage } from '@/features/etps/ETPsPage';
import { SSLsPage } from '@/features/ssls/SSLsPage';
import { ReleasesPage } from '@/features/releases/ReleasesPage';
import { ChangesPage } from '@/features/changes/ChangesPage';
import { ConfigOpsPage } from '@/features/operations/ConfigOpsPage';
import { BackupPage } from '@/features/operations/BackupPage';
import { AuditLogsPage } from '@/features/operations/AuditLogsPage';
import { MetricsPage } from '@/features/observability/MetricsPage';
import { LogsPage } from '@/features/observability/LogsPage';
import { TracingPage } from '@/features/observability/TracingPage';
import { ConnectionsPage } from '@/features/observability/ConnectionsPage';

function AppRoutes() {
  const { principal, loading } = useAuth();

  if (loading) {
    return (
      <div className="flex h-full items-center justify-center bg-[#111217] text-xs text-[#8E95A5]">
        Connecting to Aurora Control Plane…
      </div>
    );
  }

  if (!principal) {
    return <LoginPage />;
  }

  if (principal.must_change_password) {
    return <ForcePasswordChangePage />;
  }

  return (
    <AppShell>
      <Routes>
        <Route path="/" element={<OverviewPage />} />
        <Route path="/routes" element={<RoutesPage />} />
        <Route path="/listeners" element={<ListenersPage />} />
        <Route path="/upstreams" element={<UpstreamsPage />} />
        <Route path="/plugins" element={<PluginsPage />} />
        <Route path="/etps" element={<ETPsPage />} />
        <Route path="/ssls" element={<SSLsPage />} />
        <Route path="/observability/metrics" element={<MetricsPage />} />
        <Route path="/observability/logs" element={<LogsPage />} />
        <Route path="/observability/tracing" element={<TracingPage />} />
        <Route path="/observability/connections" element={<ConnectionsPage />} />
        <Route path="/changes" element={<ChangesPage />} />
        <Route path="/releases" element={<ReleasesPage />} />
        <Route path="/config" element={<ConfigOpsPage />} />
        <Route path="/backup" element={<BackupPage />} />
        <Route path="/audit" element={<AuditLogsPage />} />
        <Route path="/access" element={<AccessPage />} />
        <Route path="*" element={<Navigate to="/" replace />} />
      </Routes>
    </AppShell>
  );
}

function ThemedToaster() {
  const [theme, setTheme] = useState<'dark' | 'light'>(() => {
    const saved = localStorage.getItem('aurora_theme');
    const isDark = saved ? saved === 'dark' : true;
    document.documentElement.classList.toggle('dark', isDark);
    document.documentElement.style.colorScheme = isDark ? 'dark' : 'light';
    return isDark ? 'dark' : 'light';
  });

  useEffect(() => {
    const root = document.documentElement;
    const sync = () => setTheme(root.classList.contains('dark') ? 'dark' : 'light');
    const obs = new MutationObserver(sync);
    obs.observe(root, { attributes: true, attributeFilter: ['class'] });
    return () => obs.disconnect();
  }, []);

  return (
    <Toaster
      theme={theme}
      richColors
      position="top-right"
      toastOptions={{
        classNames: {
          toast: 'aurora-toast',
        },
      }}
    />
  );
}

export function App() {
  return (
    <BrowserRouter>
      <AuthProvider>
        <AppRoutes />
        <ThemedToaster />
      </AuthProvider>
    </BrowserRouter>
  );
}
