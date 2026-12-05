import { type FormEvent, useEffect, useState } from 'react';
import { KeyRound } from 'lucide-react';

import { useMySocialAuth } from '../contexts/MySocialAuthContext';
import { chatAccountHasPasskey } from '../lib/account/account-session';

/**
 * Shown after a Google/Apple sign-in on a browser that doesn't hold the recovery phrase yet.
 * Messages are encrypted to keys derived from the phrase, so nothing opens until it is unlocked.
 */
export function UnlockAccountScreen() {
  const { unlockAccountWithPasskey, unlockAccountWithPhrase, logout } = useMySocialAuth();
  const [mode, setMode] = useState<'passkey' | 'phrase'>('passkey');
  const [phrase, setPhrase] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [hasPasskey, setHasPasskey] = useState<boolean | null>(null);

  useEffect(() => {
    let cancelled = false;
    void chatAccountHasPasskey().then((found) => {
      if (cancelled) return;
      setHasPasskey(found);
      if (!found) setMode('phrase');
    });
    return () => {
      cancelled = true;
    };
  }, []);

  async function run(action: () => Promise<void>) {
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not unlock your account.');
    } finally {
      setBusy(false);
    }
  }

  function submitPhrase(e: FormEvent) {
    e.preventDefault();
    void run(() => unlockAccountWithPhrase(phrase, hasPasskey === false));
  }

  return (
    <main className="flex flex-1 items-center justify-center px-8">
      <div className="flex w-full max-w-sm flex-col items-center gap-4 text-center">
        <KeyRound className="h-8 w-8 text-primary-500" aria-hidden />
        <div className="space-y-1">
          <h1 className="text-lg font-semibold text-secondary-900 dark:text-secondary-100">Unlock your messages</h1>
          <p className="text-sm text-secondary-600 dark:text-secondary-400">
            {hasPasskey === false
              ? 'Your account has no passkey yet. Enter your recovery phrase once and we’ll save a passkey for next time.'
              : 'Your messages are encrypted with your account’s recovery phrase. Unlock it once on this browser.'}
          </p>
        </div>

        {mode === 'passkey' ? (
          <button
            type="button"
            disabled={busy}
            onClick={() => void run(unlockAccountWithPasskey)}
            className="w-full rounded-lg bg-primary-500 px-4 py-2.5 text-sm font-medium text-white hover:bg-primary-600 disabled:opacity-50"
          >
            {busy ? 'Unlocking…' : 'Unlock with passkey'}
          </button>
        ) : (
          <form onSubmit={submitPhrase} className="flex w-full flex-col gap-3">
            <textarea
              value={phrase}
              onChange={(e) => setPhrase(e.target.value)}
              disabled={busy}
              rows={3}
              autoComplete="off"
              autoCapitalize="none"
              spellCheck={false}
              placeholder="12-word recovery phrase"
              className="w-full resize-none rounded-lg border border-secondary-300 bg-white px-3 py-2 text-sm text-secondary-900 placeholder:text-secondary-400 focus:border-primary-500 focus:outline-none focus:ring-2 focus:ring-primary-500/20 dark:border-secondary-600 dark:bg-secondary-700 dark:text-secondary-100"
            />
            <button
              type="submit"
              disabled={busy || phrase.trim().split(/\s+/).length < 12}
              className="w-full rounded-lg bg-primary-500 px-4 py-2.5 text-sm font-medium text-white hover:bg-primary-600 disabled:opacity-50"
            >
              {busy ? 'Unlocking…' : 'Unlock'}
            </button>
          </form>
        )}

        {error && <p className="text-sm text-danger-500 dark:text-danger-400">{error}</p>}

        <div className="flex gap-4 text-sm">
          {hasPasskey !== false && (
            <button
              type="button"
              disabled={busy}
              onClick={() => {
                setError(null);
                setMode(mode === 'passkey' ? 'phrase' : 'passkey');
              }}
              className="text-primary-500 hover:underline disabled:opacity-50"
            >
              {mode === 'passkey' ? 'Use recovery phrase instead' : 'Use passkey instead'}
            </button>
          )}
          <button
            type="button"
            disabled={busy}
            onClick={() => void logout()}
            className="text-secondary-500 hover:underline disabled:opacity-50"
          >
            Sign out
          </button>
        </div>
      </div>
    </main>
  );
}
