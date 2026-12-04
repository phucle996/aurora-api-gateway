export class APIError extends Error {
  status: number;
  code: string;
  details?: unknown;

  constructor(status: number, code: string, message: string, details?: unknown) {
    super(message);
    this.status = status;
    this.code = code;
    this.details = details;
  }
}

let onUnauthorized: (() => void) | null = null;

export function setUnauthorizedHandler(fn: () => void) {
  onUnauthorized = fn;
}

interface RequestOptions {
  method?: string;
  body?: unknown;
  ifMatch?: number;
  rawBody?: BodyInit;
  contentType?: string;
  skipAuthRedirect?: boolean;
}

export async function apiRequest<T>(path: string, opts: RequestOptions = {}): Promise<T> {
  const headers: Record<string, string> = {};
  let body: BodyInit | undefined = opts.rawBody;

  if (opts.body !== undefined) {
    headers['Content-Type'] = opts.contentType ?? 'application/json';
    body = JSON.stringify(opts.body);
  } else if (opts.contentType) {
    headers['Content-Type'] = opts.contentType;
  }

  if (opts.ifMatch !== undefined) {
    headers['If-Match'] = `"${opts.ifMatch}"`;
  }

  const res = await fetch(path, {
    method: opts.method ?? 'GET',
    credentials: 'include',
    headers,
    body,
  });

  if (res.status === 401 && !opts.skipAuthRedirect && onUnauthorized) {
    onUnauthorized();
  }

  if (res.status === 204) {
    return undefined as T;
  }

  const text = await res.text();
  let parsed: unknown = null;
  if (text) {
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = { error: 'parse_error', message: text };
    }
  }

  if (!res.ok) {
    const errObj = (parsed ?? {}) as { error?: string; message?: string; details?: unknown };
    throw new APIError(
      res.status,
      errObj.error ?? `http_${res.status}`,
      errObj.message ?? res.statusText,
      errObj.details,
    );
  }

  return parsed as T;
}

export function buildQuery(params: Record<string, string | number | boolean | undefined | null>): string {
  const sp = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) {
    if (v === undefined || v === null || v === '') continue;
    sp.set(k, String(v));
  }
  const s = sp.toString();
  return s ? `?${s}` : '';
}

export function formatError(err: unknown): string {
  if (err instanceof APIError) {
    if (err.details) {
      return `${err.message} (${JSON.stringify(err.details)})`;
    }
    return err.message;
  }
  if (err instanceof Error) return err.message;
  return String(err);
}

export function formatRelativeTime(iso: string): string {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const diff = Math.floor((Date.now() - d.getTime()) / 1000);
  if (diff < 5) return 'just now';
  if (diff < 60) return `${diff}s ago`;
  if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
  if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
  return d.toISOString().slice(0, 16).replace('T', ' ') + 'Z';
}
