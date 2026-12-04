import React, { useEffect, useRef, useState } from 'react';
import { X, ChevronLeft, ChevronRight, AlertTriangle } from 'lucide-react';

export function cn(...classes: Array<string | false | null | undefined>): string {
  return classes.filter(Boolean).join(' ');
}

type BadgeTone = 'neutral' | 'teal' | 'cyan' | 'indigo' | 'emerald' | 'amber' | 'violet' | 'rose';

/* Authentic Grafana operational threshold badge palette */
const badgeTones: Record<BadgeTone, string> = {
  neutral:
    'bg-slate-100 text-slate-700 ring-slate-200 dark:bg-[#22252B] dark:text-[#CCCCDC] dark:ring-[#343942]',
  teal:
    'bg-orange-50 text-orange-700 ring-orange-200 dark:bg-[#FF780A]/12 dark:text-[#FF9830] dark:ring-[#FF780A]/30',
  cyan:
    'bg-blue-50 text-blue-700 ring-blue-200 dark:bg-[#5794F2]/12 dark:text-[#6E9FFF] dark:ring-[#5794F2]/30',
  indigo:
    'bg-blue-50 text-blue-700 ring-blue-200 dark:bg-[#5794F2]/12 dark:text-[#73A7FF] dark:ring-[#5794F2]/30',
  emerald:
    'bg-emerald-50 text-emerald-700 ring-emerald-200 dark:bg-[#73BF69]/12 dark:text-[#73BF69] dark:ring-[#73BF69]/30',
  amber:
    'bg-amber-50 text-amber-800 ring-amber-200 dark:bg-[#FF9830]/12 dark:text-[#FF9830] dark:ring-[#FF9830]/30',
  violet:
    'bg-purple-50 text-purple-700 ring-purple-200 dark:bg-[#B877D9]/12 dark:text-[#CA95E5] dark:ring-[#B877D9]/30',
  rose:
    'bg-rose-50 text-rose-700 ring-rose-200 dark:bg-[#F2495C]/12 dark:text-[#FF6B7B] dark:ring-[#F2495C]/30',
};

export function Badge({
  children,
  tone = 'neutral',
  className,
}: {
  children: React.ReactNode;
  tone?: BadgeTone;
  className?: string;
}) {
  return (
    <span
      className={cn(
        'inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] font-medium ring-1 ring-inset',
        badgeTones[tone],
        className,
      )}
    >
      {children}
    </span>
  );
}

type ButtonVariant = 'primary' | 'secondary' | 'ghost' | 'danger';

const buttonVariants: Record<ButtonVariant, string> = {
  primary:
    'bg-[#3871DC] text-white hover:bg-[#3274D9] dark:bg-[#3871DC] dark:text-white dark:hover:bg-[#5794F2]',
  secondary:
    'bg-white text-[#24292E] ring-1 ring-inset ring-[#DCE1E7] hover:bg-[#F4F5F5] dark:bg-[#22252B] dark:text-[#CCCCDC] dark:ring-[#343942] dark:hover:bg-[#2B3038]',
  ghost:
    'text-slate-600 hover:bg-slate-100 hover:text-slate-900 dark:text-[#8E95A5] dark:hover:bg-[#22252B] dark:hover:text-[#F0F2F5]',
  danger:
    'bg-[#D10E5C] text-white hover:bg-[#E02F44] dark:bg-[#C4162A] dark:text-white dark:hover:bg-[#E02F44]',
};

export function Button({
  children,
  variant = 'secondary',
  size = 'md',
  className,
  ...rest
}: React.ButtonHTMLAttributes<HTMLButtonElement> & {
  variant?: ButtonVariant;
  size?: 'sm' | 'md';
}) {
  return (
    <button
      {...rest}
      className={cn(
        'inline-flex items-center justify-center gap-1.5 rounded font-medium transition-colors cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed',
        size === 'sm' ? 'px-2.5 py-1 text-xs' : 'px-3 py-1.5 text-[13px]',
        buttonVariants[variant],
        className,
      )}
    >
      {children}
    </button>
  );
}

