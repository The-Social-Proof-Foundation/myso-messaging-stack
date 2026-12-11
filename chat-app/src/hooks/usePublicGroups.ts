import {useInfiniteQuery, useQueries, useQuery, useQueryClient} from '@tanstack/react-query';
import {useCallback, useEffect, useMemo, useRef, useState} from 'react';
import {
  canSignPublicMessages,
  PUBLIC_PERMANENT_BAN,
  type PublicAttachmentRef,
  type PublicDiscoverySort,
  type PublicGroup,
  type PublicMessage,
  type PublicReportReason,
} from '@socialproof/myso-messaging-stack';
import {Transaction, type TransactionResult} from '@socialproof/myso/transactions';

import {useOptionalMessaging} from '../contexts/MessagingClientContext';
import {getPublicReadOrder, isGroupId, publicGroupsRelayer} from '../lib/public-groups';
import {signAndExecuteTransactionAndWait} from '../lib/sign-and-wait';

const PAGE = 50;
/** Discovery and group headers refresh this often; the plan's online count is recomputed per 30 s. */
const REFRESH_MS = 30_000;

export function usePublicGroupDiscovery(query: string, sort: PublicDiscoverySort) {
  return useInfiniteQuery({
    queryKey: ['public-groups', query.trim(), sort],
    queryFn: ({pageParam}) =>
      publicGroupsRelayer.listGroups({query: query.trim() || undefined, sort, cursor: pageParam, limit: 20}),
    initialPageParam: 0,
    getNextPageParam: (page) => page.nextCursor ?? undefined,
    staleTime: 5_000,
  });
}

/** A group by `/g/:ref` (object id or handle). */
export function usePublicGroup(ref: string | undefined) {
  return useQuery({
    queryKey: ['public-group', ref],
    queryFn: () =>
      isGroupId(ref!) ? publicGroupsRelayer.getGroup(ref!) : publicGroupsRelayer.getGroupByHandle(ref!),
    enabled: !!ref,
    refetchInterval: REFRESH_MS,
    retry: (count, error) => count < 2 && !(error as {status?: number}).status,
  });
}

export const publicPrefsKey = (groupId: string) => ['public-prefs', groupId] as const;

/**
 * Badge per joined group, following its notification setting: every unread message, only
 * unread mentions and replies, or nothing when off.
 */
export function usePublicBadgeCounts(
  groups: readonly PublicGroup[],
  latestOrders: Record<string, number>,
): Map<string, {badge: number; muted: boolean}> {
  const {client, signer} = useOptionalMessaging();
  const address = signer?.toMySoAddress();
  const prefs = useQueries({
    queries: groups.map((g) => ({
      queryKey: publicPrefsKey(g.groupId),
      // Public groups have no encryption history, so this goes to the transport by group id.
      queryFn: () => client!.messaging.transport.getConversationPrefs({signer: signer!, groupId: g.groupId}),
      enabled: !!client && !!signer,
      staleTime: 5 * 60_000,
    })),
  });
  const rows = groups.map((g, i) => {
    const readOrder = getPublicReadOrder(g.groupId);
    const latest = Math.max(g.latestOrder, latestOrders[g.groupId] ?? 0);
    return {
      group: g,
      readOrder,
      latest,
      unread: Math.max(0, latest - readOrder),
      mode: prefs[i]?.data?.notificationMode ?? 'all',
    };
  });
  const addressed = useQueries({
    queries: rows.map((r) => ({
      queryKey: ['public-addressed', r.group.groupId, address, r.readOrder, r.latest],
      queryFn: () => publicGroupsRelayer.getAddressedCount(r.group.groupId, address!, r.readOrder),
      enabled: !!address && r.mode === 'mentions' && r.unread > 0,
      staleTime: Infinity,
    })),
  });
  const counts = new Map<string, {badge: number; muted: boolean}>();
  rows.forEach((r, i) => {
    const badge =
      r.mode === 'all' ? r.unread : r.mode === 'mentions' && r.unread > 0 ? (addressed[i]?.data ?? 0) : 0;
    counts.set(r.group.groupId, {badge, muted: r.mode === 'none'});
  });
  return counts;
}

