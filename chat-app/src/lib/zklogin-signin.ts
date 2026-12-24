import type { ClientWithCoreApi } from '@socialproof/myso/client';
import type { Signer, Keypair } from '@socialproof/myso/cryptography';
import { Ed25519Keypair } from '@socialproof/myso/keypairs/ed25519';
import type { Transaction } from '@socialproof/myso/transactions';
import {
  decodeJwt,
  genAddressSeed,
  generateNonce,
  generateRandomness,
  getExtendedEphemeralPublicKey,
  getZkLoginSignature,
  jwtToAddress,
} from '@socialproof/myso/zklogin';
import { readMySocialAuthConfig } from './mysocial-auth-config';
import { refreshAuthSessionNow } from './mysocial-session-refresh';
import { getCurrentNetwork } from './network-utils';
import { signAndExecuteTransactionAndWait } from './sign-and-wait';
import { getAuthSessionRaw, setAuthSessionRaw } from './mysocial-auth-storage';
import {
  loginIdentityAction,
  oauthTokenFromAuthResult,
  readLegacySessionCopy,
  serializePendingLogin,
  shouldMintMessagingKey,
  stripLegacyPendingSecret,
  type LegacySessionCopy,
} from './zklogin/identity';
import {
  clearZkLoginProof,
  clearZkLoginSigner as clearPersistedZkLoginSigner,
  forgetDecryptedZkLoginSigner,
  loadZkLoginSigner,
  saveZkLoginSigner,
  type ZkLoginRestoreRecord,
} from './zklogin/persist';
import { zkLoginProverNetwork } from './zklogin/prover-network';
import {
  adoptChatPhraseSignIn,
  chatAccountAddress,
  chatAccountPersonalMessageSignature,
  chatAccountTransactionSignature,
} from './account/account-session';

const ACCOUNT_FLAG = 'mysocial_zklogin_account';
const PENDING_KEY = 'mysocial_zklogin_pending';
const CURRENT_KEY = 'mysocial_zklogin_current';
const BROADCAST_CHANNEL_NAME = 'mysocial-auth';
const PROVER_URL =
  import.meta.env.VITE_ZKLOGIN_PROVER_URL ||
  'https://prover.testnet.mysocial.network/prove';
const PROOF_VERSION = 3;
const SEVEN_DAYS_MS = 7 * 24 * 60 * 60 * 1000;
const DEFAULT_MAX_EPOCH_DELTA = 30;
const CLOCK_CACHE_MS = 60_000;

export const ZKLOGIN_PROOF_EXPIRED_EVENT = 'mysocial-zklogin-expired';
export type ZkLoginRestoreStatus = 'ok' | 'expired' | 'missing' | 'clock-unavailable' | 'invalid';

/** This OAuth subject is not the person whose chat key is stored on this browser. */
export class ZkLoginAccountSwitchError extends Error {
  constructor() {
    super('This sign-in is for a different account.');
    this.name = 'ZkLoginAccountSwitchError';
  }
}

type ChainClock = { epoch: number; epochDurationMs: number; maxEpochDelta: number | null };

type ZkProof = {
  proofPoints: { a: string[]; b: string[][]; c: string[] };
  issBase64Details: { value: string; indexMod4: number };
  headerBase64: string;
  proofVersion: number;
};

type Pending = {
  ephemeral: Ed25519Keypair;
  randomness: string;
  maxEpoch: number;
  nonce: string;
  clock?: ChainClock;
};

type ZkSession = Pending & {
  address: string;
  addressSeed: string;
  proof: ZkProof;
};

type AuthResult = {
  type?: string;
  nonce?: string;
  state?: string;
  id_token?: string;
  access_token?: string;
  session_access_token?: string;
  refresh_token?: string;
  expires_in?: number;
  error?: string;
  user?: { address?: string; sub?: string; email?: string; name?: string; accountKind?: string };
  signingKey?: string;
  mnemonic?: string;
};

const ACCOUNT_SWITCH_FLAG = 'mysocial_zklogin_account_switch';
const PROOF_KEY = 'mysocial_zklogin_proving';
const PROOF_RECOVERED_KEY = 'mysocial_zklogin_proof_recovered';
const proofRecoveredListeners = new Set<() => void>();

let pending: Pending | null = null;
let current: ZkSession | null = null;
const zkLoginKeypairs = new WeakSet<Keypair>();
let proofInFlight = false;
let proofGaveUp = false;
/** Why the last sign-in in this tab stopped, so the session teardown can say so instead of "expired". */
let lastSignInFailure: string | null = null;
let finishFlight: Promise<{ address: string; keypair: Ed25519Keypair }> | null = null;
let cachedClock: (ChainClock & { at: number }) | null = null;

function markProofInFlight(): void {
  proofInFlight = true;
  try {
    sessionStorage.setItem(PROOF_KEY, '1');
  } catch {
    // ignore quota / private mode
  }
}

function clearProofInFlight(): void {
  proofInFlight = false;
  try {
    sessionStorage.removeItem(PROOF_KEY);
  } catch {
    // ignore
  }
}

function setProofRecovered(next: boolean): void {
  try {
    if (next) sessionStorage.setItem(PROOF_RECOVERED_KEY, '1');
    else sessionStorage.removeItem(PROOF_RECOVERED_KEY);
  } catch {
    // ignore quota / private mode
  }
  proofRecoveredListeners.forEach((listener) => listener());
}

/** True when this tab's sign-in reused the on-device proof instead of calling the prover. Survives the redirect reload. */
export function zkLoginProofRecovered(): boolean {
  try {
    return sessionStorage.getItem(PROOF_RECOVERED_KEY) === '1';
  } catch {
    return false;
  }
}

export function subscribeZkLoginProofRecovered(onStoreChange: () => void): () => void {
  proofRecoveredListeners.add(onStoreChange);
  return () => {
    proofRecoveredListeners.delete(onStoreChange);
  };
}

