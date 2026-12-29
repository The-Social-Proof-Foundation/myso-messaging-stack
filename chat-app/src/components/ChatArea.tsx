import {
  useState,
  useRef,
  useEffect,
  useLayoutEffect,
  useCallback,
  useMemo,
  type MutableRefObject,
  type ReactNode,
} from 'react';
import type {
  ReceiptMode,
  RelayerReceiptEvent,
} from '@socialproof/myso-messaging-stack';
import { ChevronLeft, Info } from 'lucide-react';
import type { StoredGroup } from '../lib/group-store';
import { removeStoredGroup } from '../lib/group-store';
import { useRequiredMessagingClient } from '../contexts/MessagingClientContext';
import { signAndExecuteTransactionAndWait } from '../lib/sign-and-wait';
import { useMessages } from '../hooks/useMessages';
import type { VerifiableMessage } from '../lib/agents/rooms';
import { useAgentMemoryReply } from '../hooks/agents/useAgentMemoryReply';
import { AgentActionPermissionDialog } from './agents/AgentActionPermissionDialog';
import { useAnchorMessage } from '../hooks/agents/useAnchorMessage';
import { useGroupDigests } from '../hooks/agents';
import { anchoredMessageIds } from '../lib/agents/anchor';
import { withQueued } from '../lib/agents/reply-status';
import { matchDigestsToMessages } from '../lib/agents/rooms';
import { useRepairAgentChatSend } from '../hooks/agents/useAgentChatActions';
import { useAgentNamesByAddress } from '../hooks/agents/useSubAgents';
import { useAgentOrganizationLabel } from '../hooks/agents/useAgentOrganizationLabel';
import { conversationPeerLabel, isKnownAgentAddress, knownAgentAddressSet } from '../lib/agents/agent-display-name';
import { normalizeMetadataHex } from '../lib/agents/agent-chats';
import { usePaidDmGate } from '../hooks/usePaidDmGate';
import { usePermissions } from '../hooks/usePermissions';
import { useWalletAvatarMap } from '../hooks/useWalletAvatarMap';
import { MysoAmount } from './agents/MysoAmount';
import { formatMistAmount } from '../lib/agents/format';
import { MessageBubble } from './MessageBubble';
import { SystemMessage } from './SystemMessage';
import { MessageInput } from './MessageInput';
import { TypingIndicator } from './TypingIndicator';
import { AdminPanel } from './AdminPanel';
import { PaymentConfirmDialog } from './PaymentConfirmDialog';
import { PaymentComposeDialog, type PaymentComposeMode } from './PaymentComposeDialog';
import { isPaymentKind } from '../lib/chat-payments';
import { useGroupMemberLabels } from '../hooks/useGroupMemberLabels';
import { useDisplayGroupTitle } from '../hooks/useDisplayGroupTitle';
import { dmPeerPresenceStatus } from '../lib/presence-utils';
import { dmPeerAddress } from '../lib/wallet-profile';
import {
  computeTimeMarkers,
  formatBeginningCreated,
  formatDaySeparator,
} from '../lib/message-time';
import {
  isSystemActorMembershipEvent,
  planTimelineMemberJoinedDisplay,
} from '../lib/system-message-copy';
import { useIsMobileNav } from '../hooks/useMediaQuery';
import { useSelfAddresses } from '../hooks/useSelfAddresses';
import {
  chatInfoWidthBand,
  type ChatInfoWidthBand,
} from '../lib/chat-layout';
import {
  REACTION_CHIP_CLEARANCE_PX,
  estimatedBubbleWidth,
  needsClearance,
  visibleReactionCount,
} from '../lib/reaction-stack-clearance';

interface ChatAreaProps {
  selectedGroup: StoredGroup | null;
  onLeaveGroup?: () => void;
  /** "Add people" in a DM: open a new group with these members preselected. */
  onAddPeopleToDm?: (members: string[]) => void;
  /** The chat was archived (for everyone, or for you only in a DM). */
  onGroupArchived?: () => void;
  /** Called after the read watermark advances — clears the sidebar badge. */
  onReadStateChanged?: (groupId: string) => void;
  /** Called when a message is sent or received in the open thread. */
  onGroupActivity?: (order: number) => void;
  /**
   * Parent registers user-feed `receipt.updated` here so open-thread ticks
   * update when the group socket is not the delivery path.
   */
  receiptApplyRef?: MutableRefObject<
    ((event: RelayerReceiptEvent) => void) | null
  >;
  /** Phone stack: return to the conversation list (clears selection). */
  onMobileBack?: () => void;
  devAgentPanel?: ReactNode;
  /**
   * Renders below the thread with the messages currently loaded; used by agent rooms to show
   * on-chain digest verification beside the conversation.
   */
  roomVerifier?: (
    messages: readonly VerifiableMessage[],
    helpers: { labelFor: (address: string) => string; onSelectMessage: (messageId: string) => void },
  ) => ReactNode;
  /** Agent-chat creator addresses, so foreign agents still get an orb. */
  agentCreatorActors?: readonly (string | null | undefined)[];
  /** Organization this room belongs to, shown above members in the info panel. */
  organization?: { name: string; detail: string } | null;
  onOpenOrganization?: () => void;
}

/** Case-insensitive MySo address compare (0x-prefixed hex). */
function sameAddress(a?: string | null, b?: string | null): boolean {
  if (!a || !b) return false;
  return a.toLowerCase() === b.toLowerCase();
}

type PackTimelineMessage = {
  messageId: string;
  senderAddress?: string | null;
  kind?: string | null;
  isDeleted?: boolean;
};

/** Fixed width of the payment status card (px) — keeps reaction clearance estimates stable. */
const PAYMENT_CARD_WIDTH_PX = 260;

/**
 * Walk neighbors for pack chrome, skipping same-sender tombstones so tip
 * ownership moves to the surviving last bubble after a tip delete.
 */
function packNeighborIndex(
  messages: PackTimelineMessage[],
  fromIndex: number,
  direction: -1 | 1,
  senderAddress: string | undefined | null,
): number | null {
  let i = fromIndex + direction;
  while (i >= 0 && i < messages.length) {
    const candidate = messages[i]!;
    if (
      candidate.isDeleted &&
      sameAddress(candidate.senderAddress, senderAddress)
    ) {
      i += direction;
      continue;
    }
    return i;
  }
  return null;
}

function lastNonDeletedIndex(messages: PackTimelineMessage[]): number {
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i]!;
    if (!m.isDeleted && m.kind !== 'system') return i;
  }
  return -1;
}

