"use client";

import { useEffect, useState } from "react";
import { AnimatePresence, motion } from "framer-motion";
import { X } from "lucide-react";
import { avatarGradient, timeAgo } from "@/lib/api";
import type { PostDetail } from "@/lib/types";

interface AuthModalProps {
  open: boolean;
  initialMode: "login" | "register";
  onClose: () => void;
  onSubmit: (payload: {
    mode: "login" | "register";
    username: string;
    password: string;
    display_name?: string;
    bio?: string;
  }) => Promise<string | null>;
}

export function AuthModal({ open, initialMode, onClose, onSubmit }: AuthModalProps) {
  const [mode, setMode] = useState<"login" | "register">(initialMode);
  const [username, setUsername] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [bio, setBio] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (open) {
      setMode(initialMode);
      setError("");
      setPassword("");
    }
  }, [open, initialMode]);

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setError("");
    setBusy(true);
    const err = await onSubmit({
      mode,
      username: username.trim(),
      password,
      display_name: displayName.trim(),
      bio: bio.trim(),
    });
    setBusy(false);
    if (err) {
      setError(err);
    } else {
      setPassword("");
      onClose();
    }
  }

  return (
    <AnimatePresence>
      {open && (
        <motion.div
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{ duration: 0.16 }}
          onClick={onClose}
          className="fixed inset-0 z-50 bg-black/65 backdrop-blur-sm grid place-items-center p-4"
        >
          <motion.div
            initial={{ opacity: 0, scale: 0.94, y: 12 }}
            animate={{ opacity: 1, scale: 1, y: 0 }}
            exit={{ opacity: 0, scale: 0.95, y: 8 }}
            transition={{ type: "spring", stiffness: 420, damping: 32 }}
            onClick={(e) => e.stopPropagation()}
            className="w-full max-w-[420px] rounded-2xl bg-[var(--bg)] border border-[var(--border-strong)] p-5 shadow-2xl"
          >
            <div className="flex items-center justify-between mb-4">
              <h2 className="text-lg font-bold">
                {mode === "login" ? "Sign in to Pulse" : "Create your account"}
              </h2>
              <button
                type="button"
                onClick={onClose}
                className="w-8 h-8 rounded-full grid place-items-center text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)] cursor-pointer"
              >
                <X className="w-4 h-4" />
              </button>
            </div>

            <div className="grid grid-cols-2 p-1 rounded-full bg-[var(--surface)] border border-[var(--border)] mb-4">
              {(["login", "register"] as const).map((tab) => (
                <button
                  key={tab}
                  type="button"
                  onClick={() => {
                    setMode(tab);
                    setError("");
                  }}
                  className="relative py-1.5 text-sm font-semibold rounded-full cursor-pointer"
                >
                  {mode === tab && (
                    <motion.span
                      layoutId="auth-tab-pill"
                      transition={{ type: "spring", stiffness: 460, damping: 34 }}
                      className="absolute inset-0 rounded-full bg-[var(--accent)]"
                    />
                  )}
                  <span className={`relative z-10 ${mode === tab ? "text-white" : "text-[var(--text-muted)]"}`}>
                    {tab === "login" ? "Sign in" : "Create account"}
                  </span>
                </button>
              ))}
            </div>

            <form onSubmit={handleSubmit} className="space-y-3">
              <label className="block">
                <span className="block text-xs text-[var(--text-muted)] mb-1">Username</span>
                <input
                  type="text"
                  required
                  value={username}
                  onChange={(e) => setUsername(e.target.value)}
                  placeholder="yourhandle"
                  autoComplete="username"
                  className="w-full rounded-xl bg-[var(--surface)] border border-[var(--border-strong)] px-3 py-2.5 text-sm outline-none focus:border-[var(--accent)]"
                />
              </label>

              {mode === "register" && (
                <>
                  <label className="block">
                    <span className="block text-xs text-[var(--text-muted)] mb-1">Display name</span>
                    <input
                      type="text"
                      value={displayName}
                      onChange={(e) => setDisplayName(e.target.value)}
                      placeholder="Your name"
                      className="w-full rounded-xl bg-[var(--surface)] border border-[var(--border-strong)] px-3 py-2.5 text-sm outline-none focus:border-[var(--accent)]"
                    />
                  </label>
                  <label className="block">
                    <span className="block text-xs text-[var(--text-muted)] mb-1">Bio</span>
                    <input
                      type="text"
                      value={bio}
                      onChange={(e) => setBio(e.target.value)}
                      placeholder="Tell people a bit about yourself"
                      className="w-full rounded-xl bg-[var(--surface)] border border-[var(--border-strong)] px-3 py-2.5 text-sm outline-none focus:border-[var(--accent)]"
                    />
                  </label>
                </>
              )}

              <label className="block">
                <span className="block text-xs text-[var(--text-muted)] mb-1">Password</span>
                <input
                  type="password"
                  required
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                  placeholder="Enter password"
                  autoComplete={mode === "login" ? "current-password" : "new-password"}
                  className="w-full rounded-xl bg-[var(--surface)] border border-[var(--border-strong)] px-3 py-2.5 text-sm outline-none focus:border-[var(--accent)]"
                />
              </label>

              {error && <p className="text-xs text-red-500">{error}</p>}

              <motion.button
                whileTap={{ scale: 0.98 }}
                type="submit"
                disabled={busy}
                className="w-full py-2.5 rounded-full bg-[var(--accent)] hover:bg-[var(--accent-hover)] text-white font-semibold text-sm cursor-pointer disabled:opacity-60"
              >
                {busy ? "Please wait..." : mode === "login" ? "Sign in" : "Create account"}
              </motion.button>
            </form>
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>
  );
}

