export interface Post {
  id: number;
  author: string;
  title: string;
  body: string;
  tags: string;
  like_count: number;
  comment_count: number;
  created_at: string;
}

export interface CommentItem {
  id: number;
  post_id: number;
  author: string;
  body: string;
  created_at: string;
}

export interface PostDetail extends Post {
  comments: CommentItem[];
}

export interface UserProfile {
  id: number;
  username: string;
  display_name: string;
  bio: string;
  role: string;
  verified: boolean;
  follower_count: number;
  following_count: number;
  is_following: boolean;
  created_at: string;
}

export interface SuggestedUser {
  username: string;
  display_name: string;
  bio: string;
  verified: boolean;
  follower_count: number;
  is_following: boolean;
}

export interface SearchHit {
  post_id: number;
  author: string;
  title: string;
  snippet: string;
  tags: string;
  created_at: string;
}

export interface TrendingTag {
  tag: string;
  count: number;
}

export interface NotificationItem {
  id: number;
  recipient: string;
  actor: string;
  kind: string;
  post_id?: number;
  message: string;
  read: boolean;
  created_at: string;
}

export type ActiveView = "home" | "explore" | "notifications" | "bookmarks" | "profile";
