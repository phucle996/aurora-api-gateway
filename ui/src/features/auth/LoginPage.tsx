import React, { useState } from 'react';
import { toast } from 'sonner';
import { ArrowRight, Shield } from 'lucide-react';
import { useAuth } from './AuthContext';
import { formatError } from '@/api/client';
import { Button } from '@/components/ui';

const gfInputClass =
  'w-full rounded border border-[#2C3235] bg-[#111217] px-3 py-2 text-[13px] text-[#F0F2F5] placeholder:text-[#6E7687] focus:border-[#5794F2] focus:outline-none focus:ring-2 focus:ring-[#5794F2]/25';

export function LoginPage() {
  const { login } = useAuth();
  const [username, setUsername] = useState('admin');
  const [password, setPassword] = useState('');
  const [busy, setBusy] = useState(false);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    try {
      await login(username.trim(), password);
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="relative flex min-h-full items-center justify-center overflow-hidden bg-[#111217] px-4 py-12">
      {/* Subtle Grafana dark ember/blue atmospheric gradient */}
      <div className="pointer-events-none absolute inset-0 bg-[radial-gradient(ellipse_at_top,_rgba(255,120,10,0.10),_transparent_50%),radial-gradient(ellipse_at_bottom_right,_rgba(56,113,220,0.10),_transparent_50%)]" />

      <div className="relative w-full max-w-[400px]">
        <div className="mb-6 flex flex-col items-center text-center">
          <img src="/aurora.svg" alt="Aurora" className="mb-3.5 h-11 w-11 rounded-md shadow-lg" />
          <h1 className="text-[22px] font-semibold tracking-tight text-[#F0F2F5]">
            Welcome to Aurora
          </h1>
          <p className="mt-1 text-xs text-[#8E95A5]">
            API Gateway Control Plane · Spec v5 Authority
          </p>
        </div>

        <div className="overflow-hidden rounded-md border border-[#2C3235] bg-[#181B1F] shadow-2xl">
          <div className="h-[3px] w-full bg-gradient-to-r from-[#FF780A] via-[#FF9830] to-[#3871DC]" />
          <div className="p-6">
            <form onSubmit={handleSubmit} className="space-y-4">
              <div className="space-y-1.5">
                <label className="text-xs font-medium text-[#CCCCDC]">Username</label>
                <input
                  value={username}
                  onChange={(e) => setUsername(e.target.value)}
                  autoComplete="username"
                  placeholder="admin"
                  required
                  className={gfInputClass}
                />
              </div>

              <div className="space-y-1.5">
                <label className="text-xs font-medium text-[#CCCCDC]">Password</label>
                <input
                  type="password"
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                  autoComplete="current-password"
                  placeholder="password"
                  required
                  className={gfInputClass}
                />
              </div>

              <Button
                type="submit"
                variant="primary"
                disabled={busy}
                className="w-full py-2 mt-1 bg-[#3871DC] text-white hover:bg-[#5794F2] font-medium"
              >
                {busy ? 'Logging in…' : 'Log in'}
                <ArrowRight className="h-4 w-4" />
              </Button>
            </form>

            <div className="mt-5 flex items-center gap-2 rounded border border-[#2C3235] bg-[#141619] px-3 py-2 text-[11px] text-[#8E95A5]">
              <Shield className="h-3.5 w-3.5 shrink-0 text-[#FF9830]" />
              <span>HttpOnly SameSite=Strict session · Argon2id</span>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
