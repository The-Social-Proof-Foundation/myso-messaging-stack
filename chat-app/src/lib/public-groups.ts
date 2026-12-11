import { PUBLIC_MAX_MENTIONS, PublicGroupsRelayer } from '@socialproof/myso-messaging-stack';

import { resolveUsername, type Gql } from './agents/chain-read';
import { runGraphql } from './agents/social-read';

const RELAYER_URL = (import.meta.env.VITE_RELAYER_URL || 'http://localhost:3003').replace(/\/+$/, '');

/** Shared client for the relayer's public-group routes (reads need no sign-in). */
export const publicGroupsRelayer = new PublicGroupsRelayer({ relayerUrl: RELAYER_URL });

/** A `/g/:ref` path segment: a group object id (`0x…`) or a handle. */
export function isGroupId(ref: string): boolean {
  return /^0x[0-9a-fA-F]{1,64}$/.test(ref);
}

/** The shareable path for a group: its handle when it has one. */
export function publicGroupPath(group: { groupId: string; handle: string | null }): string {
  return `/g/${group.handle ?? group.groupId}`;
}

export function publicGroupShareUrl(group: { groupId: string; handle: string | null }): string {
  return `${window.location.origin}${publicGroupPath(group)}`;
}

/** Mirrors `group_handle_registry::is_reserved`. */
const RESERVED_HANDLES = new Set(['admin', 'root', 'system', 'myso', 'support']);

/** Handles: 2–50 characters, lowercase letters, digits and underscores (registry rules). */
export function validateHandle(raw: string): string | null {
  const handle = raw.trim().replace(/^@/, '').toLowerCase();
  if (handle.length < 2 || handle.length > 50) return 'Handles are 2–50 characters';
  if (!/^[a-z0-9_]+$/.test(handle)) return 'Use letters, numbers and underscores';
  if (RESERVED_HANDLES.has(handle)) return 'That handle is reserved';
  return null;
}

export function formatRetry(secs: number): string {
  if (secs < 60) return `${secs}s`;
  const m = Math.floor(secs / 60);
  const s = secs % 60;
  return s ? `${m}m ${s}s` : `${m}m`;
}

/** The indexer GraphQL endpoint the profile screens read. */
const SOCIAL_GRAPHQL_URL = import.meta.env.VITE_MYSO_GRAPHQL_URL || '/api/graphql';
const gql: Gql = async (query, variables) => (await runGraphql(query, variables, SOCIAL_GRAPHQL_URL)).data;

const MENTION_RE = /(^|\s)@([A-Za-z0-9_.-]{1,40})/g;

/** `@username`s in `text`, first {@link PUBLIC_MAX_MENTIONS}, without duplicates. */
export function mentionedUsernames(text: string): string[] {
  const names = [...text.matchAll(MENTION_RE)].map((m) => m[2]!.toLowerCase());
  return [...new Set(names)].slice(0, PUBLIC_MAX_MENTIONS);
}

/** Wallets for the `@username`s in `text`; unknown usernames are skipped. */
export async function resolveMentions(text: string): Promise<string[]> {
  const resolved = await Promise.all(
    mentionedUsernames(text).map((name) => resolveUsername(gql, name).catch(() => null)),
  );
  return resolved.filter((a): a is string => !!a);
}

const READ_KEY = 'public-group-read:';

/** Highest message order this device has shown for a public group (unread = latest − this). */
export function getPublicReadOrder(groupId: string): number {
  try {
    return Number(localStorage.getItem(READ_KEY + groupId.toLowerCase()) ?? 0) || 0;
  } catch {
    return 0;
  }
}

export function setPublicReadOrder(groupId: string, order: number): void {
  try {
    if (order > getPublicReadOrder(groupId)) {
      localStorage.setItem(READ_KEY + groupId.toLowerCase(), String(order));
      window.dispatchEvent(new Event(PUBLIC_READ_EVENT));
    }
  } catch {
    // Storage unavailable (private mode): unread counts just won't persist.
  }
}

/** Fired on this window when a read position moves, so the sidebar can refresh. */
export const PUBLIC_READ_EVENT = 'public-group-read';
