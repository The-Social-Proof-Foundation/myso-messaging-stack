import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { useMessagingClient } from '../contexts/MessagingClientContext';
import {
  useAuthenticatedAddress,
  useMySocialAuth,
} from '../contexts/MySocialAuthContext';
import type { StoredGroup } from '../lib/group-store';
import { mlsDevicePending } from '../lib/mls/mls-errors';
import { mlsTabState, onMlsTabState } from '../lib/mls/mls-runtime';
import { scheduleInboxDeliveredAck } from '../lib/inbox-delivered-ack';
import { getCachedThread } from '../lib/message-session-cache';
import {
  loadSealedPreviews,
  saveSealedPreviews,
} from '../lib/sealed-preview-store';
import type { StoredSidebarPreview } from '../lib/sidebar-chrome-store';
import { foldTimeline, type FoldableMessage } from '../lib/timeline-fold';

/** Newest timeline row of a page, with v2 events (edits / deletes) applied and event rows skipped. */
function tipOf<T extends FoldableMessage>(rows: readonly T[]): T | null {
  const visible = foldTimeline(rows).visible;
  return visible.length > 0 ? visible.reduce((best, m) => (m.order > best.order ? m : best)) : null;
}

type PreviewEntry = StoredSidebarPreview;

/** Session cache of last-message previews keyed by groupId. */
const previewCache = new Map<string, PreviewEntry>();
let hydratedWallet: string | null = null;
/** Wallet whose sealed previews have finished loading; persisting waits for this. */
let readyWallet: string | null = null;
let saveChain: Promise<void> = Promise.resolve();

const listeners = new Set<() => void>();

function notifyPreviewListeners() {
  for (const listener of listeners) listener();
}

/**
 * Load the wallet's sealed previews (async: IndexedDB + AES-GCM unseal). Entries merge through
 * `applyPreview`, so anything fresher that arrived meanwhile wins.
 */
function ensureHydrated(wallet: string | null | undefined) {
  const key = wallet?.trim().toLowerCase() || null;
  if (!key || hydratedWallet === key) return;
  previewCache.clear();
  hydratedWallet = key;
  readyWallet = null;
  void loadSealedPreviews(key).then((stored) => {
    if (hydratedWallet !== key) return;
    let changed = false;
    for (const [groupId, entry] of stored) {
      if (applyPreview(groupId, entry)) changed = true;
    }
    readyWallet = key;
    // Persist anything learned before the load finished, merged with what was stored.
    persistPreviews(key);
    if (changed) notifyPreviewListeners();
  });
}

function persistPreviews(wallet: string | null | undefined) {
  const key = wallet?.trim().toLowerCase() || null;
  // Until the sealed copy has loaded, saving would overwrite it with a partial cache.
  if (!key || readyWallet !== key) return;
  const snapshot = new Map(previewCache);
  saveChain = saveChain.then(() => saveSealedPreviews(key, snapshot));
}

function formatPreview(message: {
  text?: string;
  kind?: string | null;
  isDeleted?: boolean;
  attachments?: unknown[];
}): string {
  if (message.isDeleted) return 'Message deleted';
  // Payment bodies are encrypted JSON — never surface them as preview text.
  if (message.kind === 'token_transfer') return 'Sent a payment';
  if (message.kind === 'request_payment') return 'Requested a payment';
  const text = message.text?.trim();
  if (text) return text.replace(/\s+/g, ' ');
  if (message.attachments && message.attachments.length > 0) {
    return 'Attachment';
  }
  return '';
}

function previewFromSessionCache(uuid: string): PreviewEntry | null {
  if (!uuid) return null;
  const thread = getCachedThread(uuid);
  if (!thread?.messages.length) return null;
  const last = tipOf(thread.messages as unknown as FoldableMessage[]) as
    | (FoldableMessage & { createdAt?: number; attachments?: unknown[] })
    | null;
  if (!last) return null;
  return {
    text: formatPreview(last),
    order: last.order,
    at: last.createdAt,
    // Session cache can lag the true tip until the open thread finishes loading.
    verified: false,
  };
}

function applyPreview(groupId: string, next: PreviewEntry): boolean {
  const prev = previewCache.get(groupId);
  if (prev) {
    if (next.order < prev.order) return false;
    if (next.order === prev.order) {
      if (
        prev.text === next.text &&
        prev.verified === next.verified &&
        (next.at === undefined || prev.at === next.at)
      ) {
        return false;
      }
      // Don't let an unverified seed clobber a verified tip at the same order.
      if (prev.verified && !next.verified) return false;
    }
  }
  previewCache.set(groupId, next);
  return true;
}

/**
 * Push the latest message from an open thread into the sidebar preview cache.
 * Call whenever the active conversation's tip changes.
 */