/** True while this page is still waiting on the zkLogin prover. */
export function zkLoginProofRunning(): boolean {
  return proofInFlight;
}

/** True while the OAuth session is stored and the zkLogin proof is still being built. */
export function zkLoginProofInFlight(): boolean {
  if (proofInFlight) return true;
  try {
    return sessionStorage.getItem(PROOF_KEY) === '1';
  } catch {
    return false;
  }
}

/** The error that ended this tab's last sign-in attempt, or null if it didn't fail. */
export function zkLoginSignInFailure(): string | null {
  return proofGaveUp ? lastSignInFailure : null;
}

/** True when a zkLogin nonce is saved and the proof has not been stored yet. */
export function zkLoginPending(): boolean {
  if (proofGaveUp) return false;
  if (pending) return true;
  try {
    return sessionStorage.getItem(PENDING_KEY) != null;
  } catch {
    return false;
  }
}

export function isZkLoginAccount(): boolean {
  if (typeof window === 'undefined') return false;
  return localStorage.getItem(ACCOUNT_FLAG) === '1';
}

export function zkLoginEphemeralKeypair(): Ed25519Keypair | null {
  if (current) zkLoginKeypairs.add(current.ephemeral);
  return current?.ephemeral ?? null;
}

/** Whether `keypair` came from {@link zkLoginEphemeralKeypair}, even if the session was reloaded or dropped since. */
export function isZkLoginKeypair(keypair: Keypair): boolean {
  return zkLoginKeypairs.has(keypair);
}

/**
 * The on-chain account of a Google/Apple sign-in: the social account (zkLogin + phrase multisig)
 * once it is loaded, else the bare zkLogin address while sign-in is still finishing. Chain
 * transactions, group membership and relayer auth all use it.
 */
export function zkLoginChainAddress(): string | null {
  return chatAccountAddress() ?? current?.address ?? null;
}

/** The zkLogin member's address seed, used to create the social account on a first sign-in. */
export function zkLoginAddressSeed(): string | null {
  return current?.addressSeed ?? null;
}

function persistSessionCache(): void {
  if (typeof window === 'undefined') return;
  // The chat key and address seed live only in the encrypted IndexedDB record.
  sessionStorage.removeItem(CURRENT_KEY);
  if (current) localStorage.setItem(ACCOUNT_FLAG, '1');
}

function legacyCopyToRecord(copy: LegacySessionCopy): ZkLoginRestoreRecord | null {
  if (!copy.address || !copy.addressSeed || !copy.proofPoints || !copy.issBase64Details) return null;
  if (!copy.headerBase64 || copy.maxEpoch == null) return null;
  return {
    address: copy.address,
    addressSeed: copy.addressSeed,
    maxEpoch: copy.maxEpoch,
    proofPoints: copy.proofPoints,
    issBase64Details: copy.issBase64Details,
    headerBase64: copy.headerBase64,
    proofVersion: copy.proofVersion ?? PROOF_VERSION,
    sub: copy.sub,
  };
}

/**
 * One-time move of a plaintext sessionStorage chat key into the encrypted store.
 * The sessionStorage copy is removed in the same turn, even when IndexedDB already has a key.
 */
async function adoptLegacySessionCopy(): Promise<void> {
  if (typeof window === 'undefined') return;
  const raw = sessionStorage.getItem(CURRENT_KEY);
  if (!raw) return;
  sessionStorage.removeItem(CURRENT_KEY);
  const copy = readLegacySessionCopy(raw);
  if (!copy) return;
  const existing = await loadZkLoginSigner().catch(() => null);
  if (existing?.secret) return;
  await saveZkLoginSigner(copy.secret, legacyCopyToRecord(copy), copy.sub);
}

/**
 * Signer whose address is the zkLogin account. Chain calls such as paid-messaging
 * `setPolicy` read `toMySoAddress()` and `signAndExecuteTransaction`.
 */
export function zkLoginTransactionSigner(ephemeral: Keypair): Signer {
  const address = zkLoginChainAddress();
  if (!address) return ephemeral;
  return new Proxy(ephemeral, {
    get(target, prop, receiver) {
      if (prop === 'toMySoAddress') return () => address;
      if (prop === 'signAndExecuteTransaction') {
        return async (input: { transaction: Transaction; client: ClientWithCoreApi }) => {
          const digest = await signAndExecuteTransactionAndWait(
            input.client,
            ephemeral,
            input.transaction,
            {
              logPrefix: 'PaidMessaging',
              senderAddress: address,
              signTransactionBytes: async (txBytes) => {
                const signature = await zkLoginChainSignature(txBytes);
                if (!signature) {
                  throw new Error('Sign in again so this zkLogin account can sign the transaction.');
                }
                return signature;
              },
            },
          );
          if (!digest) {
            throw new Error('Paid messaging transaction did not return a digest.');
          }
          return {
            $kind: 'Transaction' as const,
            Transaction: { digest, status: { success: true } },
          };
        };
      }
      const value = Reflect.get(target, prop, receiver);
      return typeof value === 'function' ? value.bind(target) : value;
    },
  }) as Signer;
}

async function requireActiveZkSession(): Promise<ZkSession> {
  if (!current) {
    const restored = await restoreZkLoginSignerStatus();
    if (restored === 'expired' || restored === 'invalid' || restored === 'missing') {
      notifyZkLoginProofExpired();
      throw new Error('Sign in again to refresh zkLogin.');
    }
    if (restored !== 'ok' || !current) {
      throw new Error('Sign in again so this zkLogin account can sign the transaction.');
    }
  }
  let clock: ChainClock;
  try {
    clock = await chainClock();
  } catch {
    throw new Error('Could not read the current epoch.');
  }
  if (zkLoginProofExpiredOnChain(clock.epoch, current.maxEpoch, clock.maxEpochDelta)) {
    await discardUnusableProof();
    notifyZkLoginProofExpired();
    throw new Error('Sign in again to refresh zkLogin.');
  }
  if (!proofAcceptable(current.proof)) {
    await discardUnusableProof();
    throw new Error('Sign in again to refresh zkLogin.');
  }
  return current;
}

