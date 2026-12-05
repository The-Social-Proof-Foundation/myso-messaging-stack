/**
 * The signed-in social account in this tab.
 *
 * Google/Apple (zkLogin) identifies the account; the recovery phrase does everything else. Once
 * the phrase is unlocked, the phrase member signs every chain transaction and relayer request,
 * wrapped as the account multisig, and the messaging ML-KEM key is derived from it. Until then
 * the app shows the unlock step: messages can't be read without the phrase.
 */

import { generateMnemonic, validateMnemonic } from '@scure/bip39';
import { wordlist } from '@scure/bip39/wordlists/english.js';
import { decodeMySoPrivateKey } from '@socialproof/myso/cryptography';
import { Ed25519Keypair } from '@socialproof/myso/keypairs/ed25519';
import { toBase64, toHex } from '@socialproof/myso/utils';

import { readMySocialAuthConfig } from '../mysocial-auth-config';
import { getAuthSessionRaw, setAuthSessionRaw } from '../mysocial-auth-storage';
import { deriveMessagingKemKey, type MessagingKemKey } from './messaging-kem';
import {
  accountMultisig,
  clearStoredAccount,
  isPhraseMember,
  PHRASE_DERIVATION_PATH,
  socialAccountPublicKey,
  verifyAccountMembers,
  writeStoredAccount,
  type StoredAccount,
} from './social-account';
import {
  clearDeviceMnemonic,
  discoverVaultPasskey,
  enrollDeviceMnemonic,
  enrollVaultPasskey,
  evaluatePasskeyPrf,
  MNEMONIC_RECOVERY_INFO,
  openVault,
  readDeviceMnemonic,
  recoveryIkmForMnemonic,
  sealMnemonicVault,
  sha256Hex,
  unwrapWek,
  vaultFromServer,
  vaultPossessionMessage,
  withPasskeyWrap,
  WEK_INFO,
  type EncryptedVault,
} from './vault';

export type ChatAccountStatus = 'none' | 'locked' | 'unlocked';

export class AccountUnlockError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'AccountUnlockError';
  }
}

type AccountResponse = {
  address: string;
  kind: 'social' | 'phrase';
  members: { zkLogin?: { iss: string; addressSeed: string }; phrasePublicKey: string };
  session_access_token?: string;
};

let account: StoredAccount | null = null;
let phrase: Ed25519Keypair | null = null;
let signer: Ed25519Keypair | null = null;
let kemKey: MessagingKemKey | null = null;
const listeners = new Set<() => void>();

function notify(): void {
  listeners.forEach((listener) => listener());
}

