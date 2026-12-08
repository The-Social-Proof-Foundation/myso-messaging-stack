import {
  ChainKemKeyRegistry,
  generateKemKeypair,
  MLKEM768_PUBLIC_KEY_LENGTH,
  MLKEM768_SECRET_KEY_LENGTH,
} from '@socialproof/myso-messaging-stack';
import type { Signer } from '@socialproof/myso/cryptography';
import { fromHex, toHex } from '@socialproof/myso/utils';

import { chatAccountAddress, chatAccountKemKey } from './account/account-session';
import type { MessagingClient } from './messaging-client-factory';
import { signAndExecuteTransactionAndWait } from './sign-and-wait';

export interface StoredKemKey {
  secretKey: Uint8Array;
  publicKey: Uint8Array;
}

/** Thrown when the account's on-chain key isn't the one this browser derives; it is never overwritten. */
export class KemKeyMismatchError extends Error {
  constructor() {
    super(
      'Your messaging key on chain was published by another app or an older version of this one, ' +
        "so this browser can't read chats locked to it. It was left in place.",
    );
    this.name = 'KemKeyMismatchError';
  }
}

function storageKey(wallet: string): string {
  return `myso-mlkem768:${wallet.toLowerCase()}`;
}

/**
 * The wallet's ML-KEM-768 key. A social account's key is derived from its recovery phrase, so it
 * is the same on every device. Other signers (dev signer, plain wallets) keep a random key in
 * this browser.
 */
export function loadOrCreateKemKey(wallet: string): StoredKemKey {
  const derived = chatAccountKemKey();
  if (derived && chatAccountAddress() === wallet.toLowerCase()) return derived;
  const key = storageKey(wallet);
  try {
    const existing = localStorage.getItem(key);
    if (existing) {
      const parsed = JSON.parse(existing) as { secretKey?: string; publicKey?: string };
      const secretKey = fromHex(parsed.secretKey ?? '');
      const publicKey = fromHex(parsed.publicKey ?? '');
      if (secretKey.length === MLKEM768_SECRET_KEY_LENGTH && publicKey.length === MLKEM768_PUBLIC_KEY_LENGTH) {
        return { secretKey, publicKey };
      }
    }
  } catch {
    // A corrupt record is replaced below.
  }
  const fresh = generateKemKeypair();
  localStorage.setItem(key, JSON.stringify({ secretKey: toHex(fresh.secretKey), publicKey: toHex(fresh.publicKey) }));
  return fresh;
}

/**
 * Publish this wallet's ML-KEM public key when it has none. Safe to call on every client start.
 * A different key already on chain is never replaced: other devices may depend on it.
 */
export async function ensureKemKeyPublished(client: MessagingClient, signer: Signer, key: StoredKemKey): Promise<void> {
  const registry = client.messaging.kemKeyRegistry();
  const wallet = signer.toMySoAddress().toLowerCase();
  const existing = await registry.publicKey(wallet);
  if (existing) {
    if (toHex(existing) !== toHex(key.publicKey)) throw new KemKeyMismatchError();
    return;
  }
  // The transaction sender binds the key; `kem_key::publish` no longer checks a signature, so an
  // ML-DSA-65 account (whose signatures don't fit the old 64-byte field) can publish too.
  await signAndExecuteTransactionAndWait(client, signer, registry.publishTx(key.publicKey), {
    logPrefix: 'KEM key',
  });
}

/** `hybridKem.publicKey` backed by the genesis kem registry. */
export function kemPublicKeyLookup(registry: ChainKemKeyRegistry): (address: string) => Promise<Uint8Array | null> {
  return (address) => registry.publicKey(address);
}