export function Switch({
  checked,
  onChange,
  disabled,
  label,
}: {
  checked: boolean;
  onChange: (next: boolean) => void;
  disabled?: boolean;
  label?: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={cn(
        'relative inline-flex h-[18px] w-8 shrink-0 items-center rounded-full transition-colors cursor-pointer disabled:opacity-50',
        checked ? 'bg-[#3871DC] dark:bg-[#5794F2]' : 'bg-slate-300 dark:bg-[#343942]',
      )}
    >
      <span
        className={cn(
          'inline-block h-3.5 w-3.5 transform rounded-full bg-white shadow-xs transition-transform',
          checked ? 'translate-x-4' : 'translate-x-0.5',
        )}
      />
    </button>
  );
}

export function PageHeader({
  title,
  description,
  actions,
}: {
  title: string;
  description?: string;
  actions?: React.ReactNode;
}) {
  return (
    <div className="flex flex-wrap items-start justify-between gap-4 pb-4 border-b border-[#DCE1E7] dark:border-[#2C3235]">
      <div>
        <h1 className="text-[20px] font-semibold text-[#24292E] dark:text-[#F0F2F5] leading-snug">{title}</h1>
        {description && <p className="mt-0.5 text-xs text-slate-500 dark:text-[#8E95A5]">{description}</p>}
      </div>
      {actions && <div className="flex items-center gap-2">{actions}</div>}
    </div>
  );
}

export function Card({
  children,
  className,
}: {
  children: React.ReactNode;
  className?: string;
}) {
  return (
    <div
      className={cn(
        'rounded-md border border-[#DCE1E7] bg-white dark:border-[#2C3235] dark:bg-[#181B1F]',
        className,
      )}
    >
      {children}
    </div>
  );
}

export function Input({
  className,
  ...props
}: React.InputHTMLAttributes<HTMLInputElement>) {
  return (
    <input
      {...props}
      className={cn(
        'w-full rounded border border-[#DCE1E7] bg-white px-2.5 py-1.5 text-[13px] text-[#24292E] placeholder:text-slate-400 focus:border-[#3871DC] focus:outline-none focus:ring-2 focus:ring-[#3871DC]/25 disabled:bg-slate-50 disabled:text-slate-500 dark:border-[#2C3235] dark:bg-[#111217] dark:text-[#CCCCDC] dark:placeholder:text-[#6E7687] dark:focus:border-[#5794F2] dark:disabled:bg-[#141619]',
        className,
      )}
    />
  );
}

export function Select({
  className,
  ...props
}: React.SelectHTMLAttributes<HTMLSelectElement>) {
  return (
    <select
      {...props}
      className={cn(
        'rounded border border-[#DCE1E7] bg-white px-2.5 py-1.5 text-[13px] text-[#24292E] focus:border-[#3871DC] focus:outline-none focus:ring-2 focus:ring-[#3871DC]/25 dark:border-[#2C3235] dark:bg-[#111217] dark:text-[#CCCCDC] dark:focus:border-[#5794F2]',
        className,
      )}
    />
  );
}

export function Textarea({
  className,
  ...props
}: React.TextareaHTMLAttributes<HTMLTextAreaElement>) {
  return (
    <textarea
      {...props}
      className={cn(
        'w-full rounded border border-[#DCE1E7] bg-white px-2.5 py-1.5 text-[13px] text-[#24292E] placeholder:text-slate-400 focus:border-[#3871DC] focus:outline-none focus:ring-2 focus:ring-[#3871DC]/25 dark:border-[#2C3235] dark:bg-[#111217] dark:text-[#CCCCDC] dark:placeholder:text-[#6E7687] dark:focus:border-[#5794F2]',
        className,
      )}
    />
  );
}

export function Field({
  label,
  hint,
  required,
  children,
}: {
  label: string;
  hint?: string;
  required?: boolean;
  children: React.ReactNode;
}) {
  return (
    <div className="space-y-1">
      <div className="flex items-baseline justify-between gap-2">
        <label className="text-xs font-medium text-[#24292E] dark:text-[#CCCCDC]">
          {label}
          {required && <span className="ml-0.5 text-[#F2495C]">*</span>}
        </label>
        {hint && <span className="text-[11px] text-slate-400 dark:text-[#8E95A5]">{hint}</span>}
      </div>
      {children}
    </div>
  );
}