export function publishSidebarMessagePreview(
  groupId: string,
  message: {
    order: number;
    createdAt?: number;
    text?: string;
    kind?: string | null;
    isDeleted?: boolean;
    attachments?: unknown[];
  },
): void {
  if (!groupId || !Number.isFinite(message.order)) return;
  const changed = applyPreview(groupId, {
    text: formatPreview(message),
    order: message.order,
    at: message.createdAt,
    verified: true,
  });
  if (changed) {
    // Best-effort persist under whatever wallet was last hydrated.
    if (hydratedWallet) persistPreviews(hydratedWallet);
    notifyPreviewListeners();
  }
}

/** Last-message time for a group (0 when unknown) — drives most-recent-first sidebar order. */
export function sidebarPreviewActivityTime(groupId: string): number {
  return previewCache.get(groupId)?.at ?? 0;
}

/**
 * Last-message preview text for sidebar rows.
 * Paint from the sealed on-device cache + thread session cache, then verifies
 * against the relayer (limit 1 tip) so a stale cache cannot stick.
 */
export function useSidebarMessagePreviews(
  groups: readonly StoredGroup[],
  latestOrders: Record<string, number>,
): Map<string, string> {
  const client = useMessagingClient();
  const mlsReady = useSyncExternalStore(onMlsTabState, mlsTabState) === 'ready';
  const { keypair: signer } = useMySocialAuth();
  const address = useAuthenticatedAddress();
  const [version, setVersion] = useState(0);
  const latestOrdersRef = useRef(latestOrders);
  latestOrdersRef.current = latestOrders;

  const groupKey = useMemo(
    () =>
      groups
        .map((g) => `${g.groupId}:${g.uuid}`)
        .sort()
        .join('|'),
    [groups],
  );

  const ordersKey = useMemo(() => {
    return groups
      .map((g) => `${g.groupId}:${latestOrders[g.groupId] ?? 0}`)
      .sort()
      .join('|');
  }, [groups, latestOrders]);

  useEffect(() => {
    ensureHydrated(address);
    setVersion((v) => v + 1);
  }, [address]);

  useEffect(() => {
    const onBump = () => setVersion((v) => v + 1);
    listeners.add(onBump);
    return () => {
      listeners.delete(onBump);
    };
  }, []);

  useEffect(() => {
    if (!client || !signer || groups.length === 0) return;
    ensureHydrated(address);

    let cancelled = false;

    // Fast paint from whatever the open-thread cache already has.
    let seeded = false;
    for (const group of groups) {
      const fromCache = previewFromSessionCache(group.uuid);
      if (!fromCache) continue;
      if (applyPreview(group.groupId, fromCache)) seeded = true;
    }
    if (seeded) {
      persistPreviews(address);
      setVersion((v) => v + 1);
    }

    // Always hit the relayer until verified and caught up with activity.
    const toFetch = groups.filter((group) => {
      if (!group.uuid) return false;
      const cached = previewCache.get(group.groupId);
      const latest = latestOrdersRef.current[group.groupId] ?? 0;
      if (!cached) return true;
      if (!cached.verified) return true;
      if (latest > 0 && cached.order < latest) return true;
      return false;
    });

    if (toFetch.length === 0) return;

    void (async () => {
      await Promise.all(
        toFetch.map(async (group) => {
          try {
            const result = await client.messaging.getMessages({
              signer,
              groupRef: { uuid: group.uuid },
              limit: 1,
              mydataApproveContext: undefined,
            });
            if (cancelled) return;
            // A page is one timeline row plus any v2 events after it (edits, reactions).
            const last = tipOf(result.messages);
            if (!last) {
              if ((latestOrdersRef.current[group.groupId] ?? 0) === 0) {
                applyPreview(group.groupId, {
                  text: '',
                  order: 0,
                  verified: true,
                });
              }
              return;
            }
            applyPreview(group.groupId, {
              text: formatPreview(last),
              order: last.order,
              at: last.createdAt,
              verified: true,
            });
            // Delivered ✓ while peer stays on inbox (not only open thread).
            if (address) {
              scheduleInboxDeliveredAck({
                client,
                signer,
                groupId: group.groupId,
                uuid: group.uuid,
                tipOrder: last.order,
                tipSenderAddress: last.senderAddress,
                selfAddress: address,
                isDeleted: last.isDeleted,
              });
            }
          } catch (err) {
            if (mlsDevicePending(err)) return;
            console.warn(
              `[sidebar] failed to load preview for ${group.groupId.slice(0, 10)}…`,
              err,
            );
          }
        }),
      );
      if (!cancelled) {
        persistPreviews(address);
        setVersion((v) => v + 1);
      }
    })();

    return () => {
      cancelled = true;
    };
    // groups identity via groupKey; latest via ordersKey
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client, signer, groupKey, ordersKey, address, mlsReady]);

  return useMemo(() => {
    ensureHydrated(address);
    const map = new Map<string, string>();
    for (const group of groups) {
      const entry = previewCache.get(group.groupId);
      map.set(group.groupId, entry?.text ?? '');
    }
    return map;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [groupKey, version, address]);
}
