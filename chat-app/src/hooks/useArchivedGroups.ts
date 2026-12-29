import {useQuery, useQueryClient} from '@tanstack/react-query';
import {useCallback} from 'react';

import {useOptionalMessaging} from '../contexts/MessagingClientContext';

const EMPTY = new Set<string>();

/**
 * Groups the signer archived for itself (relayer `archived` pref). `activityKey` should change
 * when new messages arrive: the relayer unarchives a chat on a new message unless it's muted.
 */
export function useArchivedGroups(activityKey: string) {
  const {client, signer} = useOptionalMessaging();
  const address = signer?.toMySoAddress();
  const queryClient = useQueryClient();
  const {data} = useQuery({
    queryKey: ['archived-groups', address, activityKey],
    queryFn: () => client!.messaging.listArchivedGroups({signer: signer!}),
    enabled: !!client && !!signer,
    staleTime: 30_000,
    placeholderData: (previous) => previous,
  });
  const refresh = useCallback(
    () => queryClient.invalidateQueries({queryKey: ['archived-groups', address]}),
    [queryClient, address],
  );
  return {archived: data ?? EMPTY, refresh};
}