/** Wrapper that requires a UUID to render the chat. */
export function ChatArea({
  selectedGroup,
  onLeaveGroup,
  onAddPeopleToDm,
  onGroupArchived,
  onReadStateChanged,
  onGroupActivity,
  receiptApplyRef,
  onMobileBack,
  devAgentPanel,
  roomVerifier,
  agentCreatorActors,
  organization,
  onOpenOrganization,
}: Readonly<ChatAreaProps>) {
  if (!selectedGroup) {
    return (
      <div className="relative flex min-w-0 flex-1 flex-col">
        {onMobileBack ? (
          <div className="relative flex h-14 shrink-0 items-center border-b border-secondary-200/40 bg-white/65 px-2 backdrop-blur-xl dark:border-secondary-700/40 dark:bg-secondary-950/55">
            <button
              type="button"
              onClick={onMobileBack}
              aria-label="Back to conversations"
              className="inline-flex h-11 min-w-11 items-center justify-center gap-0.5 rounded-full px-2 text-sm font-medium text-secondary-600 hover:bg-secondary-100/80 dark:text-secondary-300 dark:hover:bg-secondary-800/80"
            >
              <ChevronLeft className="h-5 w-5 shrink-0" strokeWidth={2} />
              <span className="pr-1">Back</span>
            </button>
          </div>
        ) : null}
        <div className="flex flex-1 items-center justify-center">
          <p className="text-secondary-400 dark:text-secondary-500">
            Please select a conversation.
          </p>
        </div>
      </div>
    );
  }

  // Groups discovered via events may not have a UUID
  if (!selectedGroup.uuid) {
    return (
      <div className="flex flex-1 flex-col">
        <DisplayChatHeader
          officialName={selectedGroup.name}
          onMobileBack={onMobileBack}
        />
        <div className="flex flex-1 items-center justify-center px-8 text-center">
          <p className="text-sm text-secondary-400 dark:text-secondary-500">
            This group was discovered via on-chain events.
            <br />
            Chatting requires the group UUID — try joining via an invite link.
          </p>
        </div>
      </div>
    );
  }

  return (
    <ChatView
      key={selectedGroup.uuid}
      group={selectedGroup}
      onLeaveGroup={onLeaveGroup}
      onAddPeopleToDm={onAddPeopleToDm}
      onGroupArchived={onGroupArchived}
      onReadStateChanged={onReadStateChanged}
      onGroupActivity={onGroupActivity}
      receiptApplyRef={receiptApplyRef}
      onMobileBack={onMobileBack}
      devAgentPanel={devAgentPanel}
      roomVerifier={roomVerifier}
      agentCreatorActors={agentCreatorActors}
      organization={organization}
      onOpenOrganization={onOpenOrganization}
    />
  );
}

type DmPresenceView =
  | { kind: 'online' }
  | { kind: 'lastOnline'; label: string }
  | null;

/** Header title: 1:1 → peer label; groups → official name minus self. */
function DisplayChatHeader(
  props: Readonly<{
    officialName: string;
    memberAddresses?: readonly string[];
    dmPresence?: DmPresenceView;
    dmPeer?: string | null;
    peerIsAgent?: boolean;
    permissionsLoading?: boolean;
    onToggleAdmin?: () => void;
    adminPanelOpen?: boolean;
    onMobileBack?: () => void;
    recoveryEnabled?: boolean;
    restoring?: boolean;
    onRestoreHistory?: () => void;
  }>,
) {
  const { officialName, memberAddresses = [], dmPeer, peerIsAgent, ...rest } = props;
  const name = useDisplayGroupTitle(officialName, memberAddresses);
  const agentInfo = useAgentOrganizationLabel(dmPeer);
  return (
    <ChatHeader
      name={name}
      isAgent={Boolean(peerIsAgent) || agentInfo.isAgent}
      organizationName={agentInfo.organizationName}
      {...rest}
    />
  );
}

function ChatHeader({
  name,
  isAgent,
  organizationName,
  dmPresence,
  permissionsLoading,
  onToggleAdmin,
  adminPanelOpen,
  onMobileBack,
  recoveryEnabled,
  restoring,
  onRestoreHistory,
}: Readonly<{
  name: string;
  isAgent?: boolean;
  organizationName?: string | null;
  dmPresence?: DmPresenceView;
  permissionsLoading?: boolean;
  onToggleAdmin?: () => void;
  adminPanelOpen?: boolean;
  onMobileBack?: () => void;
  recoveryEnabled?: boolean;
  restoring?: boolean;
  onRestoreHistory?: () => void;
}>) {
  return (
    <div className="relative flex min-h-14 shrink-0 items-center justify-center border-b border-secondary-200/40 bg-white/65 px-5 py-2 backdrop-blur-xl md:h-14 md:py-0 dark:border-secondary-700/40 dark:bg-secondary-950/55">
      {onMobileBack ? (
        <button
          type="button"
          onClick={onMobileBack}
          aria-label="Back to conversations"
          className="absolute left-2 top-1/2 z-10 inline-flex h-11 min-w-11 -translate-y-1/2 items-center justify-center gap-0.5 rounded-full px-2 text-sm font-medium text-secondary-600 hover:bg-secondary-100/80 dark:text-secondary-300 dark:hover:bg-secondary-800/80"
        >
          <ChevronLeft className="h-5 w-5 shrink-0" strokeWidth={2} />
          <span className="pr-1">Back</span>
        </button>
      ) : null}
      <div
        className={`flex min-w-0 flex-col items-center gap-1 text-center ${
          onMobileBack
            ? 'mx-auto w-full max-w-[calc(100%-9.5rem)] md:max-w-[min(100%,20rem)]'
            : 'max-w-[min(100%,20rem)]'
        }`}
      >
        <div className="flex w-full min-w-0 items-center justify-center gap-1.5">
          <h3 className="min-w-0 truncate text-[15px] font-semibold leading-tight tracking-tight text-secondary-900 dark:text-secondary-100">
            {name}
          </h3>
          {isAgent ? (
            <span className="shrink-0 rounded-[3px] bg-primary-500/10 px-1.5 py-[3px] text-[9px] font-semibold uppercase leading-none tracking-[0.08em] text-primary-600 ring-1 ring-inset ring-primary-500/25 dark:bg-white/[0.06] dark:text-secondary-200 dark:ring-white/15">
              Agent
            </span>
          ) : null}
        </div>
        {isAgent ? (
          organizationName ? (
            <span className="w-full truncate text-[11px] leading-none text-secondary-400 dark:text-secondary-500">
              member of: {organizationName}
            </span>
          ) : null
        ) : permissionsLoading ? (
          <span className="text-[11px] leading-none text-secondary-400 dark:text-secondary-500">
            Checking permissions…
          </span>
        ) : dmPresence?.kind === 'online' ? (
          <span className="flex items-center justify-center gap-1.5 text-[11px] leading-none text-secondary-400 dark:text-secondary-500">
            <span className="inline-block h-1.5 w-1.5 rounded-full bg-green-500" />
            online
          </span>
        ) : dmPresence?.kind === 'lastOnline' ? (
          <span className="text-[11px] leading-none text-secondary-400 dark:text-secondary-500">
            last online {dmPresence.label}
          </span>
        ) : null}
      </div>
      <div className="absolute right-2 top-1/2 z-10 flex -translate-y-1/2 items-center gap-1 md:right-4">
        {recoveryEnabled && onRestoreHistory ? (
          <button
            type="button"
            onClick={onRestoreHistory}
            disabled={restoring}
            aria-label="Restore history"
            title="Restore history from archive"
            className="inline-flex h-11 min-h-11 items-center rounded-full px-3 py-1.5 text-xs font-medium text-secondary-500 hover:bg-secondary-100/80 disabled:opacity-50 dark:text-secondary-400 dark:hover:bg-secondary-800/80 md:h-auto md:min-h-0"
          >
            {restoring ? 'Restoring…' : 'Restore'}
          </button>
        ) : null}
        {onToggleAdmin && (
          <button
            type="button"
            onClick={onToggleAdmin}
            aria-label="Group info"
            title="Group info"
            className={`inline-flex h-11 min-h-11 items-center gap-1.5 rounded-full px-3 py-1.5 text-xs font-medium md:h-auto md:min-h-0 ${
              adminPanelOpen
                ? 'bg-bubble-sent/10 text-bubble-sent dark:bg-bubble-sent-dark/20 dark:text-bubble-sent-dark'
                : 'text-secondary-500 hover:bg-secondary-100/80 dark:text-secondary-400 dark:hover:bg-secondary-800/80'
            }`}
          >
            <Info
              className="h-5 w-5 shrink-0 md:h-3.5 md:w-3.5"
              strokeWidth={2}
            />
            <span className="hidden md:inline">Info</span>
          </button>
        )}
      </div>
    </div>
  );
}

