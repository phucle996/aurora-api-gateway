import React, { createContext, useCallback, useContext, useEffect, useState } from 'react';
import { apiRequest, setUnauthorizedHandler } from '@/api/client';
import type { LoginResponse, Principal } from '@/api/types';

interface AuthContextValue {
  principal: Principal | null;
  loading: boolean;
  can: (perm: string) => boolean;
  login: (username: string, password: string) => Promise<void>;
  logout: () => Promise<void>;
  refresh: () => Promise<void>;
}

const AuthContext = createContext<AuthContextValue | null>(null);

export function AuthProvider({ children }: { children: React.ReactNode }) {
  const [principal, setPrincipal] = useState<Principal | null>(null);
  const [loading, setLoading] = useState(true);

  const refresh = useCallback(async () => {
    try {
      const p = await apiRequest<Principal>('/api/v1/auth/me', { skipAuthRedirect: true });
      setPrincipal(p);
    } catch {
      setPrincipal(null);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    setUnauthorizedHandler(() => {
      setPrincipal(null);
    });
    void refresh();
  }, [refresh]);

  const login = useCallback(async (username: string, password: string) => {
    const res = await apiRequest<LoginResponse>('/api/v1/auth/login', {
      method: 'POST',
      body: { username, password },
      skipAuthRedirect: true,
    });
    setPrincipal(res.principal);
  }, []);

  const logout = useCallback(async () => {
    try {
      await apiRequest('/api/v1/auth/logout', { method: 'POST', skipAuthRedirect: true });
    } catch {
      // Ignore logout errors if already expired
    }
    setPrincipal(null);
  }, []);

  const can = useCallback(
    (perm: string) => {
      if (!perm) return true;
      const perms = principal?.permissions ?? [];
      return perms.includes('*') || perms.includes(perm);
    },
    [principal],
  );

  return (
    <AuthContext.Provider value={{ principal, loading, can, login, logout, refresh }}>
      {children}
    </AuthContext.Provider>
  );
}

export function useAuth(): AuthContextValue {
  const ctx = useContext(AuthContext);
  if (!ctx) throw new Error('useAuth must be used inside AuthProvider');
  return ctx;
}
