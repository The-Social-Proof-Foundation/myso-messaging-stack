import {
  type FormEvent,
  type KeyboardEvent,
  useCallback,
  useEffect,
  useMemo,
  useState,
} from 'react';
import { isE2eeV2ForNewGroups } from '../lib/messaging-client-factory';
import { isMlsEnabled } from '../lib/mls/mls-runtime';
import { HISTORY_SHARE_DAYS } from './admin/HistorySharingSection';
import { X } from 'lucide-react';
import { MYSO_CLOCK_OBJECT_ID } from '@socialproof/myso/utils';
import { createPaidMessagingClient, dmUuid } from '@socialproof/myso-messaging-stack';
import {
  useGraphQLClient,
  useRequiredMessagingClient,
} from '../contexts/MessagingClientContext';
import { signAndExecuteTransactionAndWait } from '../lib/sign-and-wait';
import { addStoredGroup } from '../lib/group-store';
import { formatCreateGroupError } from '../lib/format-create-group-error';
import { grantDefaultPeerPermissions, grantMemberMessagingPermissions } from '../lib/grant-default-peer-permissions';
import { waitForGroupReady } from '../lib/wait-for-relayer-membership';
import {
  assertMemoryRegistryConfigured,
  expectedCreateGroupObjectIds,
  expectedPaidDmObjectIds,
  fetchAndLogGenesisConfig,
  logClientDeriveIds,
  logCreateGroupTxInputs,
  logFullGenesisClientMismatch,
  logMyDataKeyServers,
  logSignerGasCoins,
  STALE_GHOST_OBJECT_ID,
  verifyCreateGroupObjectsOnRpc,
} from '../lib/messaging-genesis-debug';
import {
  PROFILE_FULL_QUERY,
  buildAutoGroupName,
  dedupeAddresses,
  groupNameLabelForRecipient,
  mapGraphqlProfile,
} from '../lib/wallet-profile';
import {
  annotatePeersBlocked,
  clearEitherBlockCache,
} from '../lib/block-check';
import {
  type RecipientPeer,
  fetchFollowingProfiles,
  normalizeMysoWalletQuery,
  peerCapsuleLabel,
  searchProfiles,
} from '../lib/recipient-picker';
import { PaymentConfirmDialog } from './PaymentConfirmDialog';
import { RecipientPickerRows } from './RecipientPickerRows';

interface CreateGroupModalProps {
  open: boolean;
  onClose: () => void;
  onGroupCreated: (uuid: string) => void;
  /** Pre-selected recipients, e.g. a DM's two people when someone picks "Add people". */
  initialRecipients?: readonly string[];
}

/** New 1:1 DM waiting on the user to confirm the paid-messaging escrow. */
interface PendingPaidDm {
  recipient: string;
  minCost: bigint;
  name: string;
}

/**
 * Set up a new `mls1` group's MLS group with every reader's devices. Not awaited: if it can't
 * finish yet (relayer still learning the group), the first member to open the chat finishes it.
 */
function startMlsSetup(
  client: { messaging: { setupMlsGroup(o: { groupRef: { uuid: string } }): Promise<boolean> } },
  uuid: string,
) {
  void client.messaging
    .setupMlsGroup({ groupRef: { uuid } })
    .then((ok) => {
      if (!ok) console.warn('[chat-app] MLS setup deferred: finished when the chat is opened');
    })
    .catch((err: unknown) => console.warn('[chat-app] MLS setup failed (finished when the chat is opened):', err));
}