/** Inner component that renders when we have a valid UUID. */
function ChatView({
  group,
  onLeaveGroup,
  onAddPeopleToDm,
  onGroupArchived,
  onReadStateChanged,
  onGroupActivity,
  receiptApplyRef,
  onMobileBack,
  devAgentPanel,
  roomVerifier,
  agentCreatorActors = [],
  organization = null,
  onOpenOrganization,
}: Readonly<{
  group: StoredGroup;
  onLeaveGroup?: () => void;
  onAddPeopleToDm?: (members: string[]) => void;
  onGroupArchived?: () => void;
  onReadStateChanged?: (groupId: string) => void;
  onGroupActivity?: (order: number) => void;
  receiptApplyRef?: MutableRefObject<
    ((event: RelayerReceiptEvent) => void) | null
  >;
  onMobileBack?: () => void;
  devAgentPanel?: ReactNode;
  roomVerifier?: (
    messages: readonly VerifiableMessage[],
    helpers: { labelFor: (address: string) => string; onSelectMessage: (messageId: string) => void },
  ) => ReactNode;
  agentCreatorActors?: readonly (string | null | undefined)[];
  organization?: { name: string; detail: string } | null;
  onOpenOrganization?: () => void;
}>) {
  const { client, signer } = useRequiredMessagingClient();
  const myAddress = signer.toMySoAddress();
  // Earlier sign-ins used other addresses; their messages are still mine.
  const self = useSelfAddresses();
  const { permissions, loading: permissionsLoading, refresh: refreshPermissions } =
    usePermissions(group.groupId);
  useRepairAgentChatSend({
    groupId: group.groupId,
    canSend: permissions.canSend,
    permissionsLoading,
    refreshPermissions,
  });
  const isMobileNav = useIsMobileNav();
  const [adminPanelOpen, setAdminPanelOpen] = useState(false);
  /** Set only after Details prefs toggle so useMessages can keep its loaded mode. */
  const [receiptModeOverride, setReceiptModeOverride] = useState<
    ReceiptMode | undefined
  >(undefined);
  const chatShellRef = useRef<HTMLDivElement>(null);
  const chatColumnRef = useRef<HTMLDivElement>(null);
  const adminPanelOpenRef = useRef(adminPanelOpen);
  adminPanelOpenRef.current = adminPanelOpen;
  const infoWidthBandRef = useRef<ChatInfoWidthBand | null>(null);
  /** User closed Info while wide — honor until the shell leaves the wide band. */
  const infoDismissedWhileWideRef = useRef(false);
  const {
    labelFor,
    memberAddresses,
    refresh: refreshMemberLabels,
  } = useGroupMemberLabels(group.groupId, {
    refreshKey: adminPanelOpen ? 1 : 0,
  });

  const toggleAdminPanel = useCallback(() => {
    setAdminPanelOpen((open) => {
      const next = !open;
      if (!next && infoWidthBandRef.current === 'wide') {
        infoDismissedWhileWideRef.current = true;
      }
      if (next) infoDismissedWhileWideRef.current = false;
      return next;
    });
  }, []);

  // Auto info: narrow → close, wide → open (unless user dismissed), mid → manual.
  useLayoutEffect(() => {
    if (isMobileNav) return;
    const shell = chatShellRef.current;
    if (!shell) return;
    infoWidthBandRef.current = null;
    infoDismissedWhileWideRef.current = false;

    const applyBand = () => {
      const shellWidth = shell.clientWidth;
      // Skip pre-layout zeros so we don't lock into "narrow" forever.
      if (shellWidth < 80) return;
      const chatWidth = chatColumnRef.current?.clientWidth ?? shellWidth;
      const band = chatInfoWidthBand(
        shellWidth,
        chatWidth,
        adminPanelOpenRef.current,
      );
      const prev = infoWidthBandRef.current;
      infoWidthBandRef.current = band;

      if (band !== 'wide') {
        infoDismissedWhileWideRef.current = false;
      }

      if (band === 'narrow') {
        setAdminPanelOpen(false);
      } else if (
        band === 'wide' &&
        !infoDismissedWhileWideRef.current &&
        (prev !== 'wide' || !adminPanelOpenRef.current)
      ) {
        // Open on enter-wide and whenever wide but currently closed (e.g. mount).
        setAdminPanelOpen(true);
      }
    };

    applyBand();
    const ro = new ResizeObserver(() => {
      requestAnimationFrame(applyBand);
    });
    ro.observe(shell);
    const column = chatColumnRef.current;
    if (column) ro.observe(column);
    return () => ro.disconnect();
  }, [isMobileNav, group.groupId]);
  const paidGate = usePaidDmGate(group);
  const scrollRef = useRef<HTMLDivElement>(null);
  /** Measured bubble column widths for reaction stack clearance refine. */
  const [measuredBubbleWidths, setMeasuredBubbleWidths] = useState<
    Map<string, number>
  >(() => new Map());
  const [scrollContentWidth, setScrollContentWidth] = useState(0);

  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const update = () => setScrollContentWidth(el.clientWidth);
    update();
    if (typeof ResizeObserver === 'undefined') {
      window.addEventListener('resize', update);
      return () => window.removeEventListener('resize', update);
    }
    const ro = new ResizeObserver(() => update());
    ro.observe(el);
    return () => ro.disconnect();
  }, [group.groupId]);

  // Drop stale measurements when the thread changes.
  useEffect(() => {
    setMeasuredBubbleWidths(new Map());
  }, [group.groupId]);

  const onBubbleWidthChange = useCallback((messageId: string, width: number) => {
    setMeasuredBubbleWidths((prev) => {
      if (prev.get(messageId) === width) return prev;
      const next = new Map(prev);
      next.set(messageId, width);
      return next;
    });
  }, []);
  /**
   * Snapshot right before older messages merge (post-fetch). Restored in
   * useLayoutEffect so mid-flight scroll isn’t snapped back.
   */
  const olderScrollAnchorRef = useRef<{
    height: number;
    top: number;
    oldestId: string | null;
  } | null>(null);
  const oldestMessageIdRef = useRef<string | null>(null);

  const captureOlderScrollAnchor = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    olderScrollAnchorRef.current = {
      height: el.scrollHeight,
      top: el.scrollTop,
      oldestId: oldestMessageIdRef.current,
    };
  }, []);

  /** The single other member of a 1:1 DM (null in groups). Payments are DM-only. */
  const dmPeer = useMemo(
    () => dmPeerAddress(memberAddresses, [myAddress, ...self.aliases]),
    [memberAddresses, myAddress, self.aliases],
  );
  const [paymentCompose, setPaymentCompose] = useState<PaymentComposeMode | null>(null);

  const tickPeerAddresses = useMemo(() => {
    return dmPeer ? [dmPeer] : undefined;
  }, [dmPeer]);

  const {
    messages,
    loading,
    sending,
    claiming,
    error,
    hasMore,
    loadingOlder,
    reactions,
    typingMembers,
    onlineMembers,
    presenceRecords,
    tickForOrder,
    applyReceiptEvent,
    initialReadUpto,
    sendMessage,
    editMessage,
    deleteMessage,
    toggleReaction,
    sendTyping,
    loadMore,
    recoveryEnabled,
    restoring,
    restoreHistory,
    paymentRequired,
    paying,
    paymentError,
    confirmPayment,
    cancelPayment,
    paymentBusy,
    sendTokenTransfer,
    sendPaymentRequest,
    confirmPaymentRequest,
    respondToPaymentRequest,
  } = useMessages(group.uuid, group.groupId, {
    onReadStateChanged,
    claimPending: paidGate.claimPending,
    onGroupActivity,
    onBeforeOlderMessagesApply: captureOlderScrollAnchor,
    receiptMode: receiptModeOverride,
    tickPeerAddresses,
  });
  const memoryReply = useAgentMemoryReply(group.groupId, group.uuid, {
    historyLength: messages.length,
    thread: messages
      .filter((m) => m.kind !== 'system' && !m.isDeleted)
      .slice(-14)
      .map((m) => ({senderAddress: m.senderAddress, text: m.text})),
  });
  const composerError = memoryReply.error ?? error;

  // Agent chats can anchor an agent message on-chain; the Info panel's Verify section lists them.
  const anchoringAvailable = Boolean(roomVerifier);
  const anchorDigests = useGroupDigests(anchoringAvailable ? group.groupId : null);
  const anchoredByMessage = useMemo(
    () => anchoredMessageIds(matchDigestsToMessages(anchorDigests.digests, messages, {groupUuid: group.uuid})),
    [anchorDigests.digests, messages, group.uuid],
  );
  const anchorMessage = useAnchorMessage(group.groupId, group.uuid, myAddress, {
    enabled: anchoringAvailable,
  });

  const systemObjectAddresses = useMemo(
    () => client.messaging.derive.systemObjectAddresses(),
    [client],
  );

  /** Hide GroupLeaver/GroupManager join/leave rows persisted before relayer filter. */
  const timelineMessages = useMemo(
    () =>
      messages.filter((m) => {
        if (m.kind !== 'system' || !m.system) return true;
        return !isSystemActorMembershipEvent(m.system, systemObjectAddresses);
      }),
    [messages, systemObjectAddresses],
  );

  useEffect(() => {
    if (!receiptApplyRef) return;
    receiptApplyRef.current = applyReceiptEvent;
    return () => {
      receiptApplyRef.current = null;
    };
  }, [receiptApplyRef, applyReceiptEvent]);

  oldestMessageIdRef.current = timelineMessages[0]?.messageId ?? null;

  const profileAddresses = useMemo(() => {
    const addrs = new Set<string>();
    for (const m of messages) {
      if (m.senderAddress) addrs.add(m.senderAddress);
      if (m.system?.member) addrs.add(m.system.member);
      if (m.system?.actor) addrs.add(m.system.actor);
    }
    for (const address of typingMembers) {
      if (address) addrs.add(address);
    }
    for (const entries of reactions.values()) {
      for (const entry of entries) {
        for (const reactor of entry.reactors) {
          if (reactor) addrs.add(reactor);
        }
      }
    }
    for (const address of memberAddresses) {
      if (address) addrs.add(address);
    }
    return [...addrs];
  }, [messages, reactions, typingMembers, memberAddresses]);
  const {
    photoFor,
    labelFor: profileLabelFor,
    headerTitleFor,
    ringFor,
  } = useWalletAvatarMap(profileAddresses);
  const agentNames = useAgentNamesByAddress();
  const knownAgents = useMemo(() => {
    const known = new Set(
      knownAgentAddressSet([...agentNames.keys()], agentCreatorActors),
    );
    for (const message of messages) {
      if (!message.isAgentMessage) continue;
      const key = normalizeMetadataHex(message.senderAddress);
      if (key) known.add(key);
    }
    return known;
  }, [agentNames, agentCreatorActors, messages]);
  const agentAddress = useCallback(
    (address: string) => isKnownAgentAddress(address, knownAgents),
    [knownAgents],
  );
  const displayLabelFor = useCallback(
    (addr: string) =>
      conversationPeerLabel(
        addr,
        agentNames,
        headerTitleFor(addr) || profileLabelFor(addr) || labelFor(addr),
      ) ?? labelFor(addr),
    [agentNames, headerTitleFor, profileLabelFor, labelFor],
  );
  const memberLabelFor = useCallback(
    (addr: string) =>
      conversationPeerLabel(addr, agentNames, profileLabelFor(addr)) ??
      profileLabelFor(addr),
    [agentNames, profileLabelFor],
  );

  /** Humans for DM join backfill (exclude system actors). */
  const humanMemberAddresses = useMemo(() => {
    const system = systemObjectAddresses;
    return memberAddresses.filter((a) => {
      const key = a.toLowerCase();
      for (const s of system) {
        if (s.toLowerCase() === key) return false;
      }
      return true;
    });
  }, [memberAddresses, systemObjectAddresses]);

  const joinDisplayPlan = useMemo(
    () =>
      planTimelineMemberJoinedDisplay(
        timelineMessages,
        displayLabelFor,
        humanMemberAddresses,
      ),
    [timelineMessages, displayLabelFor, humanMemberAddresses],
  );

  // The agent answers from this client, so no typing event arrives for it: show it as typing while
  // its reply is in flight.
  // Between queued answers `replying` blinks off for a moment; keep the line steady unless the
  // agent is only waiting on an approval.
  const agentWorking =
    memoryReply.replying || (memoryReply.queued > 0 && !memoryReply.pendingAction);
  const agentReplyAddresses = agentWorking
    ? memberAddresses.filter((a) => agentAddress(a) && !self.isMine(a))
    : [];
  const typingAddresses = [
    ...typingMembers,
    ...agentReplyAddresses.filter((a) => !typingMembers.some((t) => sameAddress(t, a))),
  ];

  const typingTypers = typingAddresses.map((address) => {
    const ring = ringFor(address);
    return {
      address,
      label: memberLabelFor(address),
      avatarSrc: photoFor(address),
      showRing: ring.showRing,
      ringPercent: ring.ringPercent,
      orb: agentAddress(address),
      status: agentAddress(address) ? withQueued(memoryReply.status, memoryReply.queued) : null,
    };
  });

  /**
   * Same-sender typers join the tip pack only when the latest message is from
   * that peer (not after our own tip — that starts a new turn with avatar).
   */
  const timeMarkers = useMemo(
    () => computeTimeMarkers(timelineMessages),
    [timelineMessages],
  );

  const {stackTypers, newPackTypers} = useMemo(() => {
    const tipIdx = lastNonDeletedIndex(timelineMessages);
    const tip = tipIdx >= 0 ? timelineMessages[tipIdx] : undefined;
    const tipIsPeer =
      Boolean(tip?.senderAddress) && !self.isMine(tip!.senderAddress);
    if (!tip || !tipIsPeer) {
      return {stackTypers: [] as typeof typingTypers, newPackTypers: typingTypers};
    }
    const stack: typeof typingTypers = [];
    const fresh: typeof typingTypers = [];
    for (const t of typingTypers) {
      if (sameAddress(t.address, tip.senderAddress)) stack.push(t);
      else fresh.push(t);
    }
    return {stackTypers: stack, newPackTypers: fresh};
  }, [typingTypers, timelineMessages, self]);

  const dmPresence = useMemo((): DmPresenceView => {
    const peer = dmPeerAddress(memberAddresses, [myAddress, ...self.aliases]);
    if (!peer) return null;
    const status = dmPeerPresenceStatus(presenceRecords, peer);
    if (status.kind === 'online') return { kind: 'online' };
    if (status.kind === 'lastOnline') {
      return { kind: 'lastOnline', label: status.label };
    }
    return null;
  }, [memberAddresses, myAddress, self.aliases, presenceRecords]);

  const [leaving, setLeaving] = useState(false);
  const [leaveError, setLeaveError] = useState<string | null>(null);

  const handleLeave = useCallback(async () => {
    setLeaving(true);
    setLeaveError(null);

    try {
      // PermissionsAdmin cannot call messaging::leave — self-remove instead.
      if (permissions.isAdmin) {
        if (!myAddress) {
          throw new Error('Wallet address unavailable.');
        }
        const tx = client.groups.tx.removeMember({
          groupId: group.groupId,
          member: myAddress,
        });
        await signAndExecuteTransactionAndWait(client, signer, tx);
      } else {
        const tx = client.messaging.tx.leave({
          groupId: group.groupId,
        });
        await signAndExecuteTransactionAndWait(client, signer, tx);
      }

      // Remove from localStorage and deselect
      removeStoredGroup(group.uuid);
      onLeaveGroup?.();
    } catch (err) {
      console.error('Failed to leave group:', err);
      setLeaveError(
        err instanceof Error ? err.message : 'Failed to leave group.',
      );
      throw err;
    } finally {
      setLeaving(false);
    }
  }, [client, group, signer, onLeaveGroup, permissions.isAdmin, myAddress]);

  const bottomRef = useRef<HTMLDivElement>(null);
  const [isAtBottom, setIsAtBottom] = useState(true);
  const prevMessageCountRef = useRef(0);
  const didInitialScrollRef = useRef(false);

  /**
   * While our own smooth scroll is animating, the thread is momentarily "not at the bottom".
   * Without this, the next message that lands mid-animation would skip its scroll.
   */
  const programmaticScrollUntilRef = useRef(0);
  /** Whether the reader is at the bottom, readable without waiting for a render. */
  const atBottomRef = useRef(true);
  atBottomRef.current = isAtBottom;
  const PROGRAMMATIC_SCROLL_MS = 800;
  /** A reply typing itself out grows the thread; a reader at the bottom stays at the bottom. */
  const revealGrow = useCallback(() => {
    if (!atBottomRef.current) return;
    const el = scrollRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, []);
  const scrollToBottomSmooth = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    programmaticScrollUntilRef.current = Date.now() + PROGRAMMATIC_SCROLL_MS;
    el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
  }, []);
  /** A wheel / touch means the reader took over; stop treating scrolls as ours. */
  const cancelProgrammaticScroll = useCallback(() => {
    programmaticScrollUntilRef.current = 0;
  }, []);

  /** Land on first unread (order > watermark) or the bottom of the thread. */
  const performOpenScroll = useCallback(() => {
    const el = scrollRef.current;
    if (!el || messages.length === 0) return;

    // readUpto === 0 means no watermark yet (or fetch failed) → open at bottom.
    const firstUnread =
      initialReadUpto > 0
        ? messages.find((m) => m.order > initialReadUpto)
        : undefined;
    if (firstUnread) {
      const node = el.querySelector(
        `[data-message-order="${firstUnread.order}"]`,
      );
      if (node instanceof HTMLElement) {
        // Align unread near the top, below the sticky header (~3.5rem).
        const headerOffset = 56;
        const delta =
          node.getBoundingClientRect().top -
          el.getBoundingClientRect().top -
          headerOffset;
        el.scrollTop = Math.max(0, el.scrollTop + delta);
        return;
      }
    }
    el.scrollTop = el.scrollHeight;
  }, [messages, initialReadUpto]);

  // Track whether the user is scrolled to the bottom
  const handleScroll = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    const threshold = 60; // px tolerance
    const atBottom =
      el.scrollHeight - el.scrollTop - el.clientHeight < threshold;
    if (!atBottom && Date.now() < programmaticScrollUntilRef.current) return;
    setIsAtBottom(atBottom);
  }, []);

  // Initial open: watermark scroll (or bottom), with a layout retry for late height
  useLayoutEffect(() => {
    if (loading || messages.length === 0 || didInitialScrollRef.current) {
      return;
    }
    didInitialScrollRef.current = true;
    prevMessageCountRef.current = messages.length;

    performOpenScroll();
    const prevHeight = scrollRef.current?.scrollHeight ?? 0;
    const raf = requestAnimationFrame(() => {
      const el = scrollRef.current;
      if (!el) return;
      if (el.scrollHeight !== prevHeight || el.scrollTop < 8) {
        performOpenScroll();
      }
      handleScroll();
    });
    return () => cancelAnimationFrame(raf);
  }, [loading, messages.length, performOpenScroll, handleScroll]);

  // After older pages prepend, pin the viewport to the post-fetch anchor.
  useLayoutEffect(() => {
    const el = scrollRef.current;
    const anchor = olderScrollAnchorRef.current;
    if (!el || !anchor) return;
    const oldestId = messages[0]?.messageId ?? null;
    // Wait until the oldest row changes — that’s the prepend, not a tip append.
    if (oldestId === anchor.oldestId) return;

    const apply = () => {
      const node = scrollRef.current;
      if (!node) return;
      const diff = node.scrollHeight - anchor.height;
      if (diff > 0) {
        node.scrollTop = anchor.top + diff;
      }
    };
    apply();
    // Second pass after late cell height (images / fonts), same idea as iOS.
    const raf = requestAnimationFrame(apply);
    olderScrollAnchorRef.current = null;
    prevMessageCountRef.current = messages.length;
    handleScroll();
    return () => cancelAnimationFrame(raf);
  }, [messages.length, messages[0]?.messageId, handleScroll]);

  // Drop a stale anchor if the older fetch finished without a prepend.
  useEffect(() => {
    if (loadingOlder) return;
    if (!olderScrollAnchorRef.current) return;
    const id = requestAnimationFrame(() => {
      // Still waiting on oldestId change → fetch was a no-op / duplicate page.
      olderScrollAnchorRef.current = null;
    });
    return () => cancelAnimationFrame(id);
  }, [loadingOlder]);

  // Auto-scroll when a new message lands. The arrow is the rule: while the scroll-down arrow
  // shows (the reader is up in history) we never move them; with no arrow we follow the thread.
  // The one exception is a message the reader just sent, which always takes them to it.
  useEffect(() => {
    // Never tip-scroll while restoring an older-page anchor.
    if (olderScrollAnchorRef.current) {
      prevMessageCountRef.current = messages.length;
      return;
    }
    const latest = messages[messages.length - 1];
    const sentByMe = Boolean(latest && myAddress && sameAddress(latest.senderAddress, myAddress));
    if (
      !didInitialScrollRef.current ||
      messages.length === 0 ||
      messages.length <= prevMessageCountRef.current ||
      (!isAtBottom && !sentByMe)
    ) {
      prevMessageCountRef.current = messages.length;
      return;
    }
    prevMessageCountRef.current = messages.length;
    // Committing to the bottom now, so what lands next (agent thinking, a reply) follows too.
    setIsAtBottom(true);
    scrollToBottomSmooth();
  }, [messages.length, isAtBottom, scrollToBottomSmooth, myAddress]);

  // Keep the typing bubble / agent thinking line visible, but only for a reader at the bottom.
  useEffect(() => {
    if (isAtBottom && typingAddresses.length > 0 && didInitialScrollRef.current) {
      scrollToBottomSmooth();
    }
  }, [typingAddresses.length, isAtBottom, scrollToBottomSmooth]);

  // The approval panel takes room above the composer; a reader at the bottom should stay there.
  const approvalOpen = Boolean(memoryReply.pendingAction);
  useEffect(() => {
    if (!approvalOpen || !isAtBottom) return;
    const id = requestAnimationFrame(() => {
      const el = scrollRef.current;
      if (el) el.scrollTop = el.scrollHeight;
    });
    return () => cancelAnimationFrame(id);
  }, [approvalOpen, isAtBottom]);

  // Infinite scroll: load older when the top sentinel enters the scrollport.
  const olderSentinelRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const root = scrollRef.current;
    const sentinel = olderSentinelRef.current;
    if (!root || !sentinel || loading || !hasMore) return;

    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting) && !loadingOlder) {
          void loadMore();
        }
      },
      {root, rootMargin: '80px 0px 0px 0px', threshold: 0},
    );
    observer.observe(sentinel);
    return () => observer.disconnect();
  }, [loading, hasMore, loadingOlder, loadMore, messages.length]);

  const scrollToBottom = useCallback(() => {
    scrollToBottomSmooth();
  }, [scrollToBottomSmooth]);

  /** Jump to a message from the Info panel's Verify list and flash it so the eye finds it. */
  const scrollToMessage = useCallback(
    (messageId: string) => {
      const target = messages.find((m) => m.messageId === messageId);
      if (!target) return;
      // On mobile the chat is hidden while Info is open, so show it first. On desktop the drawer
      // stays open: closing it would resize the thread and throw the scroll off.
      if (isMobileNav) setAdminPanelOpen(false);
      programmaticScrollUntilRef.current = Date.now() + PROGRAMMATIC_SCROLL_MS;
      requestAnimationFrame(() =>
        requestAnimationFrame(() => {
          const node = scrollRef.current?.querySelector(`[data-message-order="${target.order}"]`);
          if (!(node instanceof HTMLElement)) return;
          node.scrollIntoView({ block: 'center', behavior: 'smooth' });
          node.animate(
            [{ backgroundColor: 'rgba(250, 204, 21, 0.16)' }, { backgroundColor: 'transparent' }],
            { duration: 1800, easing: 'ease-out' },
          );
        }),
      );
    },
    [messages, isMobileNav],
  );

  return (
    <div ref={chatShellRef} className="flex min-w-0 flex-1 overflow-hidden">
      {/* On mobile, Group Info is its own full view — hide chat while open */}
      <div
        ref={chatColumnRef}
        className={`min-w-0 flex-1 flex-col ${
          adminPanelOpen ? 'hidden md:flex' : 'flex'
        }`}
      >
      {/* Messages area — header sticky so content can scroll under the blur */}
      <div
        ref={scrollRef}
        onScroll={handleScroll}
        onWheel={cancelProgrammaticScroll}
        onTouchMove={cancelProgrammaticScroll}
        className="relative flex min-w-0 flex-1 flex-col overflow-x-hidden overflow-y-auto"
        style={{overflowAnchor: 'none'}}
      >
        <div className="sticky top-0 z-30">
          <DisplayChatHeader
            officialName={group.name}
            memberAddresses={memberAddresses}
            dmPresence={dmPresence}
            dmPeer={dmPeer}
            peerIsAgent={dmPeer ? agentAddress(dmPeer) : false}
            permissionsLoading={permissionsLoading}
            onToggleAdmin={toggleAdminPanel}
            adminPanelOpen={adminPanelOpen}
            onMobileBack={onMobileBack}
            recoveryEnabled={recoveryEnabled}
            restoring={restoring}
            onRestoreHistory={() => {
              void restoreHistory();
            }}
          />
        </div>

        {/* Loading skeleton */}
        {loading && (
          <div className="flex flex-1 items-center justify-center">
            <div className="flex flex-col items-center gap-2">
              <span className="inline-block h-5 w-5 animate-spin rounded-full border-2 border-primary-500 border-t-transparent" />
            </div>
          </div>
        )}

        {/* Empty state */}
        {!loading && timelineMessages.length === 0 && (
          <div className="flex flex-1 flex-col items-center justify-center gap-3 px-6">
            <p className="text-sm text-secondary-400 dark:text-secondary-500">
              No messages yet. Send the first one!
            </p>
            {recoveryEnabled ? (
              <button
                type="button"
                onClick={() => {
                  void restoreHistory();
                }}
                disabled={restoring}
                className="text-xs font-medium text-primary-500 hover:text-primary-600 disabled:opacity-50"
              >
                {restoring ? 'Restoring history…' : 'Restore history'}
              </button>
            ) : null}
          </div>
        )}

        {/* Message list */}
        {!loading && timelineMessages.length > 0 && (
          <div className="flex flex-col pb-4 pt-6">
            {/* Older-page sentinel (iOS-style scroll-to-top paging) */}
            {hasMore ? (
              <div
                ref={olderSentinelRef}
                className="flex min-h-8 items-center justify-center py-2"
                aria-hidden={!loadingOlder}
              >
                {loadingOlder ? (
                  <span className="inline-block h-4 w-4 animate-spin rounded-full border-2 border-primary-500 border-t-transparent" />
                ) : null}
              </div>
            ) : (
              <div className="mb-4 flex flex-col items-center gap-2 px-4 pt-2 text-center">
                <p className="text-[13px] font-semibold text-secondary-600/80 dark:text-secondary-300/80">
                  Beginning of Chat
                </p>
                <p className="text-xs text-secondary-400/80 dark:text-secondary-500/70">
                  created on{' '}
                  {formatBeginningCreated(
                    group.createdAt > 0
                      ? group.createdAt
                      : timelineMessages[0]!.createdAt,
                  )}
                </p>
              </div>
            )}
            {timelineMessages.map((msg, index) => {
              const isSystem = msg.kind === 'system' && Boolean(msg.system);
              const isOwn = self.isMine(msg.senderAddress);
              const packPrevIdx = packNeighborIndex(
                timelineMessages,
                index,
                -1,
                msg.senderAddress,
              );
              const packNextIdx = packNeighborIndex(
                timelineMessages,
                index,
                1,
                msg.senderAddress,
              );
              const prev =
                packPrevIdx != null ? timelineMessages[packPrevIdx] : undefined;
              const next =
                packNextIdx != null ? timelineMessages[packNextIdx] : undefined;
              const marker = timeMarkers.get(msg.messageId);
              const nextMarker = next
                ? timeMarkers.get(next.messageId)
                : undefined;
              const prevIsSystem = prev?.kind === 'system';
              const nextIsSystem = next?.kind === 'system';
              // Time markers and system rows cut packs (same as iOS).
              const breakAfterPrev = Boolean(marker) || prevIsSystem || isSystem;
              const breakBeforeNext =
                Boolean(nextMarker) || nextIsSystem || isSystem;
              const isFirstInGroup =
                !prev ||
                !sameAddress(prev.senderAddress, msg.senderAddress) ||
                breakAfterPrev;
              // Same-sender typing owns pack tip chrome — tip message is mid-stack.
              // Key off last non-deleted tip so a tombstone tip does not steal chrome.
              const tipNonDeletedIdx = lastNonDeletedIndex(timelineMessages);
              const typingContinuesPack =
                index === tipNonDeletedIdx &&
                stackTypers.length > 0 &&
                !isSystem &&
                !msg.isDeleted;
              // Tombstones never own avatar/meta tip chrome.
              const isLastInGroup = msg.isDeleted
                ? false
                : typingContinuesPack
                  ? false
                  : !next ||
                    !sameAddress(next.senderAddress, msg.senderAddress) ||
                    breakBeforeNext;

              if (isSystem && msg.system) {
                if (joinDisplayPlan.hideIds.has(msg.messageId)) {
                  return null;
                }
                const joinText = joinDisplayPlan.textById.get(msg.messageId);
                return (
                  <div key={msg.messageId}>
                    {marker && (
                      <div className="my-3 flex justify-center px-4">
                        <p className="text-[13px] font-semibold text-secondary-600/80 dark:text-secondary-300/80">
                          {formatDaySeparator(msg.createdAt, {
                            includeTime: marker.includeTime,
                          })}
                        </p>
                      </div>
                    )}
                    <SystemMessage
                      system={msg.system}
                      labelFor={displayLabelFor}
                      text={joinText}
                    />
                  </div>
                );
              }

              // Same-sender stack clearance (iOS ReactionStackClearance).
              const olderSameSender = !isFirstInGroup;
              const msgReactions = reactions.get(msg.order);
              const reactionCount = visibleReactionCount(msgReactions);
              const maxBubbleW = Math.max(
                (scrollContentWidth || 360) * 0.78,
                80,
              );
              const hasImage = (msg.attachments ?? []).some((a) =>
                a.mimeType?.startsWith('image/'),
              );
              const currWidth =
                measuredBubbleWidths.get(msg.messageId) ??
                (isPaymentKind(msg.kind) && !msg.isDeleted
                  ? Math.min(PAYMENT_CARD_WIDTH_PX, maxBubbleW)
                  : estimatedBubbleWidth({
                      text: msg.isDeleted ? '' : msg.text,
                      isDeleted: msg.isDeleted,
                      hasImage,
                      maxWidth: maxBubbleW,
                    }));
              let prevWidth = 0;
              if (olderSameSender && prev && prev.kind !== 'system') {
                const prevHasImage = (prev.attachments ?? []).some((a) =>
                  a.mimeType?.startsWith('image/'),
                );
                prevWidth =
                  measuredBubbleWidths.get(prev.messageId) ??
                  (isPaymentKind(prev.kind) && !prev.isDeleted
                    ? Math.min(PAYMENT_CARD_WIDTH_PX, maxBubbleW)
                    : estimatedBubbleWidth({
                        text: prev.isDeleted ? '' : prev.text,
                        isDeleted: prev.isDeleted,
                        hasImage: prevHasImage,
                        maxWidth: maxBubbleW,
                      }));
              }
              const reactionTopClearancePx = needsClearance({
                olderSameSender,
                prevWidth,
                currWidth,
                reactionCount,
              })
                ? REACTION_CHIP_CLEARANCE_PX
                : 0;
              return (
                <div key={msg.messageId}>
                  {marker && (
                    <div className="my-3 flex justify-center px-4">
                      <p className="text-[13px] font-semibold text-secondary-600/80 dark:text-secondary-300/80">
                        {formatDaySeparator(msg.createdAt, {
                          includeTime: marker.includeTime,
                        })}
                      </p>
                    </div>
                  )}
                  <MessageBubble
                    message={msg}
                    isOwnMessage={isOwn}
                    onEdit={
                      isOwn && permissions.canEdit && !isPaymentKind(msg.kind)
                        ? editMessage
                        : undefined
                    }
                    onDelete={
                      isOwn &&
                      permissions.canDelete &&
                      msg.kind !== 'token_transfer'
                        ? deleteMessage
                        : undefined
                    }
                    onConfirmPaymentRequest={
                      dmPeer && permissions.canSend ? confirmPaymentRequest : undefined
                    }
                    onRespondPaymentRequest={
                      dmPeer && permissions.canSend ? respondToPaymentRequest : undefined
                    }
                    paymentBusy={paymentBusy}
                    reactions={msgReactions}
                    onToggleReaction={
                      permissions.canSend ? toggleReaction : undefined
                    }
                    myAddress={myAddress ?? undefined}
                    preferReactionBelow={index === 0}
                    isFirstInGroup={isFirstInGroup}
                    isLastInGroup={isLastInGroup}
                    tickStatus={isOwn ? tickForOrder(msg.order) : 'none'}
                    reactionTopClearancePx={reactionTopClearancePx}
                    onBubbleWidthChange={onBubbleWidthChange}
                    avatarSrc={
                      msg.senderAddress
                        ? photoFor(msg.senderAddress)
                        : null
                    }
                    onAnchor={anchoringAvailable ? anchorMessage : undefined}
                    onRevealGrow={revealGrow}
                    anchored={anchoredByMessage.get(msg.messageId)}
                    showAgentOrb={
                      Boolean(msg.isAgentMessage) ||
                      (msg.senderAddress
                        ? agentAddress(msg.senderAddress)
                        : false)
                    }
                    labelForAddress={memberLabelFor}
                    avatarShowRing={
                      msg.senderAddress
                        ? ringFor(msg.senderAddress).showRing
                        : false
                    }
                    avatarRingPercent={
                      msg.senderAddress
                        ? ringFor(msg.senderAddress).ringPercent
                        : 0
                    }
                  />
                </div>
              );
            })}
          </div>
        )}

        {stackTypers.length > 0 && (
          <TypingIndicator typers={stackTypers} continueStack />
        )}
        {newPackTypers.length > 0 && (
          <TypingIndicator typers={newPackTypers} />
        )}

        <div ref={bottomRef} />
      </div>

      {/* Scroll to bottom FAB — z above message avatars (z-20) */}
      {!isAtBottom && messages.length > 0 && (
        <div className="relative z-30">
          <button
            onClick={scrollToBottom}
            className="absolute -top-12 right-4 flex h-9 w-9 items-center justify-center rounded-full border border-secondary-200/80 bg-white text-secondary-600 shadow-md transition-colors hover:bg-secondary-50 dark:border-secondary-600 dark:bg-secondary-800 dark:text-secondary-300 dark:hover:bg-secondary-700"
            aria-label="Scroll to bottom"
          >
            ↓
          </button>
        </div>
      )}

      {/* Error banner */}
      {composerError && (
        <div className="border-t border-danger-400 bg-danger-400/10 px-4 py-2 text-sm text-danger-500 dark:border-danger-500 dark:text-danger-400">
          {permissions.canSend &&
          (composerError.includes('relayer has not synced') ||
            composerError.includes('waiting for relayer sync'))
            ? 'On-chain permissions OK — waiting for relayer sync. Try again in a few seconds.'
            : composerError}
        </div>
      )}

      {devAgentPanel}

      {/* Agent-proposed writes wait here for the owner's OK */}
      <AgentActionPermissionDialog
        pending={memoryReply.pendingAction}
        busy={memoryReply.actionBusy}
        onApprove={() => void memoryReply.resolveAction(true)}
        onDeny={() => void memoryReply.resolveAction(false)}
      />

      {/* Reply-to-claim: the peer paid an escrow that our first reply claims */}
      {paidGate.claimPending && !permissionsLoading && permissions.canSend && (
        <div className="border-t border-amber-300 bg-amber-50 px-4 py-2 text-center text-xs font-medium text-amber-900 dark:border-amber-700 dark:bg-amber-950/40 dark:text-amber-100">
          Reply with at least 6 characters to claim{' '}
          {paidGate.peerEscrowAmount !== null ? (
            <MysoAmount amount={formatMistAmount(paidGate.peerEscrowAmount)} />
          ) : (
            'the escrow'
          )}{' '}
          from this sender.
        </div>
      )}

      {/* Message input: while permissions load, show disabled composer (avoid false "no permission"). */}
      {permissionsLoading ? (
        <MessageInput
          onSend={async () => {}}
          disabled
          sending={false}
        />
      ) : permissions.canSend ? (
        <>
          {claiming && (
            <p className="border-t border-secondary-200 px-4 py-1 text-center text-xs text-secondary-500 dark:border-secondary-700 dark:text-secondary-400">
              Claiming escrow…
            </p>
          )}
          <MessageInput
            onSend={async (text, files) => {
              const sent = await sendMessage(text, files);
              paidGate.refresh();
              // Only ask the agent once the user's turn is actually in the thread;
              // otherwise it answers (and bills credits) for a message nobody sees.
              // Queued, not awaited: the composer stays free while the agent works through its backlog.
              if (sent && text.trim()) void memoryReply.reply(text);
            }}
            onTyping={sendTyping}
            sending={sending || claiming}
            paymentMenu={
              dmPeer
                ? {
                    onSend: () => setPaymentCompose('send'),
                    onRequest: () => setPaymentCompose('request'),
                  }
                : undefined
            }
          />
        </>
      ) : (
        <div className="border-t border-secondary-200 px-4 py-3 text-center text-xs text-secondary-400 dark:border-secondary-700 dark:text-secondary-500">
          You don't have permission to send messages in this group.
        </div>
      )}

      {/* 1:1 DM payments: send / request MYSO */}
      <PaymentComposeDialog
        mode={paymentCompose}
        peerLabel={dmPeer ? memberLabelFor(dmPeer) : 'them'}
        busy={paymentBusy}
        error={error}
        onClose={() => setPaymentCompose(null)}
        onSubmit={async ({ amountMist, note }) => {
          if (!dmPeer) throw new Error('Payments are only available in 1:1 chats.');
          if (paymentCompose === 'send') {
            await sendTokenTransfer({ recipient: dmPeer, amountMist, note });
          } else {
            await sendPaymentRequest({ amountMist, description: note });
          }
        }}
      />

      {/* Paid-DM gate: confirm on-chain escrow, then the pending send retries */}
      <PaymentConfirmDialog
        open={paymentRequired !== null}
        recipient={paymentRequired?.recipient ?? null}
        minCost={paymentRequired?.minCost ?? null}
        busy={paying}
        error={paymentError}
        onConfirm={() => void confirmPayment()}
        onCancel={cancelPayment}
      />

    </div>

      {/* Admin / Group Info panel */}
      <AdminPanel
        open={adminPanelOpen}
        onClose={() => setAdminPanelOpen(false)}
        groupId={group.groupId}
        groupUuid={group.uuid}
        groupName={group.name}
        permissions={permissions}
        verifySection={
          roomVerifier
            ? roomVerifier(messages, { labelFor: memberLabelFor, onSelectMessage: scrollToMessage })
            : null
        }
        onPermissionsChanged={() => {
          refreshPermissions();
          refreshMemberLabels();
        }}
        onlineMembers={onlineMembers}
        onLeaveGroup={handleLeave}
        onAddPeopleToDm={onAddPeopleToDm}
        onGroupArchived={onGroupArchived}
        leaving={leaving}
        leaveError={leaveError}
        photoFor={photoFor}
        labelFor={memberLabelFor}
        ringFor={ringFor}
        isAgentAddress={agentAddress}
        organization={organization}
        onOpenOrganization={onOpenOrganization}
        onPrefsChanged={({ receiptMode: next }) => {
          setReceiptModeOverride(next);
        }}
      />

    </div>
  );
}