/** Transaction signature as {@link zkLoginChainAddress}: the account multisig, signed by its phrase member. */
export async function zkLoginChainSignature(txBytes: Uint8Array): Promise<string | null> {
  if (chatAccountAddress()) return chatAccountTransactionSignature(txBytes);
  const session = await requireActiveZkSession();
  const signed = await session.ephemeral.signTransaction(txBytes);
  return getZkLoginSignature({
    inputs: {
      proofPoints: session.proof.proofPoints,
      issBase64Details: session.proof.issBase64Details,
      headerBase64: session.proof.headerBase64,
      addressSeed: session.addressSeed,
    },
    maxEpoch: session.maxEpoch,
    userSignature: signed.signature,
  });
}

/** Personal-message signature as {@link zkLoginChainAddress}; never exports the ephemeral key. */
export async function zkLoginPersonalMessageSignature(bytes: Uint8Array): Promise<string | null> {
  if (chatAccountAddress()) return chatAccountPersonalMessageSignature(bytes);
  const session = await requireActiveZkSession();
  const signed = await session.ephemeral.signPersonalMessage(bytes);
  return getZkLoginSignature({
    inputs: {
      proofPoints: session.proof.proofPoints,
      issBase64Details: session.proof.issBase64Details,
      headerBase64: session.proof.headerBase64,
      addressSeed: session.addressSeed,
    },
    maxEpoch: session.maxEpoch,
    userSignature: signed.signature,
  });
}

/**
 * Drop in-memory zkLogin state and the decrypted key cache.
 * The encrypted IndexedDB key stays so the same user signs back in as the same chat member.
 * Pending OAuth state is removed too — call this only when leaving the sign-in attempt.
 */
export function clearZkLoginSessionMemory(): void {
  current = null;
  pending = null;
  proofGaveUp = false;
  forgetDecryptedZkLoginSigner();
  if (typeof window !== 'undefined') {
    sessionStorage.removeItem(PENDING_KEY);
    sessionStorage.removeItem(CURRENT_KEY);
    sessionStorage.removeItem(PROOF_KEY);
  }
}

/**
 * End the active zkLogin session in this tab.
 * Does **not** delete the encrypted chat key. Logout keeps it for the next sign-in.
 */
export function clearZkLoginSigner(): void {
  clearZkLoginSessionMemory();
}

function authConfig() {
  const { config, error } = readMySocialAuthConfig();
  if (!config) throw new Error(error || 'MySocial auth is not configured.');
  return config;
}

function rpcUrl(): string {
  return import.meta.env.VITE_MYSO_RPC_URL || 'https://fullnode.testnet.mysocial.network:9000';
}

function saltApi(): string {
  return authConfig().apiBaseUrl.replace(/\/$/, '');
}

async function chainClock(): Promise<ChainClock> {
  if (cachedClock && Date.now() - cachedClock.at < CLOCK_CACHE_MS) {
    const { at: _at, ...clock } = cachedClock;
    return clock;
  }
  const response = await fetch(rpcUrl(), {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      jsonrpc: '2.0',
      id: 1,
      method: 'mysox_getLatestMySoSystemState',
      params: [],
    }),
  });
  const body = (await response.json()) as {
    result?: {
      epoch?: string | number;
      epochDurationMs?: string | number;
      zkloginMaxEpochUpperBoundDelta?: string | number;
    };
  };
  const epoch = Number(body.result?.epoch);
  const duration = Number(body.result?.epochDurationMs);
  const delta = Number(body.result?.zkloginMaxEpochUpperBoundDelta);
  if (!Number.isFinite(epoch)) throw new Error('Could not read the current epoch.');
  const clock: ChainClock = {
    epoch,
    epochDurationMs: Number.isFinite(duration) && duration > 0 ? duration : 86_400_000,
    maxEpochDelta: Number.isFinite(delta) && delta > 0 ? delta : null,
  };
  cachedClock = { ...clock, at: Date.now() };
  return clock;
}

function chainEpochCap(maxEpochDelta: number | null): number {
  return maxEpochDelta != null && maxEpochDelta > 0 ? maxEpochDelta : DEFAULT_MAX_EPOCH_DELTA;
}

function horizonEpochs(epochDurationMs: number, maxEpochDelta: number | null): number {
  const chainCap = chainEpochCap(maxEpochDelta);
  if (getCurrentNetwork() !== 'mainnet') return chainCap;
  const sevenDays = Math.max(1, Math.ceil(SEVEN_DAYS_MS / epochDurationMs));
  return Math.max(1, Math.min(sevenDays, chainCap));
}

function proofExceedsChainCap(epoch: number, maxEpoch: number, maxEpochDelta: number | null): boolean {
  return maxEpoch > epoch + chainEpochCap(maxEpochDelta);
}

export function zkLoginProofExpiredOnChain(
  epoch: number,
  maxEpoch: number,
  maxEpochDelta: number | null,
): boolean {
  return epoch >= maxEpoch || proofExceedsChainCap(epoch, maxEpoch, maxEpochDelta);
}

/** The prover needs a real OIDC id_token (three segments, `alg` in the header). Session JWTs fail this. */
function requireOidcIdToken(jwt: string): void {
  const parts = jwt.split('.');
  if (parts.length !== 3 || !parts[0] || !parts[1]) {
    throw new Error('Sign-in did not return an OpenID token. Sign in again with Google or Apple.');
  }
  try {
    const padded = parts[0].replace(/-/g, '+').replace(/_/g, '/');
    const header = JSON.parse(atob(padded.padEnd(padded.length + ((4 - (padded.length % 4)) % 4), '='))) as {
      alg?: string;
    };
    if (!header.alg) {
      throw new Error('Sign-in token is missing a JWT algorithm. Sign in again.');
    }
  } catch (error) {
    if (error instanceof Error && error.message.startsWith('Sign-in')) throw error;
    throw new Error('Sign-in token is not a readable JWT. Sign in again.');
  }
}

