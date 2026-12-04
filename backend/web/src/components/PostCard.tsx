"use client";

import { useState } from "react";
import { motion } from "framer-motion";
import { Bookmark, Heart, MessageCircle, Share2, Trash2 } from "lucide-react";
import { avatarGradient, timeAgo } from "@/lib/api";
import type { Post } from "@/lib/types";

interface PostCardProps {
  post: Post;
  currentUser: string;
  liked: boolean;
  bookmarked: boolean;
  index?: number;
  onOpenProfile: (username: string) => void;
  onSelectTag: (tag: string) => void;
  onOpenThread: (postId: number) => void;
  onToggleLike: (postId: number) => void;
  onToggleBookmark: (post: Post) => void;
  onShare: (postId: number) => void;
  onDelete: (postId: number) => void;
}

export function PostCard({
  post,
  currentUser,
  liked,
  bookmarked,
  index = 0,
  onOpenProfile,
  onSelectTag,
  onOpenThread,
  onToggleLike,
  onToggleBookmark,
  onShare,
  onDelete,
}: PostCardProps) {
  const [likeBurst, setLikeBurst] = useState(0);
  const tags = (post.tags || "")
    .split(",")
    .map((t) => t.trim())
    .filter(Boolean);
  const isOwner = Boolean(currentUser && currentUser === post.author);

  return (
    <motion.article
      layout="position"
      initial={{ opacity: 0, y: 12 }}
      animate={{ opacity: 1, y: 0 }}
      exit={{ opacity: 0, scale: 0.98 }}
      transition={{
        duration: 0.24,
        delay: Math.min(index * 0.025, 0.18),
        ease: [0.22, 1, 0.36, 1],
      }}
      className="flex gap-3 px-4 sm:px-5 py-4 border-b border-[var(--border)] transition-colors hover:bg-[var(--surface)]/55"
    >
      <motion.button
        whileHover={{ scale: 1.06 }}
        whileTap={{ scale: 0.94 }}
        type="button"
        onClick={() => onOpenProfile(post.author)}
        style={{ background: avatarGradient(post.author) }}
        className="w-10 h-10 rounded-full text-white font-bold text-sm grid place-items-center shrink-0 cursor-pointer shadow-sm"
      >
        {post.author.slice(0, 1).toUpperCase()}
      </motion.button>

      <div className="flex-1 min-w-0">
        <div className="flex items-center gap-1.5 flex-wrap text-sm">
          <button
            type="button"
            onClick={() => onOpenProfile(post.author)}
            className="font-bold text-[var(--text)] hover:underline cursor-pointer"
          >
            {post.author}
          </button>
          <span className="text-[var(--text-muted)]">@{post.author}</span>
          <span className="text-[var(--text-muted)]">&middot; {timeAgo(post.created_at)}</span>
        </div>

        <h3 className="mt-1 text-[16px] font-bold tracking-tight text-[var(--text)] leading-snug">
          {post.title}
        </h3>
        <p className="mt-1 text-[15px] leading-relaxed text-[var(--text)]/90 whitespace-pre-wrap break-words">
          {post.body}
        </p>

        {tags.length > 0 && (
          <div className="flex flex-wrap gap-2 mt-2.5">
            {tags.map((tag) => (
              <button
                key={tag}
                type="button"
                onClick={() => onSelectTag(tag)}
                className="text-[13px] font-medium text-[var(--accent)] hover:underline cursor-pointer"
              >
                #{tag}
              </button>
            ))}
          </div>
        )}

        <div className="flex items-center justify-between max-w-[420px] mt-3 -ml-2">
          <motion.button
            whileTap={{ scale: 0.88 }}
            type="button"
            onClick={() => onOpenThread(post.id)}
            className="inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full text-[13px] text-[var(--text-muted)] hover:text-[var(--accent)] hover:bg-[var(--accent-soft)] transition-colors cursor-pointer"
            title="Reply"
          >
            <MessageCircle className="w-[17px] h-[17px]" />
            <span>{post.comment_count || 0}</span>
          </motion.button>

          <motion.button
            whileTap={{ scale: 0.82 }}
            type="button"
            onClick={() => {
              if (!liked) setLikeBurst((n) => n + 1);
              onToggleLike(post.id);
            }}
            className={`relative inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full text-[13px] transition-colors cursor-pointer ${
              liked
                ? "text-rose-500 bg-rose-500/12"
                : "text-[var(--text-muted)] hover:text-rose-500 hover:bg-rose-500/12"
            }`}
            title="Like"
          >
            {likeBurst > 0 && liked && (
              <motion.span
                key={likeBurst}
                initial={{ scale: 0.5, opacity: 0.8 }}
                animate={{ scale: 2.1, opacity: 0 }}
                transition={{ duration: 0.45, ease: "easeOut" }}
                className="pointer-events-none absolute left-2.5 w-4 h-4 rounded-full border-2 border-rose-500"
              />
            )}
            <motion.span
              key={liked ? "liked" : "unliked"}
              initial={liked ? { scale: 0.7 } : false}
              animate={{ scale: liked ? [1, 1.35, 0.92, 1] : 1 }}
              transition={{ duration: 0.32 }}
              className="inline-flex"
            >
              <Heart className="w-[17px] h-[17px]" fill={liked ? "currentColor" : "none"} />
            </motion.span>
            <span>{post.like_count || 0}</span>
          </motion.button>

          <motion.button
            whileTap={{ scale: 0.82 }}
            type="button"
            onClick={() => onToggleBookmark(post)}
            className={`inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full text-[13px] transition-colors cursor-pointer ${
              bookmarked
                ? "text-amber-400"
                : "text-[var(--text-muted)] hover:text-amber-400 hover:bg-amber-400/10"
            }`}
            title="Bookmark"
          >
            <motion.span
              key={bookmarked ? "saved" : "unsaved"}
              initial={bookmarked ? { scale: 0.7 } : false}
              animate={{ scale: bookmarked ? [1, 1.28, 1] : 1 }}
              transition={{ duration: 0.25 }}
              className="inline-flex"
            >
              <Bookmark className="w-[17px] h-[17px]" fill={bookmarked ? "currentColor" : "none"} />
            </motion.span>
          </motion.button>

          <motion.button
            whileTap={{ scale: 0.86 }}
            type="button"
            onClick={() => onShare(post.id)}
            className="inline-flex items-center px-2.5 py-1.5 rounded-full text-[13px] text-[var(--text-muted)] hover:text-[var(--accent)] hover:bg-[var(--accent-soft)] transition-colors cursor-pointer"
            title="Share"
          >
            <Share2 className="w-[17px] h-[17px]" />
          </motion.button>

          {isOwner && (
            <motion.button
              whileTap={{ scale: 0.86 }}
              type="button"
              onClick={() => onDelete(post.id)}
              className="inline-flex items-center px-2.5 py-1.5 rounded-full text-[13px] text-[var(--text-muted)] hover:text-red-500 hover:bg-red-500/12 transition-colors cursor-pointer"
              title="Delete post"
            >
              <Trash2 className="w-[16px] h-[16px]" />
            </motion.button>
          )}
        </div>
      </div>
    </motion.article>
  );
}

export function PostSkeleton() {
  return (
    <div className="flex gap-3 px-5 py-4 border-b border-[var(--border)]">
      <div className="w-10 h-10 rounded-full skeleton shrink-0" />
      <div className="flex-1 space-y-2.5">
        <div className="h-3.5 w-36 rounded skeleton" />
        <div className="h-4 w-3/4 rounded skeleton" />
        <div className="h-3.5 w-full rounded skeleton" />
        <div className="h-3.5 w-2/3 rounded skeleton" />
      </div>
    </div>
  );
}
