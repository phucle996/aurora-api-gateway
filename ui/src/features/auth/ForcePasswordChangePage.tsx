import React, { useState } from 'react';
import { toast } from 'sonner';
import { KeyRound, LogOut, ShieldAlert } from 'lucide-react';
import { useAuth } from './AuthContext';
import { apiRequest, formatError } from '@/api/client';
import { Button } from '@/components/ui';

const gfInputClass =
  'w-full rounded border border-[#2C3235] bg-[#111217] px-3 py-2 text-[13px] text-[#F0F2F5] placeholder:text-[#6E7687] focus:border-[#5794F2] focus:outline-none focus:ring-2 focus:ring-[#5794F2]/25';

export function ForcePasswordChangePage() {
  const { principal, refresh, logout } = useAuth();
  const [currentPassword, setCurrentPassword] = useState('');
  const [newPassword, setNewPassword] = useState('');
  const [confirmPassword, setConfirmPassword] = useState('');
  const [busy, setBusy] = useState(false);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (newPassword.length < 12) {
      toast.error('New password must be at least 12 characters');
      return;
    }
    if (newPassword !== confirmPassword) {
      toast.error('Password confirmation does not match');
      return;
    }

    setBusy(true);
    try {
      await apiRequest('/api/v1/auth/password', {
        method: 'POST',
        body: {
          current_password: currentPassword,
          new_password: newPassword,
        },
      });
      toast.success('Password updated — welcome to Aurora Control Plane');
      await refresh();
    } catch (err) {
      toast.error(formatError(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="relative flex min-h-full items-center justify-center overflow-hidden bg-[#111217] px-4 py-12">
      <div className="pointer-events-none absolute inset-0 bg-[radial-gradient(ellipse_at_top,_rgba(255,152,48,0.12),_transparent_50%),radial-gradient(ellipse_at_bottom_right,_rgba(56,113,220,0.08),_transparent_50%)]" />

      <div className="relative w-full max-w-[420px]">
        <div className="mb-6 flex flex-col items-center text-center">
          <div className="mb-3.5 flex h-11 w-11 items-center justify-center rounded-md border border-[#FF9830]/35 bg-[#181B1F]">
            <KeyRound className="h-5 w-5 text-[#FF9830]" />
          </div>
          <h1 className="text-[20px] font-semibold tracking-tight text-[#F0F2F5]">
            Update your password
          </h1>
          <p className="mt-1 text-xs text-[#8E95A5]">
            Signed in as <span className="mono text-[#FF9830]">{principal?.username ?? 'admin'}</span>
          </p>
        </div>

        <div className="overflow-hidden rounded-md border border-[#2C3235] bg-[#181B1F] shadow-2xl">
          <div className="h-[3px] w-full bg-gradient-to-r from-[#FF780A] via-[#FF9830] to-[#3871DC]" />
          <div className="p-6">
            <div className="mb-5 flex items-start gap-2.5 rounded border border-[#FF9830]/30 bg-[#FF9830]/10 p-3 text-xs text-[#FFD19A]">
              <ShieldAlert className="mt-0.5 h-4 w-4 shrink-0 text-[#FF9830]" />
              <span>
                You are using the default seeded password. Choose a strong password (at least 12 characters) to unlock
                the Control Plane.
              </span>
            </div>

            <form onSubmit={handleSubmit} className="space-y-4">
              <div className="space-y-1.5">
                <label className="text-xs font-medium text-[#CCCCDC]">Current password</label>
                <input
                  type="password"
                  value={currentPassword}
                  onChange={(e) => setCurrentPassword(e.target.value)}
                  autoComplete="current-password"
                  placeholder="admin"
                  required
                  className={gfInputClass}
                />
              </div>

              <div className="space-y-1.5">
                <div className="flex items-baseline justify-between">
                  <label className="text-xs font-medium text-[#CCCCDC]">New password</label>
                  <span className="text-[11px] text-[#6E7687]">Min 12 characters</span>
                </div>
                <input
                  type="password"
                  value={newPassword}
                  onChange={(e) => setNewPassword(e.target.value)}
                  autoComplete="new-password"
                  placeholder="••••••••••••"
                  minLength={12}
                  required
                  className={gfInputClass}
                />
              </div>

              <div className="space-y-1.5">
                <label className="text-xs font-medium text-[#CCCCDC]">Confirm new password</label>
                <input
                  type="password"
                  value={confirmPassword}
                  onChange={(e) => setConfirmPassword(e.target.value)}
                  autoComplete="new-password"
                  placeholder="••••••••••••"
                  minLength={12}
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
                {busy ? 'Saving…' : 'Submit'}
              </Button>
            </form>

            <div className="mt-4 flex justify-center">
              <button
                type="button"
                onClick={() => void logout()}
                className="inline-flex items-center gap-1.5 text-xs text-[#8E95A5] hover:text-[#F0F2F5] cursor-pointer"
              >
                <LogOut className="h-3.5 w-3.5" /> Sign out
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