function jwtClaims(jwt: string): { nonce?: string } {
  const payload = jwt.split('.')[1] ?? '';
  const padded = payload.replace(/-/g, '+').replace(/_/g, '/');
  const json = atob(padded.padEnd(padded.length + ((4 - (padded.length % 4)) % 4), '='));
  return JSON.parse(json) as { nonce?: string };
}

function base64UrlBits(value: string): number[] {
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_';
  const bits: number[] = [];
  for (const char of value) {
    const index = alphabet.indexOf(char);
    if (index < 0) throw new Error('Invalid token encoding.');
    for (let shift = 5; shift >= 0; shift -= 1) bits.push((index >> shift) & 1);
  }
  return bits;
}

function decodePackedClaim(value: string, index: number): string {
  let bits = base64UrlBits(value);
  const first = index % 4;
  if (first === 1) bits = bits.slice(2);
  else if (first === 2) bits = bits.slice(4);
  else if (first !== 0) throw new Error('Issuer claim is not packed.');
  const last = (index + value.length - 1) % 4;
  if (last === 2) bits = bits.slice(0, -2);
  else if (last === 1) bits = bits.slice(0, -4);
  else if (last !== 3) throw new Error('Issuer claim is not packed.');
  const bytes = new Uint8Array(bits.length / 8);
  for (let i = 0; i < bytes.length; i += 1) {
    bytes[i] = parseInt(bits.slice(i * 8, i * 8 + 8).join(''), 2);
  }
  return new TextDecoder().decode(bytes);
}

function extractIssClaim(jwt: string): { value: string; indexMod4: number } {
  const payload = jwt.split('.')[1] ?? '';
  for (let start = 0; start < payload.length; start += 1) {
    if (start % 4 === 3) continue;
    for (let end = start + 8; end <= payload.length; end += 1) {
      const last = (start + (end - start) - 1) % 4;
      if (last === 0) continue;
      try {
        const decoded = decodePackedClaim(payload.slice(start, end), start);
        if (!decoded.startsWith('"iss":') || (!decoded.endsWith(',') && !decoded.endsWith('}'))) continue;
        const parsed = JSON.parse(`{${decoded.slice(0, -1)}}`) as { iss?: string };
        if (typeof parsed.iss === 'string' && Object.keys(parsed).length === 1) {
          return { value: payload.slice(start, end), indexMod4: start % 4 };
        }
      } catch {
        // not the issuer window
      }
    }
  }
  throw new Error('OAuth token is missing the issuer claim.');
}

const SALT_SERVICE_UNREACHABLE =
  "Couldn't reach the MySocial sign-in service. Try again in a moment.";
const SALT_RETRY_DELAYS_MS = [600, 1_500, 3_000];

/**
 * `fetch` to the salt service, retrying network-level failures (a dropped connection or a
 * restarting instance). The browser reports those, and a CORS rejection, as the same `TypeError`,
 * so a persistent CORS misconfiguration still ends in the "couldn't reach" error after the retries.
 * HTTP error statuses are returned, not retried.
 */
async function saltServiceFetch(input: string, init?: RequestInit): Promise<Response> {
  for (let attempt = 0; ; attempt += 1) {
    try {
      return await fetch(input, init);
    } catch (error) {
      if (!(error instanceof TypeError)) throw error;
      const delay = SALT_RETRY_DELAYS_MS[attempt];
      if (delay == null) throw new Error(SALT_SERVICE_UNREACHABLE);
      console.warn(`[zkLogin] salt service unreachable, retrying in ${delay}ms:`, error);
      await new Promise((resolve) => setTimeout(resolve, delay));
    }
  }
}

async function saltFor(accessToken: string, iss: string, aud: string): Promise<string> {
  const headers = { Authorization: `Bearer ${accessToken}`, 'Content-Type': 'application/json' };
  const endpoint = `${saltApi()}/zklogin-salt`;
  const existing = await saltServiceFetch(endpoint, { headers });
  if (existing.ok) {
    const body = (await existing.json()) as { salt?: string };
    if (body.salt) return body.salt;
  }
  const salt = BigInt(
    `0x${Array.from(crypto.getRandomValues(new Uint8Array(16)), (byte) => byte.toString(16).padStart(2, '0')).join('')}`,
  ).toString();
  const saved = await saltServiceFetch(endpoint, {
    method: 'PUT',
    headers,
    body: JSON.stringify({ salt, iss, aud }),
  });
  if (saved.status === 409) {
    const again = await saltServiceFetch(endpoint, { headers });
    const body = (await again.json()) as { salt?: string };
    if (!body.salt) throw new Error('Could not store the zkLogin salt.');
    return body.salt;
  }
  if (!saved.ok) throw new Error('Could not store the zkLogin salt.');
  return salt;
}

/**
 * The account's stored zkLogin salt, read from the same service the sign-in wrote it to. Unlike
 * the public salt endpoint, this one is reachable on every network the app signs in on.
 */
export async function fetchZkLoginSalt(accessToken: string): Promise<string> {
  const response = await saltServiceFetch(`${saltApi()}/zklogin-salt`, {
    headers: { Authorization: `Bearer ${accessToken}`, Accept: 'application/json' },
  });
  if (!response.ok) throw new Error(`Could not read your zkLogin salt (${response.status}). Sign in again.`);
  const body = (await response.json()) as { salt?: string };
  if (!body.salt) throw new Error('Could not read your zkLogin salt. Sign in again.');
  return body.salt;
}

