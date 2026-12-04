/**
 * Hook for the connected user's groups.
 *
 * The source of truth is the relayer's membership index (`GET /v1/member-conversations`),
 * which the relayer keeps from on-chain membership events and scopes to the authenticated
 * caller. Results are cached in localStorage for an instant sidebar on the next load, and
 * each discovery prunes cached groups the index no longer lists.
 */
import { useState, useEffect, useCallback, useRef } from 'react';
import { useMessagingClient } from '../contexts/MessagingClientContext';
import { useMySocialAuth } from '../contexts/MySocialAuthContext';
import {
  getStoredGroups,
  addStoredGroup,
  type StoredGroup,
  removeStoredGroup,
} from '../lib/group-store';
import { relayerAuthSigner } from '../lib/relayer-identity';

/** The relayer accepts up to 500 per page. */
const MEMBERSHIP_PAGE_SIZE = 200;
/**
 * A group created moments ago may not be in the index yet (the relayer indexes it from a
 * checkpoint), so recently cached groups survive a prune.
 */
const NEW_GROUP_GRACE_MS = 10 * 60_000;

type MessagingClient = NonNullable<ReturnType<typeof useMessagingClient>>;
type RelayerSigner = Parameters<
  MessagingClient['messaging']['transport']['listMemberConversations']
>[0]['signer'];

/** Every group the signer's account belongs to, following the relayer's group-ID cursor. */
async function listMembershipGroupIds(
  client: MessagingClient,
  signer: RelayerSigner,
  signal: AbortSignal,
): Promise<string[]> {
  const groupIds: string[] = [];
  let afterGroupId: string | undefined;
  while (!signal.aborted) {
    const page = await client.messaging.transport.listMemberConversations({
      signer,
      limit: MEMBERSHIP_PAGE_SIZE,
      afterGroupId,
    });
    groupIds.push(...page);
    if (page.length < MEMBERSHIP_PAGE_SIZE) break;
    afterGroupId = page[page.length - 1];
  }
  return groupIds;
}

/** On-chain names may be `enc:v1:` (E2EE v2 groups); decrypt for display, never show ciphertext. */
async function displayGroupName(
  client: { messaging: { decryptGroupName: (ref: { uuid: string }, name: string) => Promise<string | null> } },
  uuid: string,
  name: string,
): Promise<string> {
  try {
    return (await client.messaging.decryptGroupName({ uuid }, name)) ?? 'Encrypted chat';
  } catch {
    return name.startsWith('enc:v1:') ? 'Encrypted chat' : name;
  }
}

export interface UseGroupDiscoveryResult {
  /** All groups the user belongs to (localStorage cache + relayer membership index). */
  groups: StoredGroup[];
  /** Whether a background membership discovery is in progress. */
  loading: boolean;
  /** Manually re-read localStorage and trigger a fresh discovery. */
  refresh: () => void;
  /**
   * `group.discovered` user-feed handler: re-fetches the group's canonical
   * metadata over REST (the event is a refresh hint, never trusted as state)
   * and adds it to the sidebar. Idempotent — replayed events are harmless.
   */
  handleDiscovered: (groupId: string) => void;
  /** `group.hidden` user-feed handler: drops the group from the sidebar. */
  handleHidden: (groupId: string) => void;
}

export function useGroupDiscovery(
  address: string | undefined,
): UseGroupDiscoveryResult {
  const client = useMessagingClient();
  const { keypair } = useMySocialAuth();

  // Start with cached groups from localStorage
  const [groups, setGroups] = useState<StoredGroup[]>(getStoredGroups);
  const [loading, setLoading] = useState(false);

  // Track the latest address to avoid stale closures
  const addressRef = useRef(address);
  addressRef.current = address;

  const refresh = useCallback(() => {
    setGroups(getStoredGroups());
  }, []);

  const handleDiscovered = useCallback(
    (groupId: string) => {
      if (!client) return;
      const known = getStoredGroups().some((g) => g.groupId === groupId);
      if (known) return;

      client.messaging.view
        .groupsMetadata({ groupIds: [groupId], refresh: true })
        .then(async (metadata) => {
          const meta = metadata[groupId];
          if (!meta) return;
          addStoredGroup({
            uuid: meta.uuid,
            // v2 groups store `enc:v1:` names on-chain; members decrypt them with the group DEK.
            name: await displayGroupName(client, meta.uuid, meta.name),
            groupId,
            createdAt: Date.now(),
          });
          setGroups(getStoredGroups());
        })
        .catch((err) => {
          console.warn('Failed to fetch metadata for discovered group:', err);
        });
    },
    [client],
  );

  const handleHidden = useCallback((groupId: string) => {
    removeStoredGroup(groupId);
    setGroups(getStoredGroups());
  }, []);

  useEffect(() => {
    if (!address || !client || !keypair) {
      setGroups(getStoredGroups());
      return;
    }

    const controller = new AbortController();
    const activeClient = client;
    // Authenticates as the account groups list as the member (the zkLogin account for zkLogin users).
    const signer = relayerAuthSigner(keypair);

    async function discover() {
      setLoading(true);
      try {
        const memberGroupIds = await listMembershipGroupIds(
          activeClient,
          signer,
          controller.signal,
        );
        if (controller.signal.aborted) return;

        const member = new Set(memberGroupIds.map((id) => id.toLowerCase()));
        const stored = getStoredGroups();
        const storedIds = new Set(stored.map((g) => g.groupId.toLowerCase()));

        // Cached groups the index doesn't list: removed, another account's, or another chain's.
        const now = Date.now();
        for (const group of stored) {
          const isNew = now - (group.createdAt ?? 0) < NEW_GROUP_GRACE_MS;
          if (!member.has(group.groupId.toLowerCase()) && !isNew) {
            removeStoredGroup(group.groupId);
          }
        }

        const newGroupIds = memberGroupIds.filter((id) => !storedIds.has(id.toLowerCase()));
        const groupMetadata =
          newGroupIds.length > 0
            ? await activeClient.messaging.view.groupsMetadata({
                groupIds: newGroupIds,
                refresh: true,
              })
            : {};

        for (const groupId of newGroupIds) {
          const meta = groupMetadata[groupId];
          if (!meta) continue;
          addStoredGroup({
            uuid: meta.uuid,
            // v2 groups store `enc:v1:` names on-chain; members decrypt them with the group DEK.
            name: await displayGroupName(activeClient, meta.uuid, meta.name),
            groupId,
            createdAt: Date.now(),
          });
        }

        if (!controller.signal.aborted) {
          setGroups(getStoredGroups());
        }
      } catch (err) {
        // Keep the cached sidebar; the next discovery (reconnect, refresh) retries.
        if (!controller.signal.aborted) {
          console.error('Group discovery failed:', err);
        }
      } finally {
        if (!controller.signal.aborted) {
          setLoading(false);
        }
      }
    }

    void discover();

    return () => {
      controller.abort();
    };
  }, [address, client, keypair]);

  return { groups, loading, refresh, handleDiscovered, handleHidden };
}
