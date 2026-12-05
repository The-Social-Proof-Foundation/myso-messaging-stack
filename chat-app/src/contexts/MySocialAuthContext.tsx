import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from 'react';
import {
  SessionRevokedError,
  type MySocialAuth,
  type Session,
} from '@socialproof/mysocial-auth';
import { Ed25519Keypair } from '@socialproof/myso/keypairs/ed25519';
import {
  msUntilProactiveRefresh,
  rejectNonRefreshableSession,
  SESSION_CANNOT_REFRESH_MESSAGE,
  sessionLacksRefreshToken,
} from '../lib/auth-session-build';
import { deriveKeypairFromSubAndSalt } from '../lib/derive-mysocial-keypair';
import { getOrCreateDevMessengerKeypair } from '../lib/dev-signer';
import { getSaltFromSession } from '../lib/get-salt-from-session';
import {
  getMySocialAuth,
  getMySocialAuthConfigError,
  resetMySocialAuthInstance,
} from '../lib/mysocial-auth-client';
import {
  consumeAuthSessionRevoked,
  readStoredAuthSession,
  refreshAuthSessionIfNeeded,
} from '../lib/mysocial-session-refresh';
import { teardownMessagingPresence } from '../lib/messaging-presence-teardown';
import {
  clearLoginCelebration,
  getAuthSessionRaw,
  markLoginCelebration,
  peekLoginCelebration,
  removeAuthSession,
  SESSION_KEY,
  setAuthSessionRaw,
} from '../lib/mysocial-auth-storage';
import {
  canAttemptOAuthKeypairDerivation,
  isTrueWalletOnlySession,
  resolveOAuthSubForKeypair,
  shouldUseRedirectAuth,
} from '../lib/auth-utils';
import { clearSealedPreviews } from '../lib/sealed-preview-store';
import { stopMls } from '../lib/mls/mls-runtime';
import {
  chatAccountAddress,
  chatAccountSigner,
  chatAccountStatus,
  clearChatAccount,
  isChatPhraseSession,
  prepareChatAccount,
  resumeChatPhraseSession,
  signInChatAccountWithPasskey,
  subscribeChatAccount,
  unlockChatAccountWithPasskey,
  unlockChatAccountWithPhrase,
} from '../lib/account/account-session';
import { getStoredGroups } from '../lib/group-store';
import {
  ZKLOGIN_PROOF_EXPIRED_EVENT,
  clearZkLoginSessionMemory,
  isZkLoginAccount,
  restoreZkLoginSignerStatus,
  resumePendingZkLogin,
  sessionLooksLikeZkLogin,
  signInWithZkLogin,
  startZkLoginRedirect,
  zkLoginAddressSeed,
  zkLoginEphemeralKeypair,
  zkLoginPending,
  zkLoginProofInFlight,
  zkLoginProofRunning,
  zkLoginSignInFailure,
} from '../lib/zklogin-signin';

const SESSION_EXPIRED_MESSAGE =
  'Session expired — please sign in again';
const ZKLOGIN_EXPIRED_MESSAGE = 'Session expired. Sign in again.';

function applyRefreshTokenGuard(
  s: Session | null,
  setSignInError: (msg: string | null) => void,
): void {
  if (sessionLacksRefreshToken(s)) {
    console.warn(
      '[MySocialAuth] Session has no refresh_token; rejecting non-refreshable OAuth session.',
    );
    setSignInError(SESSION_CANNOT_REFRESH_MESSAGE);
  }
}

function isSessionRevokedOrExpiredError(e: unknown): boolean {
  if (e instanceof SessionRevokedError) return true;
  const message = e instanceof Error ? e.message : String(e);
  return /session revoked|session expired|401|unauthorized|invalid.*refresh/i.test(
    message,
  );
}

function devUnblockEnabled(): boolean {
  const v = import.meta.env.VITE_DEV_UNBLOCK_MESSAGING_UI;
  return v === 'true' || v === '1' || v === 'yes';
}

function applyDevSigner(
  setKeypair: (kp: Ed25519Keypair) => void,
  setIsUsingDevMessengerSigner: (v: boolean) => void,
  setDeriveKeyError: (v: string | null) => void,
  setDerivingKeypair: (v: boolean) => void,
): void {
  setKeypair(getOrCreateDevMessengerKeypair());
  setIsUsingDevMessengerSigner(true);
  setDeriveKeyError(null);
  setDerivingKeypair(false);
}