async function restorePending(): Promise<Pending | null> {
  if (pending) return pending;
  if (typeof window === 'undefined') return null;
  const raw = sessionStorage.getItem(PENDING_KEY);
  if (!raw) return null;
  const stripped = stripLegacyPendingSecret(raw);
  if (stripped.secret) {
    sessionStorage.setItem(PENDING_KEY, stripped.pending);
    const existing = await loadZkLoginSigner().catch(() => null);
    if (!existing?.secret) await saveZkLoginSigner(stripped.secret, null);
  }
  const saved = JSON.parse(stripped.pending) as {
    randomness: string;
    maxEpoch: number;
    nonce: string;
    clock?: ChainClock;
  };
  const stored = await loadZkLoginSigner().catch(() => null);
  if (!stored?.secret) return null;
  pending = {
    ephemeral: Ed25519Keypair.fromSecretKey(stored.secret),
    randomness: saved.randomness,
    maxEpoch: saved.maxEpoch,
    nonce: saved.nonce,
    clock: saved.clock && Number.isFinite(saved.clock.epoch) ? saved.clock : undefined,
  };
  return pending;
}

async function beginZkLogin(): Promise<{ nonce: string; state: string }> {
  proofGaveUp = false;
  lastSignInFailure = null;
  setProofRecovered(false);
  await adoptLegacySessionCopy();
  const stored = await loadZkLoginSigner().catch(() => null);
  let ephemeral: Ed25519Keypair;
  if (!shouldMintMessagingKey(Boolean(stored?.secret))) {
    ephemeral = Ed25519Keypair.fromSecretKey(stored!.secret);
  } else {
    ephemeral = new Ed25519Keypair();
    await saveZkLoginSigner(ephemeral.getSecretKey(), null);
  }
  const randomness = generateRandomness();
  const clock = await chainClock();
  const maxEpoch = clock.epoch + horizonEpochs(clock.epochDurationMs, clock.maxEpochDelta);
  const nonce = generateNonce(ephemeral.getPublicKey(), maxEpoch, randomness);
  pending = { ephemeral, randomness, maxEpoch, nonce, clock };
  const state = crypto.randomUUID().replace(/-/g, '');
  sessionStorage.setItem(
    PENDING_KEY,
    serializePendingLogin({ randomness, maxEpoch, nonce, state, clock }),
  );
  return { nonce, state };
}

function issClaimDecodes(claim: { value: string; indexMod4: number } | undefined): boolean {
  if (!claim?.value || claim.indexMod4 > 2) return false;
  try {
    const decoded = decodePackedClaim(claim.value, claim.indexMod4);
    if (!decoded.startsWith('"iss":') || (!decoded.endsWith(',') && !decoded.endsWith('}'))) return false;
    const parsed = JSON.parse(`{${decoded.slice(0, -1)}}`) as { iss?: string };
    return typeof parsed.iss === 'string' && Object.keys(parsed).length === 1;
  } catch {
    return false;
  }
}

function proofAcceptable(proof: ZkProof): boolean {
  return (
    proof.proofVersion === PROOF_VERSION &&
    proofPointsMatchChain(proof.proofPoints) &&
    issClaimDecodes(proof.issBase64Details) &&
    proof.headerBase64.length > 0
  );
}

/** Proof is expired or corrupt. Drop the proof and keep the messaging secret. */
async function discardUnusableProof(): Promise<void> {
  current = null;
  if (typeof window !== 'undefined') {
    sessionStorage.removeItem(CURRENT_KEY);
  }
  await clearZkLoginProof();
}

function notifyZkLoginProofExpired(): void {
  if (typeof window === 'undefined') return;
  window.dispatchEvent(new CustomEvent(ZKLOGIN_PROOF_EXPIRED_EVENT));
}

async function persistCurrent(sub?: string): Promise<void> {
  if (!current) return;
  persistSessionCache();
  try {
    await saveZkLoginSigner(
      current.ephemeral.getSecretKey(),
      {
        address: current.address,
        addressSeed: current.addressSeed,
        maxEpoch: current.maxEpoch,
        proofPoints: current.proof.proofPoints,
        issBase64Details: current.proof.issBase64Details,
        headerBase64: current.proof.headerBase64,
        proofVersion: current.proof.proofVersion,
        sub,
      },
      sub,
    );
  } catch (error) {
    console.warn('[zkLogin] failed to persist the encrypted chat key:', error);
  }
}

async function activateLoadedProof(loaded: {
  secret: string;
  record: ZkLoginRestoreRecord;
}): Promise<ZkLoginRestoreStatus> {
  const clock = await chainClock().catch(() => null);
  const restoredProof: ZkProof = {
    proofPoints: loaded.record.proofPoints,
    issBase64Details: loaded.record.issBase64Details,
    headerBase64: loaded.record.headerBase64,
    proofVersion: loaded.record.proofVersion ?? PROOF_VERSION,
  };
  if (!clock) return 'clock-unavailable';
  if (zkLoginProofExpiredOnChain(clock.epoch, loaded.record.maxEpoch, clock.maxEpochDelta)) {
    await discardUnusableProof();
    return 'expired';
  }
  if (!proofAcceptable(restoredProof)) {
    await discardUnusableProof();
    return 'invalid';
  }
  current = {
    ephemeral: Ed25519Keypair.fromSecretKey(loaded.secret),
    randomness: '',
    maxEpoch: loaded.record.maxEpoch,
    nonce: '',
    clock,
    address: loaded.record.address,
    addressSeed: loaded.record.addressSeed,
    proof: restoredProof,
  };
  persistSessionCache();
  console.log(
    `[zkLogin] reused proof maxEpoch=${loaded.record.maxEpoch} currentEpoch=${clock.epoch} remaining=${Math.max(0, loaded.record.maxEpoch - clock.epoch)}`,
  );
  return 'ok';
}

async function proofStillUsable(record: ZkLoginRestoreRecord | null): Promise<boolean> {
  if (!record?.proofPoints || !record.addressSeed || record.maxEpoch == null || !record.headerBase64) return false;
  const clock = await chainClock().catch(() => null);
  if (!clock) return false;
  if (zkLoginProofExpiredOnChain(clock.epoch, record.maxEpoch, clock.maxEpochDelta)) return false;
  return proofAcceptable({
    proofPoints: record.proofPoints,
    issBase64Details: record.issBase64Details,
    headerBase64: record.headerBase64,
    proofVersion: record.proofVersion ?? PROOF_VERSION,
  });
}