export function CreateGroupModal({
  open,
  onClose,
  onGroupCreated,
  initialRecipients,
}: Readonly<CreateGroupModalProps>) {
  const { client, signer, createFreshMessagingClient } = useRequiredMessagingClient();
  const graphqlClient = useGraphQLClient();
  const selfWallet = signer.toMySoAddress().toLowerCase();

  const [selected, setSelected] = useState<RecipientPeer[]>(() =>
    (initialRecipients ?? [])
      .map((wallet) => wallet.toLowerCase())
      .filter((wallet, i, all) => wallet !== selfWallet && all.indexOf(wallet) === i)
      .map((wallet) => ({
        wallet,
        username: null,
        displayName: null,
        photoURL: null,
        isCardless: true,
      })),
  );
  const [query, setQuery] = useState('');
  const [following, setFollowing] = useState<RecipientPeer[]>([]);
  const [searchResults, setSearchResults] = useState<RecipientPeer[]>([]);
  const [loadingFollowing, setLoadingFollowing] = useState(false);
  const [searching, setSearching] = useState(false);

  const [loading, setLoading] = useState(false);
  const [syncing, setSyncing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Each recipient needs a published ML-KEM key before they can be added (hybrid encryption).
  const [kemStatus, setKemStatus] = useState<Record<string, 'checking' | 'ready' | 'missing'>>({});

  const [pendingPaidDm, setPendingPaidDm] = useState<PendingPaidDm | null>(null);
  const [payingDm, setPayingDm] = useState(false);
  const [payError, setPayError] = useState<string | null>(null);

  const selectedKeys = useMemo(
    () => new Set(selected.map((p) => p.wallet.toLowerCase())),
    [selected],
  );

  const resetPicker = useCallback(() => {
    setSelected([]);
    setQuery('');
    setSearchResults([]);
    setError(null);
    setPendingPaidDm(null);
    setPayError(null);
    setKemStatus({});
    clearEitherBlockCache();
  }, []);

  // Load following when opened.
  useEffect(() => {
    if (!open) return;
    resetPicker();
    let cancelled = false;
    setLoadingFollowing(true);
    void (async () => {
      const peers = await fetchFollowingProfiles(selfWallet);
      const filtered = peers.filter(
        (p) => p.wallet.toLowerCase() !== selfWallet,
      );
      const annotated = await annotatePeersBlocked(selfWallet, filtered);
      if (cancelled) return;
      setFollowing(annotated);
      setLoadingFollowing(false);
    })();
    return () => {
      cancelled = true;
    };
  }, [open, selfWallet, resetPicker]);

  // Debounced search / wallet resolve (~450ms, iOS parity).
  useEffect(() => {
    if (!open) return;
    const trimmed = query.trim();
    if (!trimmed) {
      setSearchResults([]);
      setSearching(false);
      return;
    }
    let cancelled = false;
    setSearching(true);
    const timer = window.setTimeout(() => {
      void (async () => {
        try {
          const wallet = normalizeMysoWalletQuery(trimmed);
          if (wallet) {
            if (wallet === selfWallet) {
              if (!cancelled) setSearchResults([]);
              return;
            }
            try {
              const result = await graphqlClient.query({
                query: PROFILE_FULL_QUERY as unknown as Parameters<
                  typeof graphqlClient.query
                >[0]['query'],
                variables: { address: wallet },
              });
              const data = result.data as
                | { profile?: Record<string, unknown> | null }
                | undefined;
              const mapped = mapGraphqlProfile(data?.profile ?? null);
              if (cancelled) return;
              let peers: RecipientPeer[];
              if (mapped) {
                peers = [
                  {
                    wallet: mapped.owner_address.toLowerCase(),
                    username: mapped.username,
                    displayName: mapped.display_name,
                    photoURL: mapped.profile_photo,
                    isCardless: false,
                  },
                ];
              } else {
                peers = [
                  {
                    wallet,
                    username: null,
                    displayName: null,
                    photoURL: null,
                    isCardless: true,
                  },
                ];
              }
              const annotated = await annotatePeersBlocked(selfWallet, peers);
              if (!cancelled) setSearchResults(annotated);
            } catch {
              if (!cancelled) {
                const annotated = await annotatePeersBlocked(selfWallet, [
                  {
                    wallet,
                    username: null,
                    displayName: null,
                    photoURL: null,
                    isCardless: true,
                  },
                ]);
                setSearchResults(annotated);
              }
            }
            return;
          }
          const found = await searchProfiles(trimmed);
          const filtered = found.filter(
            (p) => p.wallet.toLowerCase() !== selfWallet,
          );
          const annotated = await annotatePeersBlocked(selfWallet, filtered);
          if (cancelled) return;
          setSearchResults(annotated);
        } finally {
          if (!cancelled) setSearching(false);
        }
      })();
    }, 450);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [query, open, selfWallet, graphqlClient]);

  // Escape to dismiss.
  useEffect(() => {
    if (!open) return;
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key === 'Escape' && !loading && !syncing && !payingDm) {
        onClose();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, loading, syncing, payingDm, onClose]);

  const listPeers = useMemo(() => {
    const source = query.trim() ? searchResults : following;
    return source.filter((p) => !selectedKeys.has(p.wallet.toLowerCase()));
  }, [query, searchResults, following, selectedKeys]);

  function addPeer(peer: RecipientPeer) {
    const key = peer.wallet.toLowerCase();
    if (peer.blocked || key === selfWallet || selectedKeys.has(key)) return;
    setSelected((prev) => [...prev, { ...peer, wallet: key }]);
    setQuery('');
    setSearchResults([]);
    setError(null);
    void checkKemKey(key);
  }

  async function checkKemKey(wallet: string) {
    setKemStatus((prev) => ({ ...prev, [wallet]: 'checking' }));
    let status: 'ready' | 'missing';
    try {
      const key = await client.messaging.kemKeyRegistry().publicKey(wallet);
      status = key ? 'ready' : 'missing';
    } catch (err) {
      // A failed lookup shouldn't block the user; creation re-checks and reports any real problem.
      console.warn('[chat-app] ML-KEM key lookup failed:', err);
      status = 'ready';
    }
    setKemStatus((prev) => (wallet in prev ? { ...prev, [wallet]: status } : prev));
  }

  function removePeer(wallet: string) {
    const key = wallet.toLowerCase();
    setSelected((prev) => prev.filter((p) => p.wallet.toLowerCase() !== key));
    setKemStatus((prev) => {
      const { [key]: _removed, ...rest } = prev;
      return rest;
    });
  }

  async function resolveGroupName(addresses: string[]): Promise<string> {
    const labels = await Promise.all(
      addresses.map(async (address) => {
        try {
          const result = await graphqlClient.query({
            query: PROFILE_FULL_QUERY as unknown as Parameters<
              typeof graphqlClient.query
            >[0]['query'],
            variables: { address },
          });
          const data = result.data as
            | { profile?: Record<string, unknown> | null }
            | undefined;
          const mapped = mapGraphqlProfile(data?.profile ?? null);
          return groupNameLabelForRecipient(address, mapped);
        } catch {
          return groupNameLabelForRecipient(address, null);
        }
      }),
    );
    return buildAutoGroupName(labels);
  }

  /**
   * Opens the DM with `peer` if it already exists (rejoining it if the signer left).
   * Returns its uuid, or null when it hasn't been created yet.
   */
  async function openExistingDm(peer: string): Promise<string | null> {
    const uuid = dmUuid(signer.toMySoAddress(), peer);
    const groupId = client.messaging.derive.groupId({ uuid });
    const { objects } = await client.core.getObjects({ objectIds: [groupId] });
    if (objects.length === 0 || objects[0] instanceof Error) return null;
    const result = await client.messaging.openOrCreateDm({ signer, peer, name: 'DM' });
    addStoredGroup({ uuid: result.uuid, name: 'DM', groupId: result.groupId, createdAt: Date.now() });
    return result.uuid;
  }

  async function handleSubmit(e: FormEvent) {
    e.preventDefault();
    setError(null);

    if (selected.some((p) => p.blocked)) {
      setError('Remove blocked recipients before creating.');
      return;
    }
    const initialMembers = selected.map((p) => p.wallet.toLowerCase());
    if (initialMembers.length === 0) {
      setError('Add at least one recipient.');
      return;
    }

    setLoading(true);

    try {
      const sender = signer.toMySoAddress();
      const isDm = dedupeAddresses(initialMembers).length === 1;
      // A chat with one other person is that pair's single DM (the contract checks the uuid).
      const uuid = isDm ? dmUuid(sender, initialMembers[0]!) : crypto.randomUUID();
      if (isDm) {
        const opened = await openExistingDm(initialMembers[0]!);
        if (opened) {
          resetPicker();
          onGroupCreated(opened);
          onClose();
          return;
        }
      }
      const groupName = await resolveGroupName(dedupeAddresses(initialMembers));

      const client = await createFreshMessagingClient({
        bypassGenesisCache: true,
      });

      const freshGenesis = await fetchAndLogGenesisConfig(
        client,
        'create-group (fresh client + graphql)',
        { bypassCache: true },
      );
      const expectedObjects = expectedCreateGroupObjectIds(freshGenesis);
      assertMemoryRegistryConfigured('create-group', freshGenesis);

      logClientDeriveIds('create-group (fresh client)', client.messaging.derive, uuid);
      logFullGenesisClientMismatch('create-group', freshGenesis, client);
      await verifyCreateGroupObjectsOnRpc('create-group', expectedObjects, client);
      await logMyDataKeyServers('create-group', client);
      await logSignerGasCoins('create-group', client, signer);

      if (initialMembers.length === 1) {
        const recipient = initialMembers[0]!;
        try {
          const gate = await client.messaging.checkDmGate({
            signer,
            recipient,
          });
          if (gate.blocked) {
            setError('You cannot message this user.');
            return;
          }
          if (gate.reason === 'PAYMENT_REQUIRED' && gate.minCost !== null) {
            setPayError(null);
            setPendingPaidDm({
              recipient,
              minCost: gate.minCost,
              name: groupName,
            });
            return;
          }
        } catch (gateErr) {
          console.warn('[chat-app] dm-gate pre-check unavailable:', gateErr);
        }
      }

      let resolvedMemoryAccountId: string | null | undefined;
      if (import.meta.env.DEV) {
        resolvedMemoryAccountId =
          await client.messaging.view.memoryAccountIdForOwner({ owner: sender });
      }

      const chainMembers = initialMembers;

      // New groups are MLS (forward secrecy from message one). The `e2ee` flag is written in the
      // creating transaction itself, so the group never exists without it.
      const e2ee = isMlsEnabled() ? 'mls1' : isE2eeV2ForNewGroups() ? 'v2' : null;
      const tx = client.messaging.tx.createAndShareGroup({
        uuid,
        name: groupName,
        sender,
        initialMembers: chainMembers,
        // v2 / MLS groups keep their name encrypted on-chain (padded to a fixed length).
        encryptName: e2ee !== null,
        groupData: e2ee === 'mls1' ? { e2ee, e2ee_history_days: String(HISTORY_SHARE_DAYS) } : e2ee ? { e2ee } : undefined,
      });

      await logCreateGroupTxInputs(
        'create-group (pre-sign)',
        tx,
        client,
        expectedObjects,
        { resolvedMemoryAccountId },
      );

      try {
        await signAndExecuteTransactionAndWait(client, signer, tx);
      } catch (createErr) {
        // Both people opened the DM at once and the other transaction won: open theirs.
        const opened = isDm ? await openExistingDm(initialMembers[0]!) : null;
        if (!opened) throw createErr;
        resetPicker();
        onGroupCreated(opened);
        onClose();
        return;
      }

      const groupId = client.messaging.derive.groupId({ uuid });

      setSyncing(true);
      await waitForGroupReady({
        client,
        signer,
        groupId,
        uuid,
        memberAddress: sender,
      });

      // DMs get both people's rights from the contract; only groups grant peers afterwards.
      if (!isDm) await grantDefaultPeerPermissions({
        client,
        signer,
        groupId,
        peers: chainMembers.filter(
          (addr) => addr.toLowerCase() !== sender.toLowerCase(),
        ),
      });
      if (!isDm) {
        try {
          await grantMemberMessagingPermissions({
            client,
            signer,
            groupId,
            member: sender,
          });
        } catch (err) {
          console.warn('[chat-app] creator send permission grant failed (group still created):', err);
        }
      }

      if (e2ee === 'mls1' && client.messaging.mlsSession) startMlsSetup(client, uuid);

      addStoredGroup({
        uuid,
        name: groupName,
        groupId,
        createdAt: Date.now(),
      });

      resetPicker();
      onGroupCreated(uuid);
      onClose();
    } catch (err) {
      console.error('Failed to create group:', err);
      if (
        err instanceof Error &&
        err.message.includes(STALE_GHOST_OBJECT_ID)
      ) {
        console.error(
          `[chat-app] create-group failed on stale object ${STALE_GHOST_OBJECT_ID}. ` +
            'Check "[chat-app] create-group tx inputs" and "[chat-app] messaging genesis" above.',
        );
      }
      setError(formatCreateGroupError(err));
    } finally {
      setLoading(false);
      setSyncing(false);
    }
  }

  async function handleConfirmPaidDm() {
    if (!pendingPaidDm) return;

    setPayingDm(true);
    setPayError(null);

    try {
      const client = await createFreshMessagingClient({
        bypassGenesisCache: true,
      });
      const paid = createPaidMessagingClient({ messaging: client.messaging });

      const freshGenesis = await fetchAndLogGenesisConfig(
        client,
        'open-paid-dm (fresh client + graphql)',
        { bypassCache: true },
      );
      const expectedObjects = expectedPaidDmObjectIds(freshGenesis);
      assertMemoryRegistryConfigured('open-paid-dm', freshGenesis);

      const uuid = dmUuid(signer.toMySoAddress(), pendingPaidDm.recipient);
      logClientDeriveIds('open-paid-dm (fresh client)', client.messaging.derive, uuid);
      logFullGenesisClientMismatch('open-paid-dm', freshGenesis, client);
      await verifyCreateGroupObjectsOnRpc('open-paid-dm', expectedObjects, client);
      await logMyDataKeyServers('open-paid-dm', client);
      await logSignerGasCoins('open-paid-dm', client, signer);

      const sender = signer.toMySoAddress();

      let resolvedMemoryAccountId: string | null | undefined;
      if (import.meta.env.DEV) {
        resolvedMemoryAccountId =
          await client.messaging.view.memoryAccountIdForOwner({ owner: sender });
      }

      const { transaction, groupId } = paid.buildOpenPaidDm({
        sender,
        recipient: pendingPaidDm.recipient,
        escrowAmount: pendingPaidDm.minCost,
        name: pendingPaidDm.name,
        uuid,
        creatorMemoryAccountId: resolvedMemoryAccountId ?? undefined,
        // New chats are MLS: flag written in the creating transaction.
        groupData: isMlsEnabled() ? { e2ee: 'mls1', e2ee_history_days: String(HISTORY_SHARE_DAYS) } : undefined,
      });

      await logCreateGroupTxInputs(
        'open-paid-dm (pre-sign)',
        transaction,
        client,
        {
          ...expectedObjects,
          clockId: MYSO_CLOCK_OBJECT_ID,
        },
        { resolvedMemoryAccountId },
      );

      await signAndExecuteTransactionAndWait(client, signer, transaction);

      setSyncing(true);
      await waitForGroupReady({
        client,
        signer,
        groupId,
        uuid,
        memberAddress: sender,
      });

      if (isMlsEnabled() && client.messaging.mlsSession) startMlsSetup(client, uuid);

      addStoredGroup({
        uuid,
        name: pendingPaidDm.name,
        groupId,
        createdAt: Date.now(),
      });

      resetPicker();
      setPendingPaidDm(null);
      onGroupCreated(uuid);
      onClose();
    } catch (err) {
      console.error('Failed to open paid DM:', err);
      if (
        err instanceof Error &&
        err.message.includes(STALE_GHOST_OBJECT_ID)
      ) {
        console.error(
          `[chat-app] open-paid-dm failed on stale object ${STALE_GHOST_OBJECT_ID}. ` +
            'Check "[chat-app] create-group tx inputs — open-paid-dm (pre-sign)" and ' +
            '"[chat-app] messaging genesis" above.',
        );
      }
      setPayError(formatCreateGroupError(err));
    } finally {
      setPayingDm(false);
      setSyncing(false);
    }
  }

  if (!open) return null;

  const busy = loading || syncing || payingDm;
  const missingKemPeers = selected.filter((p) => kemStatus[p.wallet.toLowerCase()] === 'missing');
  const checkingKem = selected.some((p) => kemStatus[p.wallet.toLowerCase()] === 'checking');
  const emptyQuery = !query.trim();
  const listEmptyLabel = emptyQuery
    ? loadingFollowing
      ? 'Loading…'
      : 'Search for a username, name, or wallet address to start'
    : searching
      ? 'Searching…'
      : 'No people found';
  const isIdleEmptyHint = emptyQuery && !loadingFollowing && listPeers.length === 0;

  function onBackdropClick() {
    if (!busy) onClose();
  }

  function onDialogKeyDown(e: KeyboardEvent<HTMLDivElement>) {
    e.stopPropagation();
  }

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/40"
      onClick={onBackdropClick}
      role="presentation"
    >
      <div
        className="w-full max-w-md rounded-xl bg-white p-6 shadow-2xl dark:bg-secondary-800"
        onClick={(e) => e.stopPropagation()}
        onKeyDown={onDialogKeyDown}
        role="dialog"
        aria-modal="true"
        aria-labelledby="new-message-title"
      >
        <div className="relative mb-4 flex items-center justify-center">
          <h2
            id="new-message-title"
            className="font-chakra text-lg font-semibold tracking-wide text-secondary-900 dark:text-secondary-100"
          >
            New Message
          </h2>
          <button
            type="button"
            onClick={onClose}
            disabled={busy}
            aria-label="Close"
            className="absolute right-0 top-1/2 -translate-y-1/2 rounded-md p-1 text-secondary-500 hover:bg-secondary-100 hover:text-secondary-800 disabled:opacity-50 dark:text-secondary-400 dark:hover:bg-secondary-700 dark:hover:text-secondary-100"
          >
            <X className="h-5 w-5" />
          </button>
        </div>

        <form onSubmit={(e) => void handleSubmit(e)} className="space-y-3">
          <div>
            {/* <label
              htmlFor="recipient-search"
              className="mb-1 block text-sm font-medium text-secondary-700 dark:text-secondary-300"
            >
              Recipients <span className="text-danger-500">*</span>
            </label> */}
            <div className="relative">
              <input
                id="recipient-search"
                type="text"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder="Search username, name, or address"
                disabled={busy}
                autoComplete="off"
                className={`w-full rounded-lg border border-secondary-300 bg-white py-2 pl-3 text-sm text-secondary-900 placeholder:text-secondary-400 focus:border-primary-500 focus:outline-none focus:ring-2 focus:ring-primary-500/20 disabled:opacity-50 dark:border-secondary-600 dark:bg-secondary-700 dark:text-secondary-100 dark:placeholder:text-secondary-500 ${
                  query.trim() ? 'pr-9' : 'pr-3'
                }`}
              />
              {query.trim().length > 0 && (
                <button
                  type="button"
                  onClick={() => {
                    setQuery('');
                    setSearchResults([]);
                  }}
                  disabled={busy}
                  aria-label="Clear search"
                  className="absolute right-1.5 top-1/2 -translate-y-1/2 rounded-md p-1 text-secondary-500 hover:bg-secondary-200/80 hover:text-secondary-800 disabled:opacity-50 dark:text-secondary-400 dark:hover:bg-secondary-600 dark:hover:text-secondary-100"
                >
                  <X className="h-4 w-4" />
                </button>
              )}
            </div>
          </div>

          {selected.length > 0 && (
            <div className="flex flex-wrap gap-2">
              {selected.map((peer) => (
                <span
                  key={peer.wallet}
                  title={
                    kemStatus[peer.wallet.toLowerCase()] === 'missing'
                      ? `${peerCapsuleLabel(peer)} hasn't set up secure messaging yet`
                      : undefined
                  }
                  className={
                    kemStatus[peer.wallet.toLowerCase()] === 'missing'
                      ? 'inline-flex items-center gap-1.5 rounded-full bg-amber-50 px-2.5 py-1 text-xs font-medium text-amber-800 ring-1 ring-amber-400 dark:bg-amber-950 dark:text-amber-100'
                      : 'inline-flex items-center gap-1.5 rounded-full bg-secondary-100 px-2.5 py-1 text-xs font-medium text-secondary-800 dark:bg-secondary-700 dark:text-secondary-100'
                  }
                >
                  {peer.photoURL ? (
                    <img
                      src={peer.photoURL}
                      alt=""
                      className="h-5 w-5 rounded-full object-cover"
                    />
                  ) : (
                    <span className="flex h-5 w-5 items-center justify-center rounded-full bg-secondary-300 text-[10px] dark:bg-secondary-600">
                      {(peerCapsuleLabel(peer)[0] ?? '?').toUpperCase()}
                    </span>
                  )}
                  <span className="max-w-[140px] truncate">
                    {peerCapsuleLabel(peer)}
                  </span>
                  <button
                    type="button"
                    onClick={() => removePeer(peer.wallet)}
                    disabled={busy}
                    aria-label={`Remove ${peerCapsuleLabel(peer)}`}
                    className="rounded-full p-0.5 text-secondary-500 hover:bg-secondary-200 hover:text-secondary-900 disabled:opacity-50 dark:hover:bg-secondary-600 dark:hover:text-white"
                  >
                    <X className="h-3 w-3" />
                  </button>
                </span>
              ))}
            </div>
          )}

          <div
            className={
              listPeers.length === 0
                ? 'mb-6 max-h-72 overflow-y-auto'
                : 'mb-6 max-h-72 min-h-[12rem] overflow-y-auto'
            }
          >
            {listPeers.length === 0 ? (
              <p
                className={
                  isIdleEmptyHint
                    ? 'px-4 py-16 text-center text-xs text-secondary-600 dark:text-secondary-500'
                    : 'px-3 py-16 text-center text-sm text-secondary-600 dark:text-secondary-500'
                }
              >
                {listEmptyLabel}
              </p>
            ) : (
              <RecipientPickerRows
                peers={listPeers}
                busy={busy}
                onAdd={addPeer}
              />
            )}
          </div>

          {missingKemPeers.length > 0 && (
            <p className="mb-3 text-sm text-amber-600 dark:text-amber-400">
              {missingKemPeers.map(peerCapsuleLabel).join(', ')}{' '}
              {missingKemPeers.length === 1 ? "hasn't" : "haven't"} set up secure messaging yet. Ask{' '}
              {missingKemPeers.length === 1 ? 'them' : 'each of them'} to open MySocial Messaging once, then try
              again, or remove them to continue.
            </p>
          )}

          {error && <p className="mb-3 text-sm text-danger-500">{error}</p>}

          <button
            type="submit"
            disabled={busy || selected.length === 0 || checkingKem || missingKemPeers.length > 0}
            className="w-full rounded-lg bg-primary-500 px-4 py-2.5 text-sm font-medium text-white hover:bg-primary-600 disabled:opacity-50"
          >
            {syncing
              ? 'Syncing membership…'
              : loading
                ? 'Creating…'
                : 'Create'}
          </button>
        </form>
      </div>

      <PaymentConfirmDialog
        open={pendingPaidDm !== null}
        recipient={pendingPaidDm?.recipient ?? null}
        minCost={pendingPaidDm?.minCost ?? null}
        busy={payingDm || syncing}
        error={payError}
        onConfirm={() => void handleConfirmPaidDm()}
        onCancel={() => {
          setPendingPaidDm(null);
          setPayError(null);
        }}
      />
    </div>
  );
}