export function Drawer({
  open,
  onClose,
  title,
  subtitle,
  width = 'max-w-2xl',
  footer,
  children,
}: {
  open: boolean;
  onClose: () => void;
  title: string;
  subtitle?: string;
  width?: string;
  footer?: React.ReactNode;
  children: React.ReactNode;
}) {
  const [rendered, setRendered] = useState(open);
  const [visible, setVisible] = useState(false);
  const snapshotRef = useRef({ title, subtitle, width, footer, children });

  if (open) {
    snapshotRef.current = { title, subtitle, width, footer, children };
  }

  useEffect(() => {
    if (open) {
      setRendered(true);
      let raf2 = 0;
      const raf1 = window.requestAnimationFrame(() => {
        raf2 = window.requestAnimationFrame(() => setVisible(true));
      });
      return () => {
        window.cancelAnimationFrame(raf1);
        window.cancelAnimationFrame(raf2);
      };
    }
    setVisible(false);
    const timer = window.setTimeout(() => setRendered(false), 240);
    return () => window.clearTimeout(timer);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, onClose]);

  if (!rendered) return null;

  const view = open ? { title, subtitle, width, footer, children } : snapshotRef.current;

  return (
    <div
      className={cn(
        'fixed inset-0 z-50 flex justify-end transition-opacity duration-200 ease-out motion-reduce:transition-none',
        visible ? 'opacity-100' : 'opacity-0 pointer-events-none',
      )}
    >
      <div
        className="fixed inset-0 bg-black/60 backdrop-blur-[1px]"
        onClick={onClose}
      />
      <div
        className={cn(
          'relative z-10 flex h-full w-full flex-col border-l border-[#DCE1E7] bg-white shadow-2xl dark:border-[#2C3235] dark:bg-[#181B1F]',
          'transform transition-transform duration-[240ms] ease-[cubic-bezier(0.22,1,0.36,1)] will-change-transform motion-reduce:transition-none',
          visible ? 'translate-x-0' : 'translate-x-full',
          view.width,
        )}
      >
        <div className="flex items-start justify-between border-b border-[#DCE1E7] px-5 py-3.5 dark:border-[#2C3235]">
          <div>
            <h2 className="text-[15px] font-semibold text-[#24292E] dark:text-[#F0F2F5]">{view.title}</h2>
            {view.subtitle && (
              <p className="mt-0.5 text-[11px] text-slate-500 dark:text-[#8E95A5] mono">{view.subtitle}</p>
            )}
          </div>
          <button
            type="button"
            onClick={onClose}
            className="rounded p-1 text-slate-400 hover:bg-slate-100 hover:text-slate-700 dark:text-[#8E95A5] dark:hover:bg-[#22252B] dark:hover:text-[#F0F2F5] cursor-pointer"
          >
            <X className="h-4 w-4" />
          </button>
        </div>
        <div className="flex-1 overflow-y-auto px-5 py-4 space-y-4">{view.children}</div>
        {view.footer && (
          <div className="flex items-center justify-end gap-2 border-t border-[#DCE1E7] bg-[#F4F5F5] px-5 py-3 dark:border-[#2C3235] dark:bg-[#141619]">
            {view.footer}
          </div>
        )}
      </div>
    </div>
  );
}

