import { useCallback, useEffect, useRef, useState } from 'react';
import { Fingerprint } from 'lucide-react';

import { Button } from './Button';
import { Dialog } from './Dialog';
import {
  chatAccountBackup,
  markChatPhraseBackedUp,
  saveChatAccountPasskey,
  subscribeChatAccount,
  type ChatAccountBackup,
} from '../lib/account/account-session';
import { subscribeBackupRequests, type BackupRequest } from '../lib/account/backup-guard';
import { passkeyRpId } from '../lib/account/vault';

function needsBackup(state: ChatAccountBackup | null): state is ChatAccountBackup {
  return Boolean(state && !state.hasPasskey && !state.phraseBackedUp);
}

export function SecureAccountPrompt() {
  const [request, setRequest] = useState<BackupRequest | null>(null);
  const [state, setState] = useState<ChatAccountBackup | null>(null);
  const [step, setStep] = useState<'passkey' | 'phrase'>('passkey');
  const [wroteItDown, setWroteItDown] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const checking = useRef(false);
  const passkeyAvailable = passkeyRpId() === 'mysocial.network';

  const open = useCallback(
    async (next: BackupRequest) => {
      const current = await chatAccountBackup().catch(() => null);
      if (!needsBackup(current)) {
        if (next.reason === 'signOut') next.proceed();
        return;
      }
      setState(current);
      setStep(passkeyAvailable ? 'passkey' : 'phrase');
      setWroteItDown(false);
      setError(null);
      setRequest(next);
    },
    [passkeyAvailable],
  );

  const check = useCallback(async () => {
    if (checking.current) return;
    checking.current = true;
    try {
      await open({ reason: 'required' });
    } finally {
      checking.current = false;
    }
  }, [open]);

  useEffect(() => {
    void check();
    const unsubscribeAccount = subscribeChatAccount(() => void check());
    const unsubscribeRequests = subscribeBackupRequests((next) => void open(next));
    return () => {
      unsubscribeAccount();
      unsubscribeRequests();
    };
  }, [check, open]);

  const finish = () => {
    const done = request;
    setRequest(null);
    setState(null);
    if (done?.reason === 'signOut') done.proceed();
  };

  const savePasskey = async () => {
    if (!state) return;
    setBusy(true);
    setError(null);
    try {
      await saveChatAccountPasskey(state.mnemonic);
      finish();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'The passkey was not saved.');
    } finally {
      setBusy(false);
    }
  };

  const confirmPhrase = () => {
    if (!state) return;
    markChatPhraseBackedUp(state.address);
    finish();
  };

  const signingOut = request?.reason === 'signOut';

  return (
    <Dialog
      open={Boolean(request && state)}
      title={step === 'phrase' ? 'Write down your recovery phrase' : 'Save your passkey'}
      onClose={() => setRequest(null)}
      busy={busy || !signingOut}
    >
      <div className="flex flex-col gap-3 text-center">
        <p className="text-sm text-secondary-600 dark:text-secondary-400">
          {signingOut
            ? 'Your private messages and balance can only be unlocked from this browser right now. Save them before you sign out, or you’ll lose them.'
            : step === 'phrase'
              ? 'These 12 words unlock your private messages and balance on any device. Anyone with them controls your account, so keep them offline.'
              : 'Apple or Google signs you in. Your passkey unlocks your private messages and balance, and only you hold it.'}
        </p>
        {error ? <p className="text-sm text-danger-500 dark:text-danger-400">{error}</p> : null}
        {step === 'passkey' ? (
          <>
            <Button disabled={busy} onClick={() => void savePasskey()} className="w-full gap-2">
              <Fingerprint className="h-4 w-4" aria-hidden />
              {busy ? 'Saving…' : 'Save passkey'}
            </Button>
            <Button variant="secondary" disabled={busy} onClick={() => setStep('phrase')} className="w-full">
              Write down recovery phrase instead
            </Button>
          </>
        ) : (
          <>
            <ol className="grid grid-cols-3 gap-2 text-left">
              {state?.mnemonic.split(' ').map((word, index) => (
                <li
                  key={`${index}-${word}`}
                  className="rounded-lg border border-secondary-200 px-2 py-1.5 text-sm text-secondary-900 dark:border-secondary-700 dark:text-secondary-100"
                >
                  <span className="mr-1 text-secondary-400">{index + 1}</span>
                  {word}
                </li>
              ))}
            </ol>
            <label className="flex items-center justify-center gap-2 text-sm text-secondary-700 dark:text-secondary-300">
              <input type="checkbox" checked={wroteItDown} onChange={(event) => setWroteItDown(event.target.checked)} />
              I wrote these 12 words down
            </label>
            <Button disabled={!wroteItDown} onClick={confirmPhrase} className="w-full">
              Done
            </Button>
            {passkeyAvailable ? (
              <Button variant="secondary" onClick={() => setStep('passkey')} className="w-full">
                Save a passkey instead
              </Button>
            ) : null}
          </>
        )}
        {signingOut ? (
          <Button
            variant="ghost"
            disabled={busy}
            className="w-full text-danger-600 dark:text-danger-400"
            onClick={() => {
              const done = request;
              setRequest(null);
              setState(null);
              done?.proceed();
            }}
          >
            Sign out anyway
          </Button>
        ) : null}
      </div>
    </Dialog>
  );
}