interface ThreadModalProps {
  post: PostDetail | null;
  onClose: () => void;
  onReply: (postId: number, body: string) => Promise<boolean>;
}

export function ThreadModal({ post, onClose, onReply }: ThreadModalProps) {
  const [reply, setReply] = useState("");
  const [sending, setSending] = useState(false);

  async function handleSend(e: React.FormEvent) {
    e.preventDefault();
    if (!post || !reply.trim()) return;
    setSending(true);
    const ok = await onReply(post.id, reply.trim());
    setSending(false);
    if (ok) setReply("");
  }

  return (
    <AnimatePresence>
      {post && (
        <motion.div
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{ duration: 0.16 }}
          onClick={onClose}
          className="fixed inset-0 z-50 bg-black/65 backdrop-blur-sm grid place-items-center p-4"
        >
          <motion.div
            initial={{ opacity: 0, scale: 0.94, y: 14 }}
            animate={{ opacity: 1, scale: 1, y: 0 }}
            exit={{ opacity: 0, scale: 0.96, y: 8 }}
            transition={{ type: "spring", stiffness: 420, damping: 32 }}
            onClick={(e) => e.stopPropagation()}
            className="w-full max-w-[600px] max-h-[85vh] overflow-y-auto no-scrollbar rounded-2xl bg-[var(--bg)] border border-[var(--border-strong)] p-5 shadow-2xl"
          >
            <div className="flex items-center justify-between mb-4">
              <h2 className="text-lg font-bold">Post</h2>
              <button
                type="button"
                onClick={onClose}
                className="w-8 h-8 rounded-full grid place-items-center text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)] cursor-pointer"
              >
                <X className="w-4 h-4" />
              </button>
            </div>

            <div className="flex gap-3 pb-4">
              <div
                style={{ background: avatarGradient(post.author) }}
                className="w-10 h-10 rounded-full text-white font-bold text-sm grid place-items-center shrink-0"
              >
                {post.author.slice(0, 1).toUpperCase()}
              </div>
              <div className="flex-1 min-w-0">
                <div className="flex items-center gap-1.5 text-sm">
                  <strong className="text-[var(--text)]">{post.author}</strong>
                  <span className="text-[var(--text-muted)]">@{post.author}</span>
                  <span className="text-[var(--text-muted)]">&middot; {timeAgo(post.created_at)}</span>
                </div>
                <h3 className="mt-1 font-bold text-base">{post.title}</h3>
                <p className="mt-1 text-sm text-[var(--text)]/90 whitespace-pre-wrap">{post.body}</p>
              </div>
            </div>

            <form
              onSubmit={handleSend}
              className="flex gap-2 py-3 my-2 border-y border-[var(--border)]"
            >
              <input
                type="text"
                maxLength={400}
                value={reply}
                onChange={(e) => setReply(e.target.value)}
                placeholder="Post your reply..."
                className="flex-1 rounded-full bg-[var(--surface)] border border-[var(--border)] px-4 py-2 text-sm outline-none focus:border-[var(--accent)]"
              />
              <motion.button
                whileTap={{ scale: 0.94 }}
                type="submit"
                disabled={sending || !reply.trim()}
                className="px-4 py-2 rounded-full bg-[var(--accent)] hover:bg-[var(--accent-hover)] text-white text-sm font-semibold cursor-pointer disabled:opacity-50"
              >
                Reply
              </motion.button>
            </form>

            <div className="space-y-3 mt-3">
              {post.comments.length === 0 ? (
                <p className="text-center text-sm text-[var(--text-muted)] py-6">
                  No replies yet. Start the conversation!
                </p>
              ) : (
                post.comments.map((c, idx) => (
                  <motion.div
                    key={c.id}
                    initial={{ opacity: 0, y: 8 }}
                    animate={{ opacity: 1, y: 0 }}
                    transition={{ delay: Math.min(idx * 0.03, 0.2) }}
                    className="flex gap-2.5"
                  >
                    <div
                      style={{ background: avatarGradient(c.author) }}
                      className="w-8 h-8 rounded-full text-white font-bold text-xs grid place-items-center shrink-0"
                    >
                      {c.author.slice(0, 1).toUpperCase()}
                    </div>
                    <div className="flex-1 min-w-0">
                      <div className="flex items-center gap-1.5 text-xs">
                        <strong>{c.author}</strong>
                        <span className="text-[var(--text-muted)]">@{c.author}</span>
                        <span className="text-[var(--text-muted)]">&middot; {timeAgo(c.created_at)}</span>
                      </div>
                      <p className="text-sm text-[var(--text)]/90 mt-0.5">{c.body}</p>
                    </div>
                  </motion.div>
                ))
              )}
            </div>
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>
  );
}

interface EditProfileModalProps {
  open: boolean;
  initialDisplayName: string;
  initialBio: string;
  onClose: () => void;
  onSave: (displayName: string, bio: string) => Promise<void>;
}

export function EditProfileModal({
  open,
  initialDisplayName,
  initialBio,
  onClose,
  onSave,
}: EditProfileModalProps) {
  const [displayName, setDisplayName] = useState(initialDisplayName);
  const [bio, setBio] = useState(initialBio);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    if (open) {
      setDisplayName(initialDisplayName);
      setBio(initialBio);
    }
  }, [open, initialDisplayName, initialBio]);

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setSaving(true);
    await onSave(displayName.trim(), bio.trim());
    setSaving(false);
    onClose();
  }

  return (
    <AnimatePresence>
      {open && (
        <motion.div
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{ duration: 0.16 }}
          onClick={onClose}
          className="fixed inset-0 z-50 bg-black/65 backdrop-blur-sm grid place-items-center p-4"
        >
          <motion.div
            initial={{ opacity: 0, scale: 0.94, y: 12 }}
            animate={{ opacity: 1, scale: 1, y: 0 }}
            exit={{ opacity: 0, scale: 0.96, y: 8 }}
            transition={{ type: "spring", stiffness: 420, damping: 32 }}
            onClick={(e) => e.stopPropagation()}
            className="w-full max-w-[420px] rounded-2xl bg-[var(--bg)] border border-[var(--border-strong)] p-5 shadow-2xl"
          >
            <div className="flex items-center justify-between mb-4">
              <h2 className="text-lg font-bold">Edit profile</h2>
              <button
                type="button"
                onClick={onClose}
                className="w-8 h-8 rounded-full grid place-items-center text-[var(--text-muted)] hover:bg-[var(--surface-hover)] cursor-pointer"
              >
                <X className="w-4 h-4" />
              </button>
            </div>
            <form onSubmit={handleSubmit} className="space-y-3">
              <label className="block">
                <span className="block text-xs text-[var(--text-muted)] mb-1">Display name</span>
                <input
                  type="text"
                  maxLength={60}
                  required
                  value={displayName}
                  onChange={(e) => setDisplayName(e.target.value)}
                  className="w-full rounded-xl bg-[var(--surface)] border border-[var(--border-strong)] px-3 py-2.5 text-sm outline-none focus:border-[var(--accent)]"
                />
              </label>
              <label className="block">
                <span className="block text-xs text-[var(--text-muted)] mb-1">Bio</span>
                <textarea
                  rows={3}
                  maxLength={220}
                  value={bio}
                  onChange={(e) => setBio(e.target.value)}
                  className="w-full rounded-xl bg-[var(--surface)] border border-[var(--border-strong)] px-3 py-2.5 text-sm outline-none focus:border-[var(--accent)] resize-none"
                />
              </label>
              <motion.button
                whileTap={{ scale: 0.98 }}
                type="submit"
                disabled={saving}
                className="w-full py-2.5 rounded-full bg-[var(--accent)] hover:bg-[var(--accent-hover)] text-white font-semibold text-sm cursor-pointer disabled:opacity-60"
              >
                {saving ? "Saving..." : "Save changes"}
              </motion.button>
            </form>
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>
  );
}
