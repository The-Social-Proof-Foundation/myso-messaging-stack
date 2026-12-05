import { chatAccountBackup } from './account-session';

export type BackupRequest = { reason: 'required' } | { reason: 'signOut'; proceed: () => void };

const listeners = new Set<(request: BackupRequest) => void>();

export function subscribeBackupRequests(listener: (request: BackupRequest) => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export async function signOutWithBackupCheck(signOut: () => void): Promise<void> {
  const state = await chatAccountBackup().catch(() => null);
  if (!state || state.hasPasskey || state.phraseBackedUp || listeners.size === 0) {
    signOut();
    return;
  }
  listeners.forEach((listener) => listener({ reason: 'signOut', proceed: signOut }));
}
