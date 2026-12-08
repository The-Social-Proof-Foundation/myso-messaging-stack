/**
 * Social accounts: every Google/Apple account is the 1-of-2 multisig
 * {zkLogin member (index 0), phrase ML-DSA-65 member (index 1)}, weights 1, threshold 1.
 * Member order is part of the address and must match mysocial-frontend
 * `lib/account/social-account.ts`, the TS SDK, the Swift kit and the salt service.
 *
 * chat-app always signs with the phrase member: messaging keys come from the phrase, so the app
 * is unusable until it is unlocked anyway.
 */

import type { Keypair, PublicKey } from '@socialproof/myso/cryptography';
import { MLDSA65PublicKey } from '@socialproof/myso/keypairs/mldsa65';
import { MultiSigPublicKey } from '@socialproof/myso/multisig';
import { fromHex, toHex } from '@socialproof/myso/utils';
import { toZkLoginPublicIdentifier } from '@socialproof/myso/zklogin';

/** Phrase member (account key) path: ML-DSA-65. */
export const PHRASE_DERIVATION_PATH = "m/94'/6976'/0'/0'/0'";
/** Ed25519 private-keys path: the messaging ML-KEM key and message backup seed (never signs on chain). */
export const PRIVATE_KEYS_DERIVATION_PATH = "m/44'/6976'/0'/0'/0'";

export type AccountKind = 'social' | 'phrase';

/** The account the session is signed in to (public data only). */
export interface StoredAccount {
  address: string;
  kind: AccountKind;
  /** Social accounts only. */
  zkLogin?: { iss: string; addressSeed: string };
  /** Hex ML-DSA-65 key of the phrase member (1952 bytes). */
  phrasePublicKey: string;
}

const ACCOUNT_KEY = 'mysocial_account';

export function socialAccountPublicKey(input: {
  iss: string;
  addressSeed: string;
  phrasePublicKey: PublicKey | string;
}): MultiSigPublicKey {
  const phrase =
    typeof input.phrasePublicKey === 'string'
      ? new MLDSA65PublicKey(fromHex(input.phrasePublicKey))
      : input.phrasePublicKey;
  if (phrase.flag() !== 0x07) throw new Error('Social account phrase member must be an ML-DSA-65 key');
  return MultiSigPublicKey.fromPublicKeys({
    threshold: 1,
    publicKeys: [
      {
        publicKey: toZkLoginPublicIdentifier(BigInt(input.addressSeed), input.iss, { legacyAddress: false }),
        weight: 1,
      },
      { publicKey: phrase, weight: 1 },
    ],
  });
}

/** The account's multisig public key; `null` for a phrase account. */
export function accountMultisig(account: StoredAccount): MultiSigPublicKey | null {
  if (account.kind !== 'social' || !account.zkLogin) return null;
  return socialAccountPublicKey({ ...account.zkLogin, phrasePublicKey: account.phrasePublicKey });
}

/** Members must hash to the address; anything else is a corrupt or hostile account record. */
export function verifyAccountMembers(account: StoredAccount): boolean {
  try {
    if (account.kind === 'phrase') {
      return (
        new MLDSA65PublicKey(fromHex(account.phrasePublicKey)).toMySoAddress() === account.address.toLowerCase()
      );
    }
    return accountMultisig(account)?.toMySoAddress() === account.address.toLowerCase();
  } catch {
    return false;
  }
}

export function isPhraseMember(account: StoredAccount, keypair: Keypair): boolean {
  return toHex(keypair.getPublicKey().toRawBytes()) === account.phrasePublicKey.toLowerCase();
}

export function readStoredAccount(): StoredAccount | null {
  if (typeof window === 'undefined') return null;
  try {
    const raw = localStorage.getItem(ACCOUNT_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as StoredAccount;
    return parsed?.address && parsed.phrasePublicKey && verifyAccountMembers(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

export function writeStoredAccount(account: StoredAccount): void {
  if (!verifyAccountMembers(account)) throw new Error("This account's keys don't match its address.");
  localStorage.setItem(ACCOUNT_KEY, JSON.stringify({ ...account, address: account.address.toLowerCase() }));
}

export function clearStoredAccount(): void {
  if (typeof window === 'undefined') return;
  localStorage.removeItem(ACCOUNT_KEY);
}