export async function restoreZkLoginSignerStatus(): Promise<ZkLoginRestoreStatus> {
  if (current) {
    const clock = await chainClock().catch(() => null);
    if (!clock) return 'clock-unavailable';
    if (zkLoginProofExpiredOnChain(clock.epoch, current.maxEpoch, clock.maxEpochDelta)) {
      await discardUnusableProof();
      return 'expired';
    }
    if (!proofAcceptable(current.proof)) {
      await discardUnusableProof();
      return 'invalid';
    }
    return 'ok';
  }
  await adoptLegacySessionCopy();
  const loaded = await loadZkLoginSigner().catch(() => null);
  if (!loaded?.secret) return 'missing';
  if (!loaded.record) return 'expired';
  return activateLoadedProof({ secret: loaded.secret, record: loaded.record });
}

export async function restoreZkLoginSigner(): Promise<boolean> {
  return (await restoreZkLoginSignerStatus()) === 'ok';
}

async function completeZkLogin(input: { jwt: string; accessToken: string }): Promise<string> {
  requireOidcIdToken(input.jwt);
  const active = await restorePending();
  if (!active) throw new Error('zkLogin nonce expired. Sign in again.');
  if (jwtClaims(input.jwt).nonce !== active.nonce) {
    throw new Error('OAuth token nonce does not match zkLogin.');
  }
  const decoded = decodeJwt(input.jwt);
  if (!decoded.sub || !decoded.iss || !decoded.aud) {
    throw new Error('OAuth token is missing zkLogin claims.');
  }
  const loaded = await loadZkLoginSigner().catch(() => null);
  if (
    loaded?.secret &&
    Ed25519Keypair.fromSecretKey(loaded.secret).toMySoAddress() !== active.ephemeral.toMySoAddress()
  ) {
    throw new Error('Sign in again to refresh zkLogin.');
  }
  const salt = await saltFor(input.accessToken, decoded.iss, decoded.aud);
  const addressSeed = genAddressSeed(salt, 'sub', decoded.sub, decoded.aud).toString();
  const address = jwtToAddress(input.jwt, salt, false);
  const action = loginIdentityAction(
    loaded?.secret
      ? {
          secret: loaded.secret,
          sub: loaded.sub ?? loaded.record?.sub,
          zkAddress: loaded.record?.address,
          proofUsable: await proofStillUsable(loaded.record),
        }
      : null,
    decoded.sub,
    address,
  );
  if (action === 'account-switch') throw new ZkLoginAccountSwitchError();
  if (action === 'reuse-proof' && loaded?.record) {
    const status = await activateLoadedProof({ secret: loaded.secret, record: loaded.record });
    if (status === 'ok') {
      setProofRecovered(true);
      pending = null;
      sessionStorage.removeItem(PENDING_KEY);
      await persistCurrent(decoded.sub);
      return loaded.record.address;
    }
  }
  const proveUrl = PROVER_URL.endsWith('/prove') ? PROVER_URL : `${PROVER_URL.replace(/\/$/, '')}/prove`;
  const prove = await fetch(proveUrl, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      jwt: input.jwt,
      extendedEphemeralPublicKey: getExtendedEphemeralPublicKey(active.ephemeral.getPublicKey()),
      maxEpoch: active.maxEpoch,
      jwtRandomness: active.randomness,
      salt,
      addressSeed,
      issBase64Details: extractIssClaim(input.jwt),
      headerBase64: input.jwt.split('.')[0],
      keyClaimName: 'sub',
      network: zkLoginProverNetwork(getCurrentNetwork()),
    }),
    signal: AbortSignal.timeout(90_000),
  });
  if (!prove.ok) {
    const raw = await prove.text();
    let message = 'zkLogin prover could not build a proof.';
    try {
      const body = JSON.parse(raw) as { error?: string; message?: string };
      message = body.error || body.message || message;
    } catch {
      if (raw.trim()) message = raw.trim().slice(0, 240);
    }
    throw new Error(message);
  }
  const proved = (await prove.json()) as {
    proofPoints?: {
      a?: ProofLimb;
      b?: ProofPairs;
      c?: ProofLimb;
    };
    headerBase64?: string;
  };
  const points = proved.proofPoints;
  if (!points?.a || !points.b || !points.c) {
    throw new Error('zkLogin prover returned an incomplete proof.');
  }
  const proofPoints = {
    a: decimalTriple(points.a),
    b: decimalPairs(points.b),
    c: decimalTriple(points.c),
  };
  if (!proofPointsMatchChain(proofPoints)) {
    throw new Error('zkLogin prover returned proof points the chain will not accept.');
  }
  const iss = extractIssClaim(input.jwt);
  current = {
    ...active,
    address,
    addressSeed,
    proof: {
      proofPoints: { a: proofPoints.a, b: proofPoints.b, c: proofPoints.c },
      issBase64Details: iss,
      headerBase64: proved.headerBase64 || input.jwt.split('.')[0] || '',
      proofVersion: PROOF_VERSION,
    },
  };
  pending = null;
  sessionStorage.removeItem(PENDING_KEY);
  await persistCurrent(decoded.sub);
  return address;
}

type ProofElement = string | { element?: string };
type ProofLimb = ProofElement[] | { e0?: ProofElement; e1?: ProofElement; e2?: ProofElement };
type ProofPairs = ProofElement[][] | Record<string, ProofElement>;

function elementToDecimal(element: ProofElement | undefined): string {
  const value = typeof element === 'string' ? element : element?.element ?? '';
  if (/^[0-9]+$/.test(value)) return value;
  const bytes = Uint8Array.from(atob(value), (char) => char.charCodeAt(0));
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
  return BigInt(`0x${hex || '0'}`).toString();
}

function decimalTriple(value: ProofLimb): string[] {
  if (Array.isArray(value)) return value.map((item) => elementToDecimal(item));
  return ['e0', 'e1', 'e2'].map((key) => elementToDecimal(value[key as 'e0' | 'e1' | 'e2']));
}