export function ConfirmDialog({
  open,
  title,
  message,
  confirmLabel = 'Confirm',
  danger = true,
  busy = false,
  onCancel,
  onConfirm,
}: {
  open: boolean;
  title: string;
  message: string;
  confirmLabel?: string;
  danger?: boolean;
  busy?: boolean;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const [rendered, setRendered] = useState(open);
  const [visible, setVisible] = useState(false);
  const snapshotRef = useRef({ title, message, confirmLabel, danger });

  if (open) {
    snapshotRef.current = { title, message, confirmLabel, danger };
  }

  useEffect(() => {
    if (open) {
      setRendered(true);
      let raf2 = 0;
      const raf1 = window.requestAnimationFrame(() => {
        raf2 = window.requestAnimationFrame(() => setVisible(true));
      });
      return () => {
        window.cancelAnimationFrame(raf1);
        window.cancelAnimationFrame(raf2);
      };
    }
    setVisible(false);
    const timer = window.setTimeout(() => setRendered(false), 180);
    return () => window.clearTimeout(timer);
  }, [open]);

  if (!rendered) return null;

  const view = open ? { title, message, confirmLabel, danger } : snapshotRef.current;

  return (
    <div
      className={cn(
        'fixed inset-0 z-50 flex items-center justify-center bg-black/65 p-4 backdrop-blur-[1px]',
        'transition-opacity duration-150 ease-out motion-reduce:transition-none',
        visible ? 'opacity-100' : 'opacity-0 pointer-events-none',
      )}
      onClick={(e) => {
        if (e.target === e.currentTarget && !busy) onCancel();
      }}
    >
      <div
        className={cn(
          'w-full max-w-md rounded-md border border-[#DCE1E7] bg-white p-5 shadow-2xl dark:border-[#2C3235] dark:bg-[#181B1F]',
          'transform transition-all duration-[180ms] ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:transition-none',
          visible ? 'scale-100 opacity-100 translate-y-0' : 'scale-95 opacity-0 translate-y-1',
        )}
      >
        <div className="flex items-start gap-3">
          <div
            className={cn(
              'rounded p-2',
              view.danger
                ? 'bg-rose-50 text-rose-600 dark:bg-[#F2495C]/15 dark:text-[#FF6B7B]'
                : 'bg-amber-50 text-amber-600 dark:bg-[#FF9830]/15 dark:text-[#FF9830]',
            )}
          >
            <AlertTriangle className="h-5 w-5" />
          </div>
          <div className="flex-1">
            <h3 className="text-[15px] font-semibold text-[#24292E] dark:text-[#F0F2F5]">{view.title}</h3>
            <p className="mt-1.5 text-xs leading-relaxed text-slate-600 dark:text-[#8E95A5]">{view.message}</p>
          </div>
        </div>
        <div className="mt-5 flex justify-end gap-2">
          <Button variant="secondary" onClick={onCancel} disabled={busy}>
            Cancel
          </Button>
          <Button variant={view.danger ? 'danger' : 'primary'} onClick={onConfirm} disabled={busy}>
            {busy ? 'Working…' : view.confirmLabel}
          </Button>
        </div>
      </div>
    </div>
  );
}

export function Pagination({
  total,
  limit,
  offset,
  onChange,
}: {
  total: number;
  limit: number;
  offset: number;
  onChange: (nextOffset: number) => void;
}) {
  if (total <= limit && offset === 0) return null;
  const from = total === 0 ? 0 : offset + 1;
  const to = Math.min(offset + limit, total);
  return (
    <div className="flex items-center justify-between border-t border-[#DCE1E7] px-4 py-2 text-xs text-slate-500 dark:border-[#2C3235] dark:text-[#8E95A5]">
      <span className="tabular-nums">
        Showing <strong className="text-[#24292E] dark:text-[#F0F2F5]">{from}–{to}</strong> of{' '}
        <strong className="text-[#24292E] dark:text-[#F0F2F5]">{total}</strong>
      </span>
      <div className="flex items-center gap-1.5">
        <Button
          size="sm"
          variant="secondary"
          disabled={offset === 0}
          onClick={() => onChange(Math.max(0, offset - limit))}
        >
          <ChevronLeft className="h-3.5 w-3.5" /> Prev
        </Button>
        <Button
          size="sm"
          variant="secondary"
          disabled={offset + limit >= total}
          onClick={() => onChange(offset + limit)}
        >
          Next <ChevronRight className="h-3.5 w-3.5" />
        </Button>
      </div>
    </div>
  );
}

export function EmptyState({
  icon,
  title,
  description,
  action,
}: {
  icon: React.ReactNode;
  title: string;
  description: string;
  action?: React.ReactNode;
}) {
  return (
    <div className="flex flex-col items-center justify-center px-6 py-12 text-center">
      <div className="rounded-md bg-slate-100 p-2.5 text-slate-400 dark:bg-[#22252B] dark:text-[#8E95A5]">
        {icon}
      </div>
      <h3 className="mt-3 text-sm font-semibold text-[#24292E] dark:text-[#F0F2F5]">{title}</h3>
      <p className="mt-1 max-w-sm text-xs text-slate-500 dark:text-[#8E95A5]">{description}</p>
      {action && <div className="mt-4">{action}</div>}
    </div>
  );
}
