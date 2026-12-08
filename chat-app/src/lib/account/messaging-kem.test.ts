import { sha256 } from '@noble/hashes/sha2.js';
import { decodeMySoPrivateKey } from '@socialproof/myso/cryptography';
import { Ed25519Keypair } from '@socialproof/myso/keypairs/ed25519';
import { toHex } from '@socialproof/myso/utils';
import { describe, expect, it } from 'vitest';

import { deriveMessagingKemKey } from './messaging-kem';
import { PRIVATE_KEYS_DERIVATION_PATH } from './social-account';

// Shared with mysocial-frontend `lib/account/messaging-kem.test.ts`; iOS must match it too.
const MNEMONIC =
  'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about';
const PHRASE_SEED = 'b654ecb0d94861cd40e9cf833d630457bcd94f0316ae8da7cf439132b48e823c';
const PUBLIC_KEY_SHA256 = '38d884ad721be2283a636dadbe34ac17589997af3192c41eb59fdfff1436451b';

describe('deriveMessagingKemKey', () => {
  it('matches the cross-platform vector', () => {
    const phrase = Ed25519Keypair.deriveKeypair(MNEMONIC, PRIVATE_KEYS_DERIVATION_PATH);
    const seed = decodeMySoPrivateKey(phrase.getSecretKey()).secretKey;
    expect(toHex(seed)).toBe(PHRASE_SEED);
    const key = deriveMessagingKemKey(seed);
    expect(key.publicKey.length).toBe(1184);
    expect(key.secretKey.length).toBe(2400);
    expect(toHex(sha256(key.publicKey))).toBe(PUBLIC_KEY_SHA256);
  });

  it('is deterministic', () => {
    const seed = new Uint8Array(32).fill(7);
    expect(toHex(deriveMessagingKemKey(seed).publicKey)).toBe(toHex(deriveMessagingKemKey(seed).publicKey));
  });
});
