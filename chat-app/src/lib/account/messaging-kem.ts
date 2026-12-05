import { hkdf } from '@noble/hashes/hkdf.js';
import { sha256 } from '@noble/hashes/sha2.js';
import { ml_kem768 } from '@noble/post-quantum/ml-kem.js';

/**
 * The account's ML-KEM-768 messaging key, derived from the recovery phrase so every device and
 * every recovery gets the same key. Web (mysocial-frontend `lib/account/messaging-kem.ts`), this
 * app and iOS must produce identical bytes (vector in messaging-kem.test.ts).
 *
 * - IKM: the phrase member's 32-byte Ed25519 signing seed (`m/44'/6976'/0'/0'/0'`), the same
 *   input as the private-balance key.
 * - HKDF-SHA256, salt = 32 zero bytes, info = UTF-8 `mysocial/messaging-mlkem768/v1`, 64 bytes.
 * - Those 64 bytes are the FIPS 203 `d || z` seed for ML-KEM-768 key generation.
 */
export const MESSAGING_KEM_INFO = 'mysocial/messaging-mlkem768/v1';

export interface MessagingKemKey {
  publicKey: Uint8Array;
  secretKey: Uint8Array;
}

export function deriveMessagingKemKey(phraseSeed: Uint8Array): MessagingKemKey {
  if (phraseSeed.length !== 32) throw new Error('Messaging key input must be the 32-byte phrase seed.');
  const seed = hkdf(sha256, phraseSeed, new Uint8Array(32), new TextEncoder().encode(MESSAGING_KEM_INFO), 64);
  const { publicKey, secretKey } = ml_kem768.keygen(seed);
  seed.fill(0);
  return { publicKey, secretKey };
}
