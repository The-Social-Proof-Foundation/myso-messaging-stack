import {useCallback} from 'react';
import {useQuery} from '@tanstack/react-query';

import {
  fetchAiCreditBalance,
  fetchAiCreditConfig,
  fetchAiCreditReservations,
  fetchAiCreditUsage,
  type AiCreditUsageLineRow,
  type AiSpendReservationRow,
} from '../../lib/agents/social-api';
import type {PageFetcher} from '../../lib/pagination';
import {useAuthenticatedAddress, useMySocialAuth} from '../../contexts/MySocialAuthContext';
import {usePaginatedList} from '../usePaginatedList';
import {agentKeys} from './query-keys';
import {useProfileOverview} from './useProfileOverview';

export function useAiCreditBalance() {
  const address = useAuthenticatedAddress();
  const {keypair} = useMySocialAuth();
  return useQuery({
    queryKey: agentKeys.aiCredit(address ?? ''),
    queryFn: () => fetchAiCreditBalance(address!, keypair),
    enabled: Boolean(address && keypair),
  });
}

/**
 * The signed-in account's `AiCreditBalance` object id, for transactions. Read from the public
 * profile: the social server's private balance route only accepts single-key wallet signatures, so
 * it refuses Google/Apple (multisig) accounts and replaced recovery phrases.
 */
export function useAiCreditBalanceId() {
  const overview = useProfileOverview();
  return {
    balanceId: overview.data?.aiCreditBalance?.balanceId ?? null,
    isPending: overview.isPending,
    isError: overview.isError,
  };
}

export function useAiCreditConfig() {
  return useQuery({
    queryKey: agentKeys.aiCreditConfig(),
    queryFn: fetchAiCreditConfig,
  });
}

/**
 * Paged AI-credit usage history. The endpoint returns a bare array (no `total_count`), so
 * the pager stops on a short or empty page; `truncated` surfaces a partial list honestly.
 */
export function useAiCreditUsage(balanceId: string | undefined, limit?: number) {
  const fetchPage = useCallback<PageFetcher<AiCreditUsageLineRow>>(
    (request, signal) =>
      balanceId
        ? fetchAiCreditUsage(balanceId, {
            limit: request.limit,
            offset: request.offset,
            signal,
          })
        : Promise.resolve({items: [], totalCount: null}),
    [balanceId],
  );

  return usePaginatedList<AiCreditUsageLineRow>({
    queryKey: agentKeys.aiCreditUsage(balanceId ?? ''),
    fetchPage,
    keyOf: (row) => String(row.id),
    enabled: Boolean(balanceId),
    limit,
  });
}

export function useAiCreditReservations(
  balanceId: string | undefined,
  options: {status?: string; limit?: number; enabled?: boolean} = {},
) {
  const {status, limit} = options;
  const fetchPage = useCallback<PageFetcher<AiSpendReservationRow>>(
    (request, signal) =>
      balanceId
        ? fetchAiCreditReservations(balanceId, {
            limit: request.limit,
            offset: request.offset,
            status,
            signal,
          })
        : Promise.resolve({items: [], totalCount: null}),
    [balanceId, status],
  );

  return usePaginatedList<AiSpendReservationRow>({
    queryKey: agentKeys.aiCreditReservations(balanceId ?? '', {status}),
    fetchPage,
    keyOf: (row) => `${row.balance_id}:${row.reservation_nonce}`,
    enabled: Boolean(balanceId) && (options.enabled ?? true),
    limit,
  });
}
