import { parseSerializedSignature } from '@socialproof/myso/cryptography';
import type { Keypair } from '@socialproof/myso/cryptography';
import { MLDSA65Keypair } from '@socialproof/myso/keypairs/mldsa65';
import { toHex } from '@socialproof/myso/utils';
import { verifyPersonalMessageSignature } from '@socialproof/myso/verify';
import { describe, expect, it } from 'vitest';

import { derivePhraseKeys, socialAccountSigner } from './account-session';
import { socialAccountPublicKey, type StoredAccount } from './social-account';

const ISS = 'https://accounts.google.com';
const ADDRESS_SEED = '1234567890123456789012345678901234567890';

function account(phrase: Keypair): StoredAccount {
  const phrasePublicKey = toHex(phrase.getPublicKey().toRawBytes());
  return {
    address: socialAccountPublicKey({ iss: ISS, addressSeed: ADDRESS_SEED, phrasePublicKey }).toMySoAddress(),
    kind: 'social',
    zkLogin: { iss: ISS, addressSeed: ADDRESS_SEED },
    phrasePublicKey,
  };
}

describe('socialAccountSigner', () => {
  it('signs as the account multisig with the ML-DSA-65 phrase member', async () => {
    const phrase = MLDSA65Keypair.generate();
    const stored = account(phrase);
    const signer = socialAccountSigner(stored, phrase);
    expect(signer.toMySoAddress()).toBe(stored.address);

    const message = new TextEncoder().encode('relayer auth');
    const { signature } = await signer.signPersonalMessage(message);
    expect(parseSerializedSignature(signature).signatureScheme).toBe('MultiSig');
    const verified = await verifyPersonalMessageSignature(message, signature, { address: stored.address });
    expect(verified.toMySoAddress()).toBe(stored.address);
  });

  it('derives the shared ML-DSA-65 vector and keeps the messaging seed on m/44', () => {
    const keys = derivePhraseKeys(
      'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about',
    );
    expect(keys.accountKey.toMySoAddress()).toBe('0x7611b857950ea5d6fd1033c82f87fe4b7ceaa077d6577ff9ca156ac9278fbb06');
    expect(keys.privateKeysKey.getKeyScheme()).toBe('ED25519');
  });
});