export function subscribeChatAccount(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function chatAccountStatus(): ChatAccountStatus {
  if (!account) return 'none';
  return phrase ? 'unlocked' : 'locked';
}

/** The account address, once the account is loaded (locked or not). */
export function chatAccountAddress(): string | null {
  return account?.address ?? null;
}

/** The phrase member key, when unlocked. Signs raw bytes only where a plain Ed25519 signature is required. */
export function chatAccountPhraseKey(): Ed25519Keypair | null {
  return phrase;
}

/**
 * The account as a signer: a view of the phrase key whose address is the account and whose
 * signatures are the account multisig. Message content and relayer auth are both signed by it,
 * so the relayer checks per-message signatures against the same phrase key it authenticated.
 */
export function chatAccountSigner(): Ed25519Keypair | null {
  return signer;
}

/** The account's messaging ML-KEM-768 key (derived from the phrase), when unlocked. */
export function chatAccountKemKey(): MessagingKemKey | null {
  return kemKey;
}

export async function chatAccountTransactionSignature(bytes: Uint8Array): Promise<string> {
  if (!signer) throw new AccountUnlockError('Unlock your account to sign.');
  return (await signer.signTransaction(bytes)).signature;
}

export async function chatAccountPersonalMessageSignature(bytes: Uint8Array): Promise<string> {
  if (!signer) throw new AccountUnlockError('Unlock your account to sign.');
  return (await signer.signPersonalMessage(bytes)).signature;
}

/** The phrase key as `stored`'s multisig (see {@link chatAccountSigner}). */
export function socialAccountSigner(stored: StoredAccount, key: Ed25519Keypair): Ed25519Keypair {
  const multisig = accountMultisig(stored);
  if (!multisig) throw new Error('Only social accounts can message.');
  const address = stored.address.toLowerCase();
  const wrap = (signature: string) => multisig.combinePartialSignatures([signature]);
  const methods: Record<PropertyKey, unknown> = {
    toMySoAddress: () => address,
    getPublicKey: () => multisig,
    signPersonalMessage: async (bytes: Uint8Array) => ({
      bytes: toBase64(bytes),
      signature: wrap((await key.signPersonalMessage(bytes)).signature),
    }),
    signTransaction: async (bytes: Uint8Array) => ({
      bytes: toBase64(bytes),
      signature: wrap((await key.signTransaction(bytes)).signature),
    }),
  };
  return new Proxy(key, {
    get(target, prop, receiver) {
      if (prop in methods) return methods[prop];
      const value = Reflect.get(target, prop, receiver);
      return typeof value === 'function' ? value.bind(target) : value;
    },
  });
}

function setUnlocked(stored: StoredAccount, key: Ed25519Keypair): void {
  phrase = key;
  signer = socialAccountSigner(stored, key);
  kemKey = deriveMessagingKemKey(decodeMySoPrivateKey(key.getSecretKey()).secretKey);
  notify();
}

function saltApi(): string {
  const { config, error } = readMySocialAuthConfig();
  if (!config) throw new Error(error || 'MySocial auth is not configured.');
  return config.apiBaseUrl.replace(/\/$/, '');
}

function sessionAccessToken(): string {
  const raw = getAuthSessionRaw();
  if (raw) {
    const session = JSON.parse(raw) as { session_access_token?: string; access_token?: string };
    const token = session.session_access_token || session.access_token;
    if (token) return token;
  }
  throw new AccountUnlockError('Sign in again to load your account.');
}

function sessionSubject(accessToken: string): string {
  const payload = accessToken.split('.')[1] ?? '';
  const padded = payload.replace(/-/g, '+').replace(/_/g, '/');
  const json = JSON.parse(atob(padded.padEnd(padded.length + ((4 - (padded.length % 4)) % 4), '='))) as {
    sub?: string;
  };
  if (!json.sub) throw new Error('Session token is missing a subject.');
  return json.sub;
}

/** `iss:sub` session subject → issuer and subject, as the salt service normalizes them. */
function sessionIssuerAndSub(accessToken: string): { iss: string; sub: string } {
  const subject = sessionSubject(accessToken);
  const split = subject.lastIndexOf(':');
  if (split <= 0) throw new Error('A Google or Apple session is required.');
  const iss = subject.slice(0, split);
  return { iss: iss.startsWith('https://') ? iss : `https://${iss}`, sub: subject.slice(split + 1) };
}

function toStored(body: AccountResponse): StoredAccount {
  return {
    address: body.address.toLowerCase(),
    kind: body.kind,
    ...(body.members.zkLogin && { zkLogin: body.members.zkLogin }),
    phrasePublicKey: body.members.phrasePublicKey.toLowerCase(),
  };
}

/** Ed25519 SimpleSignature (base64) over UTF-8 `message`, as the salt service verifies. */
async function simpleSignature(key: Ed25519Keypair, message: string): Promise<string> {
  const signature = await key.sign(new TextEncoder().encode(message));
  const publicKey = key.getPublicKey().toRawBytes();
  const bytes = new Uint8Array(1 + signature.length + publicKey.length);
  bytes.set(signature, 1);
  bytes.set(publicKey, 1 + signature.length);
  return toBase64(bytes);
}

function normalizeMnemonic(input: string): string {
  return input.trim().toLowerCase().split(/\s+/).join(' ');
}

/** The rotated session token the salt service returns after account creation. */
function adoptSessionToken(token: string | undefined): void {
  const raw = getAuthSessionRaw();
  if (!token || !raw) return;
  const session = JSON.parse(raw) as Record<string, unknown>;
  setAuthSessionRaw(JSON.stringify({ ...session, session_access_token: token }));
}

async function uploadVault(accessToken: string, stored: StoredAccount, mnemonic: string, key: Ed25519Keypair): Promise<void> {
  await putVault(accessToken, await sealMnemonicVault(stored.address, mnemonic, PHRASE_DERIVATION_PATH), key);
}

async function putVault(accessToken: string, record: EncryptedVault, key: Ed25519Keypair): Promise<void> {
  const headers = { Authorization: `Bearer ${accessToken}`, 'Content-Type': 'application/json' };
  const challenge = await fetch(`${saltApi()}/wallet-vault/challenge`, { method: 'POST', headers });
  if (!challenge.ok) throw new Error('Could not start the vault upload.');
  const { nonce } = (await challenge.json()) as { nonce?: string };
  if (!nonce) throw new Error('Vault challenge was empty.');
  const signature = await simpleSignature(
    key,
    vaultPossessionMessage(sessionSubject(accessToken), record.address, await sha256Hex(record.vault), nonce),
  );
  const put = await fetch(`${saltApi()}/wallet-vault`, {
    method: 'PUT',
    headers,
    body: JSON.stringify({ ...record, nonce, signature }),
  });
  if (!put.ok) throw new Error('Could not store the encrypted account vault.');
}

/** First sign-in anywhere: make the phrase here and register the account, as the web app does. */
async function createAccount(accessToken: string, addressSeed: string): Promise<void> {
  const mnemonic = generateMnemonic(wordlist, 128);
  const key = Ed25519Keypair.deriveKeypair(mnemonic, PHRASE_DERIVATION_PATH);
  const phrasePublicKey = toHex(key.getPublicKey().toRawBytes());
  const { iss, sub } = sessionIssuerAndSub(accessToken);

  const challenge = await fetch(`${saltApi()}/account/challenge`, { method: 'POST' });
  if (!challenge.ok) throw new Error('Could not start account creation.');
  const { nonce } = (await challenge.json()) as { nonce?: string };
  if (!nonce) throw new Error('Account challenge was empty.');
  const created = await fetch(`${saltApi()}/account`, {
    method: 'POST',
    headers: { Authorization: `Bearer ${accessToken}`, 'Content-Type': 'application/json' },
    body: JSON.stringify({
      addressSeed,
      phrasePublicKey,
      signature: await simpleSignature(key, `mysocial/account/v1\n${iss}\n${sub}\n${phrasePublicKey}\n${nonce}`),
      nonce,
    }),
  });
  if (!created.ok) throw new Error('Could not create your account.');
  const body = (await created.json()) as AccountResponse;
  const stored = toStored(body);
  const expected = socialAccountPublicKey({ iss, addressSeed, phrasePublicKey }).toMySoAddress();
  if (stored.address !== expected) throw new Error('The account address does not match its keys.');

  // Keep the phrase before the vault upload: if the upload fails, the web app's repair retries it.
  await enrollDeviceMnemonic(mnemonic);
  writeStoredAccount(stored);
  account = stored;
  setUnlocked(stored, key);
  adoptSessionToken(body.session_access_token);
  await uploadVault(body.session_access_token ?? accessToken, stored, mnemonic, key);
}

/**
 * Load the session's account (creating it on a first-ever sign-in) and unlock it from this
 * browser's phrase copy when there is one. `addressSeed` is the zkLogin member's, used only to
 * create a new account.
 */
export async function prepareChatAccount(addressSeed: string): Promise<ChatAccountStatus> {
  const accessToken = sessionAccessToken();
  const response = await fetch(`${saltApi()}/account`, { headers: { Authorization: `Bearer ${accessToken}` } });
  if (response.status === 404) {
    await createAccount(accessToken, addressSeed);
    return chatAccountStatus();
  }
  if (!response.ok) throw new Error('Could not load your account.');
  const stored = toStored((await response.json()) as AccountResponse);
  if (stored.kind !== 'social' || !verifyAccountMembers(stored)) {
    throw new Error("This account's keys don't match its address.");
  }
  writeStoredAccount(stored);
  if (account?.address !== stored.address) {
    phrase = null;
    signer = null;
    kemKey = null;
  }
  account = stored;
  if (!phrase) {
    const mnemonic = await readDeviceMnemonic().catch(() => null);
    const key = mnemonic ? Ed25519Keypair.deriveKeypair(mnemonic, PHRASE_DERIVATION_PATH) : null;
    if (key && isPhraseMember(stored, key)) {
      setUnlocked(stored, key);
      return 'unlocked';
    }
  }
  notify();
  return chatAccountStatus();
}

async function loadVault(): Promise<EncryptedVault | null> {
  const response = await fetch(`${saltApi()}/wallet-vault`, {
    headers: { Authorization: `Bearer ${sessionAccessToken()}` },
  });
  if (response.status === 404) return null;
  if (!response.ok) throw new AccountUnlockError('Could not load your account vault. Try again.');
  return vaultFromServer((await response.json()) as Record<string, unknown>);
}

/** Whether the account vault has a passkey to unlock with. */
export async function chatAccountHasPasskey(): Promise<boolean> {
  const record = await loadVault().catch(() => null);
  return Boolean(record?.credentialId && record.prfWrappedWek && record.prfSalt);
}

/** Save a new passkey wrap of the vault (making the vault first when the account has none). */
async function savePasskeyToVault(
  stored: StoredAccount,
  mnemonic: string,
  key: Ed25519Keypair,
  passkey: { credentialId: string; prfOutput: Uint8Array },
): Promise<void> {
  const accessToken = sessionAccessToken();
  const existing = await loadVault();
  const record =
    existing && existing.address.toLowerCase() === stored.address
      ? existing
      : await sealMnemonicVault(stored.address, mnemonic, PHRASE_DERIVATION_PATH);
  const wek = await unwrapWek(
    record.recoveryWrappedWek,
    record.recoveryKdfSalt,
    recoveryIkmForMnemonic(mnemonic),
    MNEMONIC_RECOVERY_INFO,
  );
  try {
    if ((await openVault(record, wek)).mnemonic !== mnemonic) throw new Error('The vault holds a different phrase.');
    await putVault(accessToken, await withPasskeyWrap(record, wek, passkey.prfOutput, passkey.credentialId), key);
  } finally {
    wek.fill(0);
  }
}

/**
 * Unlock with the 12 words. Keeps a copy on this browser so the next visit unlocks itself.
 * With `savePasskey`, also creates a passkey for the account so other browsers unlock with it.
 */
export async function unlockChatAccountWithPhrase(input: string, savePasskey = false): Promise<void> {
  const stored = account;
  if (!stored) throw new AccountUnlockError('Sign in first.');
  const mnemonic = normalizeMnemonic(input);
  if (!validateMnemonic(mnemonic, wordlist)) {
    throw new AccountUnlockError("This isn't a valid recovery phrase. Check the words and their order.");
  }
  const key = Ed25519Keypair.deriveKeypair(mnemonic, PHRASE_DERIVATION_PATH);
  if (!isPhraseMember(stored, key)) throw new AccountUnlockError("This phrase doesn't match your account.");
  if (savePasskey) {
    const passkey = await enrollVaultPasskey(stored.address);
    if (passkey) {
      await savePasskeyToVault(stored, mnemonic, key, passkey).catch((err) => {
        console.warn('[account] passkey save failed', err);
      });
      passkey.prfOutput.fill(0);
    }
  }
  await enrollDeviceMnemonic(mnemonic);
  setUnlocked(stored, key);
}

const PHRASE_BACKED_UP_KEY = 'mysocial_phrase_backed_up';

export type ChatAccountBackup = { address: string; mnemonic: string; hasPasskey: boolean; phraseBackedUp: boolean };

function backedUpAddresses(): string[] {
  try {
    const parsed = JSON.parse(localStorage.getItem(PHRASE_BACKED_UP_KEY) ?? '[]') as unknown;
    return Array.isArray(parsed) ? parsed.filter((value): value is string => typeof value === 'string') : [];
  } catch {
    return [];
  }
}

export function markChatPhraseBackedUp(address: string): void {
  const next = new Set(backedUpAddresses());
  next.add(address.toLowerCase());
  localStorage.setItem(PHRASE_BACKED_UP_KEY, JSON.stringify([...next]));
}

export async function chatAccountBackup(): Promise<ChatAccountBackup | null> {
  const stored = account;
  if (!stored || stored.kind !== 'social' || !phrase) return null;
  const mnemonic = await readDeviceMnemonic().catch(() => null);
  if (!mnemonic) return null;
  const record = await loadVault().catch(() => null);
  if (!record) return null;
  return {
    address: stored.address,
    mnemonic,
    hasPasskey: Boolean(record.credentialId && record.prfWrappedWek && record.prfSalt),
    phraseBackedUp: backedUpAddresses().includes(stored.address.toLowerCase()),
  };
}

export async function saveChatAccountPasskey(mnemonic: string): Promise<void> {
  const stored = account;
  const key = phrase;
  if (!stored || !key) throw new AccountUnlockError('Unlock your account first.');
  const passkey = await enrollVaultPasskey(stored.address);
  if (!passkey) throw new AccountUnlockError('The passkey was not saved.');
  try {
    await savePasskeyToVault(stored, normalizeMnemonic(mnemonic), key, passkey);
  } finally {
    passkey.prfOutput.fill(0);
  }
}

/** Unlock with the account passkey: PRF → vault key → phrase. */
export async function unlockChatAccountWithPasskey(): Promise<void> {
  const record = await loadVault();
  if (!record?.credentialId || !record.prfWrappedWek || !record.prfSalt) {
    throw new AccountUnlockError('No passkey is saved for this account yet. Unlock with your recovery phrase.');
  }
  const prf = await evaluatePasskeyPrf(record.credentialId);
  if (!prf) throw new AccountUnlockError('No mysocial.network passkey is available in this browser.');
  const wek = await unwrapWek(record.prfWrappedWek, record.prfSalt, prf, WEK_INFO);
  prf.fill(0);
  const plain = await openVault(record, wek);
  wek.fill(0);
  await unlockChatAccountWithPhrase(plain.mnemonic);
}

const PHRASE_SESSION_KEY = 'chat_phrase_session';

export function isChatPhraseSession(): boolean {
  try {
    return localStorage.getItem(PHRASE_SESSION_KEY) === '1';
  } catch {
    return false;
  }
}

async function passkeyVault(credentialId: string): Promise<EncryptedVault> {
  const response = await fetch(`${saltApi()}/wallet-vault/passkey?credentialId=${encodeURIComponent(credentialId)}`);
  if (response.status === 404) throw new AccountUnlockError('This passkey isn’t linked to an account.');
  if (!response.ok) throw new AccountUnlockError('Could not load your account. Try again.');
  const body = (await response.json()) as Record<string, unknown>;
  const str = (key: string) => (typeof body[key] === 'string' ? (body[key] as string) : null);
  const address = str('address');
  const vault = str('vault');
  const prfSalt = str('prfSalt');
  const prfWrappedWek = str('prfWrappedWek');
  if (!address || !vault || !prfSalt || !prfWrappedWek || typeof body.version !== 'number') {
    throw new AccountUnlockError('This passkey isn’t linked to an account.');
  }
  return {
    version: body.version,
    address,
    credentialId: str('credentialId') ?? credentialId,
    prfSalt,
    prfWrappedWek,
    passkeyRpId: null,
    recoveryWrappedWek: '',
    recoveryKdfSalt: '',
    vault,
  };
}

type AccountSessionResponse = AccountResponse & {
  session_access_token: string;
  refresh_token?: string;
  expires_in: number;
};

async function phraseLookupSession(key: Ed25519Keypair): Promise<AccountSessionResponse> {
  const { config, error } = readMySocialAuthConfig();
  if (!config) throw new Error(error || 'MySocial auth is not configured.');
  const phrasePublicKey = toHex(key.getPublicKey().toRawBytes());
  const challenge = await fetch(`${saltApi()}/account/challenge`, { method: 'POST' });
  if (!challenge.ok) throw new AccountUnlockError('Could not start sign-in. Try again.');
  const { nonce } = (await challenge.json()) as { nonce?: string };
  if (!nonce) throw new AccountUnlockError('Sign-in challenge was empty.');
  const response = await fetch(`${saltApi()}/account/lookup`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      phrasePublicKey,
      signature: await simpleSignature(key, `mysocial/account-lookup/v1\n${phrasePublicKey}\n${nonce}`),
      nonce,
      clientId: config.clientId,
    }),
  });
  if (response.status === 404) throw new AccountUnlockError('This passkey isn’t linked to an account.');
  if (!response.ok) throw new AccountUnlockError('Could not sign in. Try again.');
  return (await response.json()) as AccountSessionResponse;
}

