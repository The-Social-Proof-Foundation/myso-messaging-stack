import {
  ChainKemKeyRegistry,
  generateKemKeypair,
  MLKEM768_PUBLIC_KEY_LENGTH,
  MLKEM768_SECRET_KEY_LENGTH,
} from '@socialproof/myso-messaging-stack';
import type { Signer } from '@socialproof/myso/cryptography';
import { Ed25519Keypair } from '@socialproof/myso/keypairs/ed25519';
import type { Transaction } from '@socialproof/myso/transactions';
import { fromHex, toHex } from '@socialproof/myso/utils';

import type { MessagingClient } from './messaging-client-factory';
import { relayerAuthSigner } from './relayer-identity';
import { signAndExecuteTransactionAndWait } from './sign-and-wait';
import { zkLoginChainAddress, zkLoginChainSignature, zkLoginEphemeralKeypair } from './zklogin-signin';

export interface StoredKemKey {
  secretKey: Uint8Array;
  publicKey: Uint8Array;
}

function storageKey(wallet: string): string {
  return `myso-mlkem768:${wallet.toLowerCase()}`;
}

/** Load the wallet's ML-KEM-768 secret, or create and store one. */
export function loadOrCreateKemKey(wallet: string): StoredKemKey {
  const key = storageKey(wallet);
  try {
    const existing = localStorage.getItem(key);
    if (existing) {
      const parsed = JSON.parse(existing) as { secretKey?: string; publicKey?: string };
      const secretKey = fromHex(parsed.secretKey ?? '');
      const publicKey = fromHex(parsed.publicKey ?? '');
      if (
        secretKey.length === MLKEM768_SECRET_KEY_LENGTH &&
        publicKey.length === MLKEM768_PUBLIC_KEY_LENGTH
      ) {
        return { secretKey, publicKey };
      }
    }
  } catch {
    // A corrupt record is replaced below.
  }
  const fresh = generateKemKeypair();
  localStorage.setItem(
    key,
    JSON.stringify({ secretKey: toHex(fresh.secretKey), publicKey: toHex(fresh.publicKey) }),
  );
  return fresh;
}

function signingKey(signer: Signer): Ed25519Keypair {
  const ephemeral = zkLoginEphemeralKeypair();
  if (ephemeral) return ephemeral;
  if (signer instanceof Ed25519Keypair) return signer;
  throw new Error('Sign in again so this device can publish its messaging key.');
}

async function sessionSignature(signer: Signer, publicKey: Uint8Array): Promise<Uint8Array> {
  const signature = await signingKey(signer).sign(publicKey);
  if (signature.length !== 64) {
    throw new Error('ML-KEM public key signature must be 64 bytes.');
  }
  return signature;
}

/**
 * Publish this wallet's ML-KEM public key once. The account is the chain binding.
 * Safe to call on every client start.
 */
export async function ensureKemKeyPublished(
  client: MessagingClient,
  signer: Signer,
  key: StoredKemKey,
): Promise<void> {
  const registry = client.messaging.kemKeyRegistry();
  const wallet = relayerAuthSigner(signer).toMySoAddress();
  const existing = await registry.publicKey(wallet);
  if (existing && toHex(existing) === toHex(key.publicKey)) return;
  const signature = await sessionSignature(signer, key.publicKey);
  const tx = registry.publishTx(key.publicKey, signature);
  await submitKemPublish(client, signer, tx);
}

async function submitKemPublish(client: MessagingClient, signer: Signer, tx: Transaction): Promise<void> {
  const zkAddress = zkLoginChainAddress();
  await signAndExecuteTransactionAndWait(client, signer, tx, {
    logPrefix: 'KEM key',
    ...(zkAddress
      ? {
          senderAddress: zkAddress,
          signTransactionBytes: async (bytes: Uint8Array) => {
            const sig = await zkLoginChainSignature(bytes);
            if (!sig) throw new Error('zkLogin session expired: messaging key retried after sign-in');
            return sig;
          },
        }
      : {}),
  });
}

/** `hybridKem.publicKey` backed by the genesis kem registry. */
export function kemPublicKeyLookup(registry: ChainKemKeyRegistry): (address: string) => Promise<Uint8Array | null> {
  return (address) => registry.publicKey(address);
}