function decimalPairs(value: ProofPairs): string[][] {
  if (Array.isArray(value)) return value.map((pair) => pair.map((item) => elementToDecimal(item)));
  return [
    ['e01', 'e00'],
    ['e11', 'e10'],
    ['e20', 'e21'],
  ].map((pair) => pair.map((key) => elementToDecimal(value[key])));
}

function proofPointsMatchChain(points: { a: string[]; b: string[][]; c: string[] }): boolean {
  const decimal = (value: string) => /^[0-9]+$/.test(value);
  return (
    points.a.length === 3 &&
    points.c.length === 3 &&
    points.a.every(decimal) &&
    points.c.every(decimal) &&
    points.a[2] === '1' &&
    points.c[2] === '1' &&
    points.b.length === 3 &&
    points.b.every((pair) => pair.length === 2 && pair.every(decimal)) &&
    points.b[2]?.[0] === '1' &&
    points.b[2]?.[1] === '0'
  );
}

function storeSession(message: AuthResult, accessToken: string, address?: string) {
  const user = { ...(message.user ?? {}) };
  if (address) user.address = address;
  setAuthSessionRaw(
    JSON.stringify({
      access_token: accessToken,
      session_access_token: message.session_access_token ?? accessToken,
      refresh_token: message.refresh_token,
      id_token: message.id_token,
      sub: user.sub,
      user,
      expires_at: message.expires_in != null ? Date.now() + message.expires_in * 1000 : Date.now() + 36e5,
    }),
  );
  window.dispatchEvent(new CustomEvent('mysocial-auth-session-changed'));
}

async function bindZkLoginAddress(address: string, accessToken: string): Promise<void> {
  const response = await saltServiceFetch(`${saltApi()}/zklogin-address`, {
    method: 'POST',
    headers: {
      Authorization: `Bearer ${accessToken}`,
      'Content-Type': 'application/json',
    },
    body: JSON.stringify({ address }),
  });
  if (!response.ok) throw new Error('Could not bind the zkLogin address.');
}

/** Store the OAuth session, prove, bind the zk address, then rotate the session JWT. */
async function finishZkLogin(message: AuthResult, accessToken: string): Promise<{ address: string; keypair: Ed25519Keypair }> {
  if (finishFlight) return finishFlight;
  finishFlight = runFinishZkLogin(message, accessToken).finally(() => {
    finishFlight = null;
  });
  return finishFlight;
}

async function runFinishZkLogin(message: AuthResult, accessToken: string): Promise<{ address: string; keypair: Ed25519Keypair }> {
  markProofInFlight();
  storeSession(message, accessToken);
  try {
    const address = await completeZkLogin({ jwt: message.id_token!, accessToken });
    await bindZkLoginAddress(address, accessToken);
    storeSession(message, accessToken, address);
    clearProofInFlight();
    const refreshed = await refreshAuthSessionNow();
    if (refreshed.status === 'revoked') {
      throw new Error('Sign in again to refresh zkLogin.');
    }
    if (refreshed.status === 'refreshed') {
      storeSession(
        {
          ...message,
          session_access_token: refreshed.accessToken,
          refresh_token: refreshed.refreshToken,
          expires_in: refreshed.expiresIn,
        },
        refreshed.accessToken,
        address,
      );
    }
    const keypair = zkLoginEphemeralKeypair();
    if (!keypair) throw new Error('zkLogin signing key is missing.');
    return { address, keypair };
  } catch (err) {
    proofGaveUp = true;
    lastSignInFailure = err instanceof Error && err.message ? err.message : 'Sign in failed.';
    throw err;
  } finally {
    clearProofInFlight();
    window.dispatchEvent(new CustomEvent('mysocial-auth-session-changed'));
  }
}

/** Continue a proof that was still running when the page reloaded. */
export async function resumePendingZkLogin(): Promise<{ address: string; keypair: Ed25519Keypair } | null> {
  if (proofInFlight || finishFlight) return finishFlight;
  if (!zkLoginPending()) return null;
  const raw = getAuthSessionRaw();
  if (!raw) return null;
  const session = JSON.parse(raw) as AuthResult & { access_token?: string };
  const accessToken = session.session_access_token || session.access_token;
  if (!session.id_token || !accessToken) return null;
  if (session.user?.address && zkLoginEphemeralKeypair()) return null;
  try {
    return await finishZkLogin(session, accessToken);
  } catch (err) {
    if (err instanceof ZkLoginAccountSwitchError) await clearPersistedZkLoginSigner();
    throw err;
  }
}

/**
 * Same zkLogin popup the MySocial web app uses:
 * chain nonce, OAuth from the hosted picker, then a proof from the prover.
 */
export async function signInWithZkLogin(
  provider: 'google' | 'apple' | 'none' = 'none',
  options?: { onAuthWindowClosed?: () => void },
): Promise<{ address: string; keypair: Ed25519Keypair | null }> {
  try {
    return await runZkLoginPopup(provider, options);
  } catch (err) {
    if (!(err instanceof ZkLoginAccountSwitchError)) throw err;
    await clearPersistedZkLoginSigner();
    return runZkLoginPopup(provider, options);
  }
}