/** Public groups the signed-in wallet has joined. */
export function useJoinedPublicGroups() {
  const {signer} = useOptionalMessaging();
  return useQuery({
    queryKey: ['public-groups-joined', signer?.toMySoAddress()],
    queryFn: () => publicGroupsRelayer.listJoinedGroups(signer!),
    enabled: !!signer,
    refetchInterval: REFRESH_MS,
  });
}

export function usePublicMembership(groupId: string | undefined, address: string | undefined) {
  return useQuery({
    queryKey: ['public-membership', groupId, address],
    queryFn: () => publicGroupsRelayer.getMembership(groupId!, address!),
    enabled: !!groupId && !!address,
    refetchInterval: REFRESH_MS,
  });
}

export function usePublicOnlineCount(groupId: string | undefined) {
  return useQuery({
    queryKey: ['public-online', groupId],
    queryFn: () => publicGroupsRelayer.getOnlineCount(groupId!),
    enabled: !!groupId,
    refetchInterval: REFRESH_MS,
  });
}

/**
 * History plus the live feed for one public group. Messages are keyed by id and sorted by
 * order; deletions and hides replace content in place.
 */
export function usePublicThread(groupId: string | undefined) {
  const [byId, setById] = useState<Map<string, PublicMessage>>(new Map());
  const [hasOlder, setHasOlder] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const latest = useRef(0);

  const merge = useCallback((messages: PublicMessage[]) => {
    if (messages.length === 0) return;
    setById((prev) => {
      const next = new Map(prev);
      for (const m of messages) {
        next.set(m.id, m);
        latest.current = Math.max(latest.current, m.order);
      }
      return next;
    });
  }, []);

  const catchUp = useCallback(async () => {
    if (!groupId) return;
    let after = latest.current;
    // Pages forward until caught up; a resync after a long stall can span several pages.
    for (;;) {
      const page = await publicGroupsRelayer.getMessages(groupId, {afterOrder: after, limit: PAGE});
      merge(page.messages);
      if (!page.hasMore || page.messages.length === 0) return;
      after = page.messages[page.messages.length - 1]!.order;
    }
  }, [groupId, merge]);

  useEffect(() => {
    if (!groupId) return;
    let cancelled = false;
    let close: (() => void) | null = null;
    latest.current = 0;
    setById(new Map());
    setLoading(true);
    setError(null);

    const open = () => {
      // The relayer closes the socket right after `resync`; only one of the two reconnects.
      let resyncing = false;
      close = publicGroupsRelayer.subscribe(
        groupId,
        {
          onMessage: (m) => merge([m]),
          onWithheld: (m) => merge([m]),
          onRestored: (m) => merge([m]),
          onResync: () => {
            resyncing = true;
            void catchUp().then(() => {
              if (!cancelled) open();
            });
          },
          onClose: () => {
            if (cancelled || resyncing) return;
            setTimeout(() => {
              if (!cancelled) void catchUp().then(open);
            }, 3_000);
          },
        },
        latest.current,
      );
    };

    publicGroupsRelayer
      .getMessages(groupId, {limit: PAGE})
      .then((page) => {
        if (cancelled) return;
        merge(page.messages);
        setHasOlder(page.hasMore);
        open();
      })
      .catch((e: unknown) => !cancelled && setError(e instanceof Error ? e.message : String(e)))
      .finally(() => !cancelled && setLoading(false));

    return () => {
      cancelled = true;
      close?.();
    };
  }, [groupId, merge, catchUp]);

  const messages = useMemo(() => [...byId.values()].sort((a, b) => a.order - b.order), [byId]);

  const loadOlder = useCallback(async () => {
    if (!groupId || messages.length === 0) return;
    const page = await publicGroupsRelayer.getMessages(groupId, {beforeOrder: messages[0]!.order, limit: PAGE});
    merge(page.messages);
    setHasOlder(page.hasMore);
  }, [groupId, messages, merge]);

  return {messages, hasOlder, loadOlder, loading, error, merge};
}

export interface PublicComposerInput {
  text: string;
  replyTo?: string;
  mentions?: string[];
  files?: File[];
}

