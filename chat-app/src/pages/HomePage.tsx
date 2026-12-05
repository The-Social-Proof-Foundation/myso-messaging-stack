import { useEffect, useState } from 'react';
import { Fingerprint } from 'lucide-react';
import {
  useMessagingClient,
  useMessagingClientInitError,
  useMessagingClientLoading,
} from '../contexts/MessagingClientContext';
import { useMySocialAuth } from '../contexts/MySocialAuthContext';
import { AuthenticatedApp } from '../components/AuthenticatedApp';
import { Button } from '../components/Button';
import { TxStatusOverlay } from '../components/TxStatusOverlay';
import { UnlockAccountScreen } from '../components/UnlockAccountScreen';
import { useSignInStatus } from '../hooks/useSignInStatus';
import { clearLoginCelebration } from '../lib/mysocial-auth-storage';

export function HomePage() {
  const {
    auth,
    session,
    keypair,
    configError,
    walletOnlyBlocked,
    isUsingDevMessengerSigner,
    deriveKeyError,
    derivingKeypair,
    signInError,
    loginCelebration,
    finishLoginCelebration,
    logout,
    accountLocked,
    loginWithPasskey,
  } = useMySocialAuth();
  const [passkeyBusy, setPasskeyBusy] = useState(false);

  const messagingClient = useMessagingClient();
  const messagingClientInitError = useMessagingClientInitError();
  const messagingClientLoading = useMessagingClientLoading();

  const connected = Boolean(session?.user?.address && keypair);
  const messagingReady = Boolean(messagingClient && !messagingClientLoading);
  const celebrateLogin = loginCelebration && !signInError && !messagingClientInitError;
  const signInStatus = useSignInStatus(connected && messagingReady);
  const signInDone = signInStatus.phase === 'success';

  // The sign-in overlay would wait forever on a locked account: hand over to the unlock step.
  useEffect(() => {
    if (accountLocked && loginCelebration) finishLoginCelebration();
  }, [accountLocked, loginCelebration, finishLoginCelebration]);

  useEffect(() => {
    if (!celebrateLogin || !signInDone) return;
    clearLoginCelebration();
    const timer = window.setTimeout(() => finishLoginCelebration(), 1100);
    return () => window.clearTimeout(timer);
  }, [celebrateLogin, signInDone, finishLoginCelebration]);

  if (configError) {
    return (
      <main className="flex flex-1 items-center justify-center px-8">
        <div className="max-w-md text-center text-sm text-danger-500 dark:text-danger-400">
          {configError}
        </div>
      </main>
    );
  }

  if (accountLocked) return <UnlockAccountScreen />;

  if (celebrateLogin) {
    return (
      <TxStatusOverlay
        phase={signInStatus.phase}
        processingText={signInStatus.processingText}
      />
    );
  }

  if (auth && !session) {
    return (
      <main className="flex flex-1 flex-col items-center justify-center gap-4 px-8">
        <p className="text-center text-secondary-600 dark:text-secondary-400">
          Sign in with your MySocial account to open your wallet and use
          messaging.
        </p>
        <Button
          disabled={passkeyBusy}
          onClick={() => {
            setPasskeyBusy(true);
            void loginWithPasskey().finally(() => setPasskeyBusy(false));
          }}
          className="gap-2"
        >
          <Fingerprint className="h-4 w-4" aria-hidden />
          {passkeyBusy ? 'Signing in…' : 'Sign in with passkey'}
        </Button>
        {signInError && (
          <p className="text-center text-sm text-danger-500 dark:text-danger-400">
            {signInError}
          </p>
        )}
      </main>
    );
  }

  if (auth && session && walletOnlyBlocked && !keypair) {
    return (
      <main className="flex flex-1 items-center justify-center px-8">
        <p className="max-w-md text-center text-sm text-secondary-600 dark:text-secondary-400">
          This login is wallet-only. Use full MySocial sign-in (OAuth) so the app
          can derive your signing key, or set{' '}
          <code className="rounded bg-secondary-100 px-1 dark:bg-secondary-800">
            VITE_DEV_UNBLOCK_MESSAGING_UI=true
          </code>{' '}
          for a local dev signer.
        </p>
      </main>
    );
  }

  if (auth && session && !walletOnlyBlocked && derivingKeypair && !keypair) {
    return (
      <TxStatusOverlay phase="processing" processingText={signInStatus.processingText} />
    );
  }

  if (
    auth &&
    session &&
    !walletOnlyBlocked &&
    !derivingKeypair &&
    deriveKeyError &&
    !keypair
  ) {
    return (
      <main className="flex flex-1 items-center justify-center px-8">
        <div className="flex max-w-md items-center justify-center gap-3 text-center text-sm text-danger-500 dark:text-danger-400">
          <span>{deriveKeyError}</span>
          <button
            type="button"
            onClick={() => void logout()}
            className="shrink-0 text-sm text-secondary-400 underline-offset-2 hover:text-secondary-200 hover:underline"
          >
            Sign out
          </button>
        </div>
      </main>
    );
  }

  if (connected && messagingClientLoading) {
    return (
      <main className="flex flex-1 flex-col items-center justify-center gap-2">
        <span className="inline-block h-6 w-6 animate-spin rounded-full border-2 border-primary-500 border-t-transparent" />
        <p className="text-sm text-secondary-500 dark:text-secondary-400">
          Initializing messaging client…
        </p>
      </main>
    );
  }

  if (connected && messagingClientInitError) {
    return (
      <main className="flex flex-1 flex-col items-center justify-center gap-3 overflow-auto px-8">
        <p className="text-center text-sm font-medium text-danger-600 dark:text-danger-400">
          Messaging client failed to initialize (this often caused a blank page
          before; the error is shown below).
        </p>
        <pre className="max-h-[40vh] max-w-2xl overflow-auto whitespace-pre-wrap break-words rounded-lg border border-danger-200 bg-danger-50/80 p-4 text-left text-xs text-danger-900 dark:border-danger-800 dark:bg-danger-950/40 dark:text-danger-100">
          {messagingClientInitError}
        </pre>
        <p className="max-w-xl text-center text-xs text-secondary-600 dark:text-secondary-400">
          {messagingClientInitError.includes('RPC publish-tx lookup found 0') ? (
            <>
              The{' '}
              <code className="rounded bg-secondary-200 px-1 dark:bg-secondary-700">
                Version
              </code>{' '}
              shared object is missing on chain. Rebuild myso from myso-core and
              run{' '}
              <code className="rounded bg-secondary-200 px-1 dark:bg-secondary-700">
                myso start --force-regenesis --with-graphql --with-mydata
              </code>
              . See chat-app README → &quot;Version not found&quot;.
            </>
          ) : (
            <>
              Genesis package IDs (0x2 / 0xe110 / 0x50c1) are resolved
              automatically. Check{' '}
              <code className="rounded bg-secondary-200 px-1 dark:bg-secondary-700">
                VITE_MYSO_RPC_URL
              </code>{' '}
              and{' '}
              <code className="rounded bg-secondary-200 px-1 dark:bg-secondary-700">
                VITE_MYSO_GRAPHQL_URL
              </code>{' '}
              point at a reachable network with social bootstrap completed, and that VITE_RELAYER_URL is reachable.
            </>
          )}
        </p>
      </main>
    );
  }

  if (connected && messagingReady && !messagingClientInitError) {
    return (
      <AuthenticatedApp isUsingDevMessengerSigner={isUsingDevMessengerSigner} />
    );
  }

  return null;
}