export async function signInChatAccountWithPasskey(): Promise<void> {
  const passkey = await discoverVaultPasskey();
  if (!passkey) throw new AccountUnlockError('Passkey sign-in was cancelled.');
  let mnemonic: string;
  try {
    const record = await passkeyVault(passkey.credentialId);
    const wek = await unwrapWek(record.prfWrappedWek ?? '', record.prfSalt ?? '', passkey.prfOutput, WEK_INFO);
    try {
      mnemonic = (await openVault(record, wek)).mnemonic;
    } finally {
      wek.fill(0);
    }
  } finally {
    passkey.prfOutput.fill(0);
  }
  const key = Ed25519Keypair.deriveKeypair(mnemonic, PHRASE_DERIVATION_PATH);
  const body = await phraseLookupSession(key);
  const stored = toStored(body);
  if (stored.kind !== 'social' || !verifyAccountMembers(stored) || !isPhraseMember(stored, key)) {
    throw new AccountUnlockError("This passkey's account doesn't match its keys.");
  }
  await enrollDeviceMnemonic(mnemonic);
  writeStoredAccount(stored);
  account = stored;
  localStorage.setItem(PHRASE_SESSION_KEY, '1');
  setAuthSessionRaw(
    JSON.stringify({
      access_token: body.session_access_token,
      session_access_token: body.session_access_token,
      refresh_token: body.refresh_token,
      sub: sessionSubject(body.session_access_token),
      user: { address: stored.address, sub: sessionSubject(body.session_access_token) },
      expires_at: Date.now() + body.expires_in * 1000,
    }),
  );
  setUnlocked(stored, key);
  window.dispatchEvent(new CustomEvent('mysocial-auth-session-changed'));
}