/** Signed actions for one group. Everything throws when not signed in. */
export function usePublicGroupActions(groupId: string | undefined) {
  const {client, signer} = useOptionalMessaging();
  const queryClient = useQueryClient();
  const address = signer?.toMySoAddress().toLowerCase();

  const required = useCallback(() => {
    if (!client || !signer || !groupId) throw new Error('Sign in to do that');
    return {client, signer, groupId};
  }, [client, signer, groupId]);

  const refreshMembership = useCallback(
    () => queryClient.invalidateQueries({queryKey: ['public-membership', groupId]}),
    [queryClient, groupId],
  );

  /** Runs a transaction, then polls until the relayer's chain sync reflects `until`. */
  const runTx = useCallback(
    async (build: () => Transaction, until?: () => Promise<boolean>) => {
      const {client, signer} = required();
      await signAndExecuteTransactionAndWait(client, signer, build());
      if (until) {
        for (let i = 0; i < 30 && !(await until()); i++) {
          await new Promise((r) => setTimeout(r, 1_000));
        }
      }
      await refreshMembership();
      await queryClient.invalidateQueries({queryKey: ['public-group']});
    },
    [required, refreshMembership, queryClient],
  );

  const membershipIs = useCallback(
    (member: boolean) => async () => {
      const {groupId} = required();
      return (await publicGroupsRelayer.getMembership(groupId, address!)).member === member;
    },
    [required, address],
  );

  return {
    signedIn: !!client && !!signer,
    canSignMessages: signer ? canSignPublicMessages(signer) : false,
    address,

    join: () =>
      runTx(() => required().client.messaging.publicGroups.tx.join({groupId: required().groupId}), membershipIs(true)),
    leave: () =>
      runTx(
        () => required().client.messaging.publicGroups.tx.leave({groupId: required().groupId}),
        membershipIs(false),
      ),

    send: async (input: PublicComposerInput) => {
      const {signer, groupId} = required();
      const attachments: PublicAttachmentRef[] = [];
      for (const file of input.files ?? []) {
        attachments.push(
          await publicGroupsRelayer.uploadAttachment({
            signer,
            groupId,
            mimeType: file.type,
            data: new Uint8Array(await file.arrayBuffer()),
          }),
        );
      }
      return publicGroupsRelayer.sendMessage({
        signer,
        groupId,
        text: input.text,
        replyTo: input.replyTo,
        mentions: input.mentions,
        attachments,
      });
    },
    remove: (messageId: string) => {
      const {signer, groupId} = required();
      return publicGroupsRelayer.deleteMessage({signer, groupId, messageId});
    },
    report: (reason: PublicReportReason, messageId?: string) => {
      const {signer, groupId} = required();
      return publicGroupsRelayer.report({signer, groupId, messageId, reason});
    },

    // Moderation and settings (on chain).
    ban: (member: string, untilMs: number = PUBLIC_PERMANENT_BAN) =>
      runTx(() => txOf(required(), (call, groupId) => call.ban({groupId, member, untilMs}))),
    setMuted: (member: string, muted: boolean) =>
      runTx(() => txOf(required(), (call, groupId) => call.setMuted({groupId, member, muted}))),
    setModerator: (member: string, isModerator: boolean) =>
      runTx(() => txOf(required(), (call, groupId) => call.setModerator({groupId, member, isModerator}))),
    setSlowMode: (slowModeSecs: number) =>
      runTx(() => txOf(required(), (call, groupId) => call.setSlowMode({groupId, slowModeSecs}))),
    setPostingMode: (postingMode: number) =>
      runTx(() => txOf(required(), (call, groupId) => call.setPostingMode({groupId, postingMode}))),
    setJoinMode: (joinMode: number) =>
      runTx(() => txOf(required(), (call, groupId) => call.setJoinMode({groupId, joinMode}))),
    setMemberCap: (memberCap: number) =>
      runTx(() => txOf(required(), (call, groupId) => call.setMemberCap({groupId, memberCap}))),
    setGroupData: (key: string, value: string) =>
      runTx(() => txOf(required(), (call, groupId) => call.setGroupData({groupId, key, value}))),
  };
}

type ReadyClient = NonNullable<ReturnType<typeof useOptionalMessaging>['client']>;
type PublicCall = ReadyClient['messaging']['publicGroups']['call'];

/** A transaction with one public-group call. */
function txOf(
  {client, groupId}: {client: ReadyClient; groupId: string},
  add: (call: PublicCall, groupId: string) => (tx: Transaction) => TransactionResult,
): Transaction {
  const transaction = new Transaction();
  transaction.add(add(client.messaging.publicGroups.call, groupId));
  return transaction;
}