interface MySocialAuthContextValue {
  auth: MySocialAuth | null;
  session: Session | null;
  keypair: Ed25519Keypair | null;
  isUsingDevMessengerSigner: boolean;
  walletOnlyBlocked: boolean;
  deriveKeyError: string | null;
  derivingKeypair: boolean;
  configError: string | null;
  signInError: string | null;
  /** True only after Sign In in this tab, not when a saved session is restored. */
  loginCelebration: boolean;
  finishLoginCelebration: () => void;
  login: () => void;
  logout: () => Promise<void>;
  connectedAddress: string | undefined;
  retryKeypairDerivation: () => void;
  /** Signed in with Google/Apple, but the recovery phrase isn't unlocked in this browser yet. */
  accountLocked: boolean;
  unlockAccountWithPasskey: () => Promise<void>;
  unlockAccountWithPhrase: (phrase: string, savePasskey?: boolean) => Promise<void>;
  loginWithPasskey: () => Promise<void>;
}

const MySocialAuthContext = createContext<MySocialAuthContextValue | null>(null);

export function MySocialAuthProvider({
  children,
}: Readonly<{ children: ReactNode }>) {
  const [auth, setAuth] = useState<MySocialAuth | null>(() => getMySocialAuth());
  const configErrorFromEnv = useMemo(() => getMySocialAuthConfigError(), []);

  const saltUrl =
    import.meta.env.VITE_MYSOCIAL_SALT_URL ||
    'https://salt.testnet.mysocial.network/salt';

  const [session, setSession] = useState<Session | null>(null);
  // The sign-in key: the zkLogin ephemeral key, a dev signer or a salt-derived key. A zkLogin
  // sign-in is exposed as its social account (below), never as the ephemeral key.
  const [baseKeypair, setKeypair] = useState<Ed25519Keypair | null>(null);
  const accountStatus = useSyncExternalStore(subscribeChatAccount, chatAccountStatus);
  const [accountPreparing, setAccountPreparing] = useState(false);
  const [accountError, setAccountError] = useState<string | null>(null);
  const [accountNonce, setAccountNonce] = useState(0);
  const isZkBase = Boolean(baseKeypair && baseKeypair === zkLoginEphemeralKeypair());
  const isPhraseSession = Boolean(session) && isChatPhraseSession();
  const keypair =
    isZkBase || isPhraseSession ? (accountStatus === 'unlocked' ? chatAccountSigner() : null) : baseKeypair;
  const [isUsingDevMessengerSigner, setIsUsingDevMessengerSigner] =
    useState(false);
  const [deriveKeyError, setDeriveKeyError] = useState<string | null>(null);
  const [derivingKeypair, setDerivingKeypair] = useState(false);
  const [signInError, setSignInError] = useState<string | null>(null);
  const [loginCelebration, setLoginCelebration] = useState(peekLoginCelebration);
  const [deriveNonce, setDeriveNonce] = useState(0);

  const finishLoginCelebration = useCallback(() => {
    clearLoginCelebration();
    setLoginCelebration(false);
  }, []);

  const authRef = useRef(auth);
  authRef.current = auth;

  const hadSessionRef = useRef(false);
  const zkResumeStartedRef = useRef(false);
  const zkExpiryHandledRef = useRef(false);
  const logoutBecauseZkLoginExpiredRef = useRef<(message?: string) => Promise<void>>(async () => {});
  const proactiveRefreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(
    null,
  );
  const refreshBackoffUntilRef = useRef(0);

  const clearProactiveRefreshTimer = useCallback(() => {
    if (proactiveRefreshTimerRef.current != null) {
      clearTimeout(proactiveRefreshTimerRef.current);
      proactiveRefreshTimerRef.current = null;
    }
  }, []);

  const retryKeypairDerivation = useCallback(() => {
    setDeriveNonce((n) => n + 1);
    setAccountNonce((n) => n + 1);
  }, []);

  useEffect(() => {
    if (!auth) {
      setSession(null);
      clearProactiveRefreshTimer();
      return;
    }

    let cancelled = false;

    const applySession = (s: Session | null) => {
      if (cancelled) return;
      const revoked = consumeAuthSessionRevoked();
      let next = s;
      if (!next && !revoked) {
        const stored = readStoredAuthSession();
        if (stored && (zkLoginEphemeralKeypair() || isChatPhraseSession())) next = stored;
      }
      if (!next && revoked) {
        clearZkLoginSessionMemory();
        setKeypair(null);
        setSignInError(SESSION_EXPIRED_MESSAGE);
      } else if (next && !sessionLacksRefreshToken(next)) {
        setSignInError(null);
      }
      applyRefreshTokenGuard(next, setSignInError);
      hadSessionRef.current = Boolean(next);
      setSession(next);
      setDeriveNonce((n) => n + 1);
    };

    const rebindToSingletonAndSync = () => {
      resetMySocialAuthInstance();
      const next = getMySocialAuth();
      authRef.current = next;
      setAuth(next);
      if (!next) {
        applySession(null);
        return;
      }
      // setAuth triggers this effect to re-subscribe; also sync immediately if
      // the singleton identity did not change (shouldn't happen after reset).
      void next.getSession().then(applySession);
    };

    const onBroadcastOrSessionChanged = () => {
      // Broadcast / redirect wrote storage out-of-band and may have reset the
      // singleton — rebind React to the live client so we do not listen to orphans.
      const next = getMySocialAuth();
      if (next !== auth) {
        authRef.current = next;
        setAuth(next);
        if (!next) {
          applySession(null);
          return;
        }
      }
      const current = next ?? auth;
      void current.getSession().then(applySession);
    };

    void auth.getSession().then(async (s) => {
      if (cancelled) return;
      if (await rejectNonRefreshableSession(s)) {
        applySession(null);
        setSignInError(SESSION_CANNOT_REFRESH_MESSAGE);
        return;
      }
      applySession(s);
    });

    const unsub = auth.onAuthStateChange((s) => {
      if (!s && hadSessionRef.current) {
        if (getAuthSessionRaw() && zkLoginEphemeralKeypair()) return;
        setSignInError(SESSION_EXPIRED_MESSAGE);
        clearZkLoginSessionMemory();
        setKeypair(null);
        setIsUsingDevMessengerSigner(false);
        setDeriveKeyError(null);
      } else if (s) {
        if (sessionLacksRefreshToken(s)) {
          void rejectNonRefreshableSession(s).then(() => {
            if (cancelled) return;
            setSignInError(SESSION_CANNOT_REFRESH_MESSAGE);
            hadSessionRef.current = false;
            setSession(null);
            setKeypair(null);
            setDeriveNonce((n) => n + 1);
          });
          return;
        }
        applyRefreshTokenGuard(s, setSignInError);
      }
      hadSessionRef.current = Boolean(s);
      setSession(s);
      setDeriveNonce((n) => n + 1);
    });

    window.addEventListener(
      'mysocial-auth-broadcast-session',
      onBroadcastOrSessionChanged,
    );
    window.addEventListener(
      'mysocial-auth-session-changed',
      onBroadcastOrSessionChanged,
    );

    const onStorage = (event: StorageEvent) => {
      if (event.key !== SESSION_KEY && event.key !== null) return;
      // Cross-tab logout: avoid "session expired" toast from hadSessionRef.
      if (event.newValue == null) {
        hadSessionRef.current = false;
        setSignInError(null);
      }
      rebindToSingletonAndSync();
    };
    window.addEventListener('storage', onStorage);

    const onVisibilityChange = () => {
      if (document.visibilityState !== 'visible') return;
      const current = getMySocialAuth() ?? auth;
      void current.getSession().then(applySession);
    };
    document.addEventListener('visibilitychange', onVisibilityChange);

    return () => {
      cancelled = true;
      unsub();
      clearProactiveRefreshTimer();
      window.removeEventListener(
        'mysocial-auth-broadcast-session',
        onBroadcastOrSessionChanged,
      );
      window.removeEventListener(
        'mysocial-auth-session-changed',
        onBroadcastOrSessionChanged,
      );
      window.removeEventListener('storage', onStorage);
      document.removeEventListener('visibilitychange', onVisibilityChange);
    };
  }, [auth, clearProactiveRefreshTimer]);

  // Single app-owned proactive refresh (SDK proactiveRefresh is disabled).
  useEffect(() => {
    clearProactiveRefreshTimer();
    if (!auth || !session?.refresh_token?.trim()) return;

    const delay = Math.max(
      msUntilProactiveRefresh(session),
      refreshBackoffUntilRef.current - Date.now(),
    );
    proactiveRefreshTimerRef.current = setTimeout(() => {
      proactiveRefreshTimerRef.current = null;
      void refreshAuthSessionIfNeeded().then((result) => {
        if (result.status === 'transient') {
          refreshBackoffUntilRef.current = Date.now() + result.retryAfterMs;
        } else if (result.status === 'revoked') {
          refreshBackoffUntilRef.current = 0;
          clearZkLoginSessionMemory();
          setKeypair(null);
          setSignInError(SESSION_EXPIRED_MESSAGE);
        } else {
          refreshBackoffUntilRef.current = 0;
        }
        const s = readStoredAuthSession();
        if (s && !sessionLacksRefreshToken(s)) {
          setSignInError(null);
        }
        applyRefreshTokenGuard(s, setSignInError);
        hadSessionRef.current = Boolean(s);
        setSession(s);
        if (s) setDeriveNonce((n) => n + 1);
      });
    }, delay);

    return () => {
      clearProactiveRefreshTimer();
    };
  }, [auth, session, clearProactiveRefreshTimer]);

  const walletOnlyBlocked = Boolean(
    session && isTrueWalletOnlySession(session) && !devUnblockEnabled(),
  );
  // Profiles, groups and balances belong to the social account, not the bare zkLogin address.
  const connectedAddress = session?.user?.address ? (chatAccountAddress() ?? session.user.address) : undefined;

  useEffect(() => {
    if (!auth) {
      setKeypair(null);
      setIsUsingDevMessengerSigner(false);
      setDeriveKeyError(null);
      setDerivingKeypair(false);
      return;
    }

    if (!session) {
      if (getAuthSessionRaw() && zkLoginEphemeralKeypair()) return;
      setKeypair(null);
      setIsUsingDevMessengerSigner(false);
      setDeriveKeyError(null);
      setDerivingKeypair(false);
      return;
    }

    if (isChatPhraseSession()) {
      setKeypair(null);
      setIsUsingDevMessengerSigner(false);
      setDeriveKeyError(null);
      setDerivingKeypair(false);
      return;
    }

    const zkKeypair = zkLoginEphemeralKeypair();
    const expectedAddressEarly = session.user?.address;
    const zkSession = sessionLooksLikeZkLogin() || isZkLoginAccount();

    if (zkSession && zkKeypair && expectedAddressEarly && !zkLoginProofRunning() && !zkLoginPending()) {
      setKeypair(zkKeypair);
      setIsUsingDevMessengerSigner(false);
      setDeriveKeyError(null);
      setDerivingKeypair(false);
      return;
    }

    if (isTrueWalletOnlySession(session) && !zkSession) {
      if (devUnblockEnabled()) {
        applyDevSigner(
          setKeypair,
          setIsUsingDevMessengerSigner,
          setDeriveKeyError,
          setDerivingKeypair,
        );
        return;
      }
      setKeypair(null);
      setIsUsingDevMessengerSigner(false);
      setDeriveKeyError(
        'This session is wallet-only. Sign in with MySocial (Google, Apple, etc.) so the app can derive your signing key from the salt service.',
      );
      setDerivingKeypair(false);
      return;
    }

    const expectedAddress = session.user?.address;
    const zkStillSigningIn =
      !expectedAddress &&
      sessionLooksLikeZkLogin() &&
      !signInError &&
      (zkLoginProofInFlight() || zkLoginPending());
    if (zkStillSigningIn) {
      setKeypair(null);
      setIsUsingDevMessengerSigner(false);
      setDeriveKeyError(null);
      setDerivingKeypair(true);
      if (!zkLoginProofRunning() && zkLoginPending() && !zkResumeStartedRef.current) {
        zkResumeStartedRef.current = true;
        void resumePendingZkLogin().catch((e: unknown) => {
          const message = e instanceof Error ? e.message : 'Sign in failed.';
          finishLoginCelebration();
          setSignInError(message);
          setDeriveKeyError(message);
          setDerivingKeypair(false);
        });
      }
      return;
    }

    if (zkSession) {
      let cancelled = false;
      setIsUsingDevMessengerSigner(false);
      setDeriveKeyError(null);
      setDerivingKeypair(true);
      void (async () => {
        const status = await restoreZkLoginSignerStatus();
        if (cancelled) return;
        if (status === 'clock-unavailable') {
          window.setTimeout(() => {
            if (!cancelled) setDeriveNonce((n) => n + 1);
          }, 2000);
          return;
        }
        if (status === 'ok') {
          const kp = zkLoginEphemeralKeypair();
          if (kp) {
            zkExpiryHandledRef.current = false;
            setKeypair(kp);
            setDerivingKeypair(false);
            return;
          }
        }
        if (zkLoginPending() || zkLoginProofInFlight()) {
          if (!zkLoginProofRunning() && zkLoginPending() && !zkResumeStartedRef.current) {
            zkResumeStartedRef.current = true;
            try {
              await resumePendingZkLogin();
              if (cancelled) return;
              const kp = zkLoginEphemeralKeypair();
              if (kp) {
                zkExpiryHandledRef.current = false;
                setKeypair(kp);
                setDerivingKeypair(false);
                return;
              }
            } catch (e: unknown) {
              if (cancelled) return;
              const message = e instanceof Error ? e.message : 'Sign in failed.';
              finishLoginCelebration();
              setSignInError(message);
              setDeriveKeyError(message);
              setDerivingKeypair(false);
              return;
            }
          }
          return;
        }
        // A sign-in that failed partway (e.g. the salt service was unreachable) leaves the same
        // half-built session as an expired proof; tear it down but report the real reason.
        await logoutBecauseZkLoginExpiredRef.current(zkLoginSignInFailure() ?? undefined);
      })();
      return () => {
        cancelled = true;
      };
    }

    if (!expectedAddress) {
      if (signInError) {
        setKeypair(null);
        setIsUsingDevMessengerSigner(false);
        setDeriveKeyError(signInError);
        setDerivingKeypair(false);
        return;
      }
      if (devUnblockEnabled()) {
        applyDevSigner(
          setKeypair,
          setIsUsingDevMessengerSigner,
          setDeriveKeyError,
          setDerivingKeypair,
        );
        return;
      }
      setKeypair(null);
      setIsUsingDevMessengerSigner(false);
      setDeriveKeyError('Session has no wallet address.');
      setDerivingKeypair(false);
      return;
    }

    if (!canAttemptOAuthKeypairDerivation(session)) {
      if (devUnblockEnabled()) {
        applyDevSigner(
          setKeypair,
          setIsUsingDevMessengerSigner,
          setDeriveKeyError,
          setDerivingKeypair,
        );
        return;
      }
      setKeypair(null);
      setIsUsingDevMessengerSigner(false);
      setDeriveKeyError(
        'This session is missing OAuth credentials needed to derive your signing key.',
      );
      setDerivingKeypair(false);
      return;
    }

    let cancelled = false;
    setDerivingKeypair(true);
    setDeriveKeyError(null);

    (async () => {
      try {
        const sub = resolveOAuthSubForKeypair(session);
        if (!sub) {
          throw new Error('Session is missing OAuth sub for keypair derivation.');
        }

        const salt = await getSaltFromSession(auth, session, saltUrl);
        const kp = await deriveKeypairFromSubAndSalt({
          sub,
          salt,
          expectedAddress,
        });

        if (!cancelled) {
          setKeypair(kp);
          setIsUsingDevMessengerSigner(false);
          setDeriveKeyError(null);

          try {
            const raw = getAuthSessionRaw();
            if (raw) {
              const parsed = JSON.parse(raw) as Session & { salt?: string };
              if (parsed.salt !== salt) {
                parsed.salt = salt;
                setAuthSessionRaw(JSON.stringify(parsed));
                // Re-sync singleton after out-of-band storage write.
                void auth.getSession();
              }
            }
          } catch {
            // ignore
          }
        }
      } catch (e) {
        if (!cancelled) {
          if (isSessionRevokedOrExpiredError(e)) {
            setSignInError(SESSION_EXPIRED_MESSAGE);
            setKeypair(null);
            setIsUsingDevMessengerSigner(false);
            setDeriveKeyError(null);
            setDerivingKeypair(false);
            return;
          }
          if (devUnblockEnabled()) {
            applyDevSigner(
              setKeypair,
              setIsUsingDevMessengerSigner,
              setDeriveKeyError,
              setDerivingKeypair,
            );
            console.warn(
              '[MySocialAuth] OAuth keypair derivation failed; using dev signer:',
              e,
            );
          } else {
            setKeypair(null);
            setIsUsingDevMessengerSigner(false);
            setDeriveKeyError(
              e instanceof Error ? e.message : 'Failed to derive signing key.',
            );
            setDerivingKeypair(false);
          }
        }
      } finally {
        if (!cancelled) {
          setDerivingKeypair(false);
        }
      }
    })();

    return () => {
      cancelled = true;
    };
  }, [auth, session, saltUrl, deriveNonce, signInError, finishLoginCelebration]);

  // A Google/Apple sign-in signs as its social account: load it (or create it on a first-ever
  // sign-in) and unlock it from this browser's phrase copy when there is one.
  useEffect(() => {
    if (!isZkBase) return;
    const addressSeed = zkLoginAddressSeed();
    if (!addressSeed) return;
    let cancelled = false;
    setAccountPreparing(true);
    setAccountError(null);
    void prepareChatAccount(addressSeed)
      .catch((e: unknown) => {
        if (!cancelled) setAccountError(e instanceof Error ? e.message : 'Could not load your account.');
      })
      .finally(() => {
        if (!cancelled) setAccountPreparing(false);
      });
    return () => {
      cancelled = true;
    };
  }, [isZkBase, baseKeypair, accountNonce]);

  useEffect(() => {
    if (!isPhraseSession) return;
    let cancelled = false;
    setAccountPreparing(true);
    setAccountError(null);
    void resumeChatPhraseSession()
      .catch((e: unknown) => {
        if (!cancelled) setAccountError(e instanceof Error ? e.message : 'Could not load your account.');
      })
      .finally(() => {
        if (!cancelled) setAccountPreparing(false);
      });
    return () => {
      cancelled = true;
    };
  }, [isPhraseSession, accountNonce]);

  const loginWithPasskey = useCallback(async () => {
    setSignInError(null);
    try {
      await signInChatAccountWithPasskey();
      const stored = readStoredAuthSession();
      if (stored) {
        hadSessionRef.current = true;
        setSession(stored);
      }
    } catch (e) {
      setSignInError(e instanceof Error ? e.message : 'Passkey sign-in failed.');
    }
  }, []);

  const unlockAccountWithPasskey = useCallback(() => unlockChatAccountWithPasskey(), []);
  const unlockAccountWithPhrase = useCallback(
    (phrase: string, savePasskey?: boolean) => unlockChatAccountWithPhrase(phrase, savePasskey),
    [],
  );

  const login = useCallback(() => {
    setSignInError(null);
    const a = authRef.current;
    if (!a) {
      setSignInError('MySocial auth is not configured.');
      return;
    }

    const beginSigningIn = () => {
      markLoginCelebration();
      setLoginCelebration(true);
    };

    if (shouldUseRedirectAuth()) {
      beginSigningIn();
      void startZkLoginRedirect('none').catch((e: unknown) => {
        finishLoginCelebration();
        setSignInError(e instanceof Error ? e.message : 'Sign-in failed or was cancelled.');
      });
      return;
    }
    setDerivingKeypair(true);
    void signInWithZkLogin('none', { onAuthWindowClosed: beginSigningIn })
      .then(async () => {
        const next = authRef.current;
        const stored = next ? await next.getSession() : null;
        if (stored) {
          setSession(stored);
          hadSessionRef.current = true;
        }
        const zkKeypair = zkLoginEphemeralKeypair();
        if (zkKeypair) {
          setKeypair(zkKeypair);
          setDeriveKeyError(null);
          setIsUsingDevMessengerSigner(false);
        }
        setDeriveNonce((n) => n + 1);
      })
      .catch((e: unknown) => {
        const message = e instanceof Error ? e.message : 'Sign-in failed or was cancelled.';
        finishLoginCelebration();
        setSignInError(message);
        setDeriveKeyError(message);
        setDerivingKeypair(false);
      })
      .finally(() => {
        setDerivingKeypair(false);
      });
  }, [finishLoginCelebration]);

  const logout = useCallback(async () => {
    // Clear before signOut so onAuthStateChange(null) does not show "session expired"
    hadSessionRef.current = false;
    setSignInError(null);
    finishLoginCelebration();
    clearProactiveRefreshTimer();
    // Close relayer WS (group + user feed) so peers see offline even if we
    // stay on the sign-in page after logout.
    await teardownMessagingPresence();
    const a = authRef.current;
    try {
      if (a) {
        await a.signOut();
      }
    } finally {
      // Clear OAuth session only. Keep IndexedDB zk proof for the next sign-in.
      removeAuthSession();
      clearZkLoginSessionMemory();
      await clearChatAccount();
      setAccountError(null);
      // Decrypted previews must not outlive the session (iOS parity: logout wipes the vault).
      void clearSealedPreviews();
      // MLS: leave every group, retire this device's KeyPackages, wipe its sealed state.
      void stopMls(getStoredGroups().map((g) => g.groupId));
      setSession(null);
      setKeypair(null);
      setIsUsingDevMessengerSigner(false);
      setDeriveKeyError(null);
    }
  }, [clearProactiveRefreshTimer, finishLoginCelebration]);

  const logoutBecauseZkLoginExpired = useCallback(
    async (message: string = ZKLOGIN_EXPIRED_MESSAGE) => {
      if (zkExpiryHandledRef.current) return;
      zkExpiryHandledRef.current = true;
      zkResumeStartedRef.current = false;
      await logout();
      setSignInError(message);
    },
    [logout],
  );
  logoutBecauseZkLoginExpiredRef.current = logoutBecauseZkLoginExpired;

  useEffect(() => {
    if (keypair) zkExpiryHandledRef.current = false;
  }, [keypair]);

  useEffect(() => {
    const onExpired = () => {
      void logoutBecauseZkLoginExpired();
    };
    window.addEventListener(ZKLOGIN_PROOF_EXPIRED_EVENT, onExpired);
    return () => window.removeEventListener(ZKLOGIN_PROOF_EXPIRED_EVENT, onExpired);
  }, [logoutBecauseZkLoginExpired]);

  useEffect(() => {
    const maybeExpire = () => {
      if (zkLoginPending() || zkLoginProofInFlight()) return;
      // Logged out on purpose: keep IndexedDB proof for the next sign-in.
      if (!sessionLooksLikeZkLogin()) return;
      void restoreZkLoginSignerStatus().then((status) => {
        if (status === 'expired' || status === 'invalid' || status === 'missing') {
          void logoutBecauseZkLoginExpired(zkLoginSignInFailure() ?? undefined);
        }
      });
    };
    const onFocus = () => maybeExpire();
    const onVisibility = () => {
      if (document.visibilityState === 'visible') maybeExpire();
    };
    window.addEventListener('focus', onFocus);
    document.addEventListener('visibilitychange', onVisibility);
    const interval = window.setInterval(maybeExpire, 60_000);
    maybeExpire();
    return () => {
      window.removeEventListener('focus', onFocus);
      document.removeEventListener('visibilitychange', onVisibility);
      window.clearInterval(interval);
    };
  }, [logoutBecauseZkLoginExpired, session]);

  const configError = auth ? null : configErrorFromEnv;

  const value = useMemo(
    (): MySocialAuthContextValue => ({
      auth,
      session,
      keypair,
      isUsingDevMessengerSigner,
      walletOnlyBlocked,
      deriveKeyError: deriveKeyError ?? accountError,
      derivingKeypair: derivingKeypair || accountPreparing,
      configError,
      signInError,
      loginCelebration,
      finishLoginCelebration,
      login,
      logout,
      connectedAddress,
      retryKeypairDerivation,
      accountLocked: (isZkBase || isPhraseSession) && accountStatus === 'locked' && !accountPreparing,
      unlockAccountWithPasskey,
      unlockAccountWithPhrase,
      loginWithPasskey,
    }),
    [
      auth,
      session,
      keypair,
      isUsingDevMessengerSigner,
      walletOnlyBlocked,
      deriveKeyError,
      accountError,
      derivingKeypair,
      accountPreparing,
      configError,
      signInError,
      loginCelebration,
      finishLoginCelebration,
      login,
      logout,
      connectedAddress,
      retryKeypairDerivation,
      isZkBase,
      isPhraseSession,
      accountStatus,
      unlockAccountWithPasskey,
      unlockAccountWithPhrase,
      loginWithPasskey,
    ],
  );

  return (
    <MySocialAuthContext.Provider value={value}>
      {children}
    </MySocialAuthContext.Provider>
  );
}

export function useMySocialAuth(): MySocialAuthContextValue {
  const ctx = useContext(MySocialAuthContext);
  if (!ctx) {
    throw new Error('useMySocialAuth must be used within MySocialAuthProvider');
  }
  return ctx;
}

/** On-chain identity: the signer (a Google/Apple sign-in signs as its social account), else the session address. */
export function useAuthenticatedAddress(): string | undefined {
  const { keypair, connectedAddress, derivingKeypair } = useMySocialAuth();
  if (keypair && !derivingKeypair) return keypair.toMySoAddress();
  return connectedAddress;
}