async function runZkLoginPopup(
  provider: 'google' | 'apple' | 'none' = 'none',
  options?: { onAuthWindowClosed?: () => void },
): Promise<{ address: string; keypair: Ed25519Keypair | null }> {
  const { nonce, state } = await beginZkLogin();
  const { clientId, authOrigin, redirectUri } = authConfig();
  const params = new URLSearchParams({
    client_id: clientId,
    redirect_uri: redirectUri,
    state,
    nonce,
    return_origin: window.location.origin,
    mode: 'popup',
    provider,
    code_challenge_method: 'S256',
  });
  const popup = window.open(
    `${authOrigin.replace(/\/$/, '')}/login?${params.toString()}`,
    '_blank',
    'width=420,height=720',
  );
  if (!popup) throw new Error('The sign-in window was blocked.');
  const channel = typeof BroadcastChannel !== 'undefined' ? new BroadcastChannel(BROADCAST_CHANNEL_NAME) : null;
  const message = await new Promise<AuthResult>((resolve, reject) => {
    const finish = (data: AuthResult) => {
      window.clearTimeout(timer);
      window.removeEventListener('message', onMessage);
      channel?.removeEventListener('message', onBroadcast);
      channel?.close();
      resolve(data);
    };
    const timer = window.setTimeout(() => {
      window.removeEventListener('message', onMessage);
      channel?.close();
      reject(new Error('Sign-in timed out.'));
    }, 180_000);
    const onMessage = (event: MessageEvent) => {
      if (event.origin !== new URL(authOrigin).origin) return;
      const data = event.data as AuthResult;
      if (!data || (data.type !== 'MYSOCIAL_AUTH_RESULT' && data.type !== 'MYSOCIAL_AUTH_ERROR')) return;
      finish(data);
    };
    const onBroadcast = (event: MessageEvent) => {
      const data = event.data as AuthResult;
      if (!data || data.nonce !== nonce || data.state !== state) return;
      if (data.type !== 'MYSOCIAL_AUTH_RESULT' && data.type !== 'MYSOCIAL_AUTH_ERROR') return;
      finish(data);
    };
    window.addEventListener('message', onMessage);
    channel?.addEventListener('message', onBroadcast);
  });
  try {
    popup.close();
  } catch {
    // opener policy can block close
  }
  if (message.type === 'MYSOCIAL_AUTH_ERROR') throw new Error(message.error || 'Sign-in failed.');
  if (message.nonce !== nonce || message.state !== state) throw new Error('Sign-in nonce did not match.');
  if (!message.id_token && message.mnemonic) {
    const accessToken = message.session_access_token ?? message.access_token;
    if (!accessToken) throw new Error('Sign-in did not return a session.');
    options?.onAuthWindowClosed?.();
    await clearPersistedZkLoginSigner();
    const address = await adoptChatPhraseSignIn({
      mnemonic: message.mnemonic,
      accessToken,
      refreshToken: message.refresh_token,
      expiresIn: message.expires_in,
    });
    return { address, keypair: null };
  }
  const token = oauthTokenFromAuthResult(message);
  if (!token) throw new Error('Sign-in did not return an OAuth token.');
  options?.onAuthWindowClosed?.();
  return finishZkLogin(message, token.accessToken);
}

/** Mobile sign-in. The zkLogin nonce is in the OAuth request so the callback can prove. */
export async function startZkLoginRedirect(
  provider: 'google' | 'apple' | 'none' = 'none',
): Promise<void> {
  const { nonce, state } = await beginZkLogin();
  const { clientId, authOrigin, redirectUri } = authConfig();
  const params = new URLSearchParams({
    client_id: clientId,
    redirect_uri: redirectUri,
    state,
    nonce,
    return_origin: window.location.origin,
    mode: 'redirect',
    provider,
    code_challenge_method: 'S256',
  });
  window.location.href = `${authOrigin.replace(/\/$/, '')}/login?${params.toString()}`;
}

/** True when this callback belongs to a zkLogin redirect started in this tab. */
export function zkLoginRedirectPending(): boolean {
  const raw = sessionStorage.getItem(PENDING_KEY);
  if (!raw) return false;
  try {
    const saved = JSON.parse(raw) as { state?: string };
    const state = new URLSearchParams(window.location.search).get('state');
    return Boolean(saved.state && state && saved.state === state);
  } catch {
    return false;
  }
}

/** Finish zkLogin from the redirect hash, then leave the OAuth session stored. */
export async function completeZkLoginRedirect(): Promise<boolean> {
  if (!zkLoginRedirectPending()) return false;
  const raw = sessionStorage.getItem(PENDING_KEY);
  if (!raw) return false;
  const saved = JSON.parse(raw) as { state?: string; nonce?: string };
  const params = new URLSearchParams(window.location.search);
  const hash = new URLSearchParams((window.location.hash || '').slice(1));
  const idToken = hash.get('id_token') ?? params.get('id_token');
  const accessToken =
    hash.get('session_access_token') ?? hash.get('access_token') ?? params.get('session_access_token');
  if (!idToken || !accessToken) return false;
  if (params.get('nonce') !== saved.nonce) throw new Error('Sign-in nonce did not match.');
  const expiresIn = hash.get('expires_in') ?? params.get('expires_in');
  try {
    await finishZkLogin(
      {
        id_token: idToken,
        session_access_token: hash.get('session_access_token') ?? undefined,
        access_token: accessToken,
        refresh_token: hash.get('refresh_token') ?? params.get('refresh_token') ?? undefined,
        expires_in: expiresIn ? Number(expiresIn) : undefined,
        user: {
          sub: params.get('sub') ?? hash.get('sub') ?? undefined,
          email: params.get('email') ?? hash.get('email') ?? undefined,
        },
      },
      accessToken,
    );
    sessionStorage.removeItem(ACCOUNT_SWITCH_FLAG);
  } catch (err) {
    if (err instanceof ZkLoginAccountSwitchError) {
      if (sessionStorage.getItem(ACCOUNT_SWITCH_FLAG) === '1') {
        sessionStorage.removeItem(ACCOUNT_SWITCH_FLAG);
        throw err;
      }
      sessionStorage.setItem(ACCOUNT_SWITCH_FLAG, '1');
      await clearPersistedZkLoginSigner();
      await startZkLoginRedirect('none');
      return false;
    }
    console.warn('[zkLogin] proof did not finish; keeping the OAuth session', err);
  }
  return true;
}

export function sessionLooksLikeZkLogin(): boolean {
  const raw = getAuthSessionRaw();
  if (!raw) return false;
  try {
    const session = JSON.parse(raw) as { id_token?: string };
    return Boolean(session.id_token);
  } catch {
    return false;
  }
}