export async function resumeChatPhraseSession(): Promise<ChatAccountStatus> {
  const accessToken = sessionAccessToken();
  const response = await fetch(`${saltApi()}/account`, { headers: { Authorization: `Bearer ${accessToken}` } });
  if (!response.ok) throw new Error('Could not load your account.');
  const stored = toStored((await response.json()) as AccountResponse);
  if (stored.kind !== 'social' || !verifyAccountMembers(stored)) {
    throw new Error("This account's keys don't match its address.");
  }
  writeStoredAccount(stored);
  if (account?.address !== stored.address) {
    phrase = null;
    signer = null;
    kemKey = null;
  }
  account = stored;
  if (!phrase) {
    const mnemonic = await readDeviceMnemonic().catch(() => null);
    const key = mnemonic ? Ed25519Keypair.deriveKeypair(mnemonic, PHRASE_DERIVATION_PATH) : null;
    if (key && isPhraseMember(stored, key)) {
      setUnlocked(stored, key);
      return 'unlocked';
    }
  }
  notify();
  return chatAccountStatus();
}

/** Sign-out: forget the account and this browser's phrase copy. The server vault stays. */
export async function clearChatAccount(): Promise<void> {
  localStorage.removeItem(PHRASE_SESSION_KEY);
  account = null;
  phrase = null;
  signer = null;
  kemKey = null;
  clearStoredAccount();
  notify();
  await clearDeviceMnemonic().catch(() => undefined);
}
