// Copyright (c) The Social Proof Foundation, LLC.
// SPDX-License-Identifier: Apache-2.0

// Social account (1-of-2 multisig of {zkLogin, phrase Ed25519}) senders: relayer auth headers,
// per-message signatures, the `03` stored key, and MLS certificates.

import { Ed25519Keypair } from '@socialproof/myso/keypairs/ed25519';
import { MultiSigPublicKey, MultiSigSigner } from '@socialproof/myso/multisig';
import { fromHex, toHex } from '@socialproof/myso/utils';
import { getZkLoginSignature, toZkLoginPublicIdentifier } from '@socialproof/myso/zklogin';
import { describe, expect, it, vi } from 'vitest';

import { createCertificateVerifier } from '../../src/mls/certificates.js';
import type { MlsDeviceCertificate } from '../../src/mls/types.js';
import { multisigMemberRawSignature, verifyMultisigStoredKey } from '../../src/multisig.js';
import { signAndCreateAuthHeaders } from '../../src/relayer/auth-headers.js';
import { signMessageContent, verifyMessageSender } from '../../src/verification.js';

const ISS = 'https://accounts.google.com';
const SEED = 13322897930163218532266430409510394316985274769125667290600321564259466511711n;

function socialAccount(phrase: Ed25519Keypair) {
	return MultiSigPublicKey.fromPublicKeys({
		threshold: 1,
		publicKeys: [
			{ publicKey: toZkLoginPublicIdentifier(SEED, ISS, { legacyAddress: false }), weight: 1 },
			{ publicKey: phrase.getPublicKey(), weight: 1 },
		],
	});
}

/** The relayer's stored key for a multisig sender. */
function storedKey(index: number, signingKey: Uint8Array, account: MultiSigPublicKey): Uint8Array {
	return new Uint8Array([0x03, index, ...signingKey, ...account.toRawBytes()]);
}

const message = {
	groupId: '0x' + 'ab'.repeat(32),
	encryptedText: new Uint8Array([1, 2, 3]),
	nonce: new Uint8Array(12),
	keyVersion: 1n,
};

describe('social account sender', () => {
	const phrase = new Ed25519Keypair();
	const account = socialAccount(phrase);
	const signer = new MultiSigSigner(account, [phrase]);
	const address = account.toMySoAddress();

	it('relayer auth sends the whole multisig with the 03 marker', async () => {
		const headers = await signAndCreateAuthHeaders(signer, new TextEncoder().encode('body'));
		expect(headers['x-public-key']).toBe('03');
		expect(headers['x-signature'].startsWith('03')).toBe(true);
	});

	it('per-message signature is the phrase member raw signature and passes the 03 check', async () => {
		const signature = await signMessageContent(signer, message);
		expect(fromHex(signature)).toHaveLength(64);

		const publicKey = toHex(storedKey(1, phrase.getPublicKey().toMySoBytes(), account));
		await expect(verifyMessageSender({ ...message, senderAddress: address, signature, publicKey })).resolves.toBe(true);
		// The phrase key's own address is not the sender.
		await expect(
			verifyMessageSender({ ...message, senderAddress: phrase.toMySoAddress(), signature, publicKey }),
		).resolves.toBe(false);
		// Tampered ciphertext.
		await expect(
			verifyMessageSender({ ...message, encryptedText: new Uint8Array([9]), senderAddress: address, signature, publicKey }),
		).resolves.toBe(false);
	});

	it('rejects a stored key whose signing key is not the Ed25519 member', async () => {
		const other = new Ed25519Keypair();
		const canonical = new TextEncoder().encode('m');
		const { signature } = await other.signPersonalMessage(canonical);
		const raw = fromHex(toHex(Uint8Array.from(atob(signature), (c) => c.charCodeAt(0)).slice(1, 65)));
		await expect(
			verifyMultisigStoredKey(canonical, raw, storedKey(1, other.getPublicKey().toMySoBytes(), account), address),
		).resolves.toBe(false);
	});

	it('a zkLogin member stores its ephemeral key, trusted like a 05 sender', async () => {
		const ephemeral = new Ed25519Keypair();
		const canonical = new TextEncoder().encode('m');
		const { signature } = await ephemeral.signPersonalMessage(canonical);
		const raw = Uint8Array.from(atob(signature), (c) => c.charCodeAt(0)).slice(1, 65);
		const key = storedKey(0, ephemeral.getPublicKey().toMySoBytes(), account);
		await expect(verifyMultisigStoredKey(canonical, raw, key, address)).resolves.toBe(true);
		await expect(verifyMultisigStoredKey(canonical, raw, key, phrase.toMySoAddress())).resolves.toBe(false);
	});

	it('extracts the ephemeral signature from a zkLogin member', async () => {
		const ephemeral = new Ed25519Keypair();
		const bytes = new TextEncoder().encode('m');
		const { signature: userSignature } = await ephemeral.signPersonalMessage(bytes);
		const zk = getZkLoginSignature({
			inputs: {
				proofPoints: { a: ['1', '2', '1'], b: [['1', '2'], ['3', '4'], ['1', '0']], c: ['1', '2', '1'] },
				issBase64Details: { value: 'ImlzcyI6Imh0dHBzOi8vYWNjb3VudHMuZ29vZ2xlLmNvbSIs', indexMod4: 0 },
				headerBase64: 'eyJhbGciOiJSUzI1NiJ9',
				addressSeed: SEED.toString(),
			},
			maxEpoch: 10,
			userSignature,
		});
		const multisig = account.combinePartialSignatures([zk]);
		const raw = multisigMemberRawSignature(multisig);
		expect(toHex(raw)).toBe(toHex(Uint8Array.from(atob(userSignature), (c) => c.charCodeAt(0)).slice(1, 65)));
	});
});

describe('multisig MLS certificates', () => {
	const phrase = new Ed25519Keypair();
	const account = socialAccount(phrase);
	const signer = new MultiSigSigner(account, [phrase]);
	const wallet = account.toMySoAddress().toLowerCase();
	const canonical = (c: MlsDeviceCertificate) => `${c.wallet}:${c.device_id}:${c.mls_key}:${c.issued_at_ms}`;

	async function certificate(overrides: Partial<MlsDeviceCertificate> = {}): Promise<MlsDeviceCertificate> {
		const base = { v: 1, wallet, device_id: 'd1', mls_key: 'aa', issued_at_ms: 1, ...overrides } as MlsDeviceCertificate;
		const headers = await signAndCreateAuthHeaders(signer, new TextEncoder().encode(canonical(base)));
		return { ...base, sig: headers['x-signature'], signer_key: headers['x-public-key'] };
	}

	it('verifies an Ed25519-member certificate locally', async () => {
		const verifyZkLogin = vi.fn();
		const verify = createCertificateVerifier(canonical, { verifyZkLogin });
		await expect(verify(await certificate())).resolves.toBe('valid');
		expect(verifyZkLogin).not.toHaveBeenCalled();
	});

	it('rejects a certificate for another wallet or a tampered field', async () => {
		const verify = createCertificateVerifier(canonical);
		const cert = await certificate();
		await expect(verify({ ...cert, wallet: phrase.toMySoAddress().toLowerCase() })).resolves.toBe('invalid');
		await expect(verify({ ...cert, mls_key: 'bb' })).resolves.toBe('invalid');
	});

	it('sends a zkLogin-member certificate to the fullnode hook', async () => {
		const ephemeral = new Ed25519Keypair();
		const base = { v: 1, wallet, device_id: 'd1', mls_key: 'aa', issued_at_ms: 1 } as MlsDeviceCertificate;
		const { signature: userSignature } = await ephemeral.signPersonalMessage(new TextEncoder().encode(canonical(base)));
		const zk = getZkLoginSignature({
			inputs: {
				proofPoints: { a: ['1', '2', '1'], b: [['1', '2'], ['3', '4'], ['1', '0']], c: ['1', '2', '1'] },
				issBase64Details: { value: 'ImlzcyI6Imh0dHBzOi8vYWNjb3VudHMuZ29vZ2xlLmNvbSIs', indexMod4: 0 },
				headerBase64: 'eyJhbGciOiJSUzI1NiJ9',
				addressSeed: SEED.toString(),
			},
			maxEpoch: 10,
			userSignature,
		});
		const sig = toHex(Uint8Array.from(atob(account.combinePartialSignatures([zk])), (c) => c.charCodeAt(0)));
		const cert = { ...base, sig, signer_key: '03' };

		const accept = vi.fn(async () => true);
		await expect(createCertificateVerifier(canonical, { verifyZkLogin: accept })(cert)).resolves.toBe('valid');
		expect(accept).toHaveBeenCalledWith(expect.any(Uint8Array), sig, wallet);

		// Rejected past max_epoch: unknown (expired honest proof), not invalid.
		const reject = async () => false;
		await expect(
			createCertificateVerifier(canonical, { verifyZkLogin: reject, currentEpoch: async () => 11n })(cert),
		).resolves.toBe('unknown');
		await expect(
			createCertificateVerifier(canonical, { verifyZkLogin: reject, currentEpoch: async () => 5n })(cert),
		).resolves.toBe('invalid');
		// No fullnode: unknown.
		await expect(createCertificateVerifier(canonical)(cert)).resolves.toBe('unknown');
	});
});

describe('social account sender with an ML-DSA-65 phrase member', async () => {
	const { MLDSA65Keypair } = await import('@socialproof/myso/keypairs/mldsa65');
	const phrase = MLDSA65Keypair.deriveKeypair(
		'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about',
		"m/94'/6976'/0'/0'/0'",
	);
	const account = MultiSigPublicKey.fromPublicKeys({
		threshold: 1,
		publicKeys: [
			{ publicKey: toZkLoginPublicIdentifier(SEED, ISS, { legacyAddress: false }), weight: 1 },
			{ publicKey: phrase.getPublicKey(), weight: 1 },
		],
	});
	const signer = new MultiSigSigner(account, [phrase]);
	const address = account.toMySoAddress();

	it('per-message signature is the 3309-byte member signature and passes the 03 check', async () => {
		const signature = await signMessageContent(signer, message);
		expect(fromHex(signature)).toHaveLength(3309);
		const publicKey = toHex(storedKey(1, phrase.getPublicKey().toMySoBytes(), account));
		await expect(verifyMessageSender({ ...message, senderAddress: address, signature, publicKey })).resolves.toBe(true);
		await expect(
			verifyMessageSender({ ...message, encryptedText: new Uint8Array([9]), senderAddress: address, signature, publicKey }),
		).resolves.toBe(false);
		// Another ML-DSA key is not the member.
		const other = MLDSA65Keypair.fromSecretKey(new Uint8Array(32).fill(2));
		const otherKey = toHex(storedKey(1, other.getPublicKey().toMySoBytes(), account));
		await expect(
			verifyMessageSender({ ...message, senderAddress: address, signature, publicKey: otherKey }),
		).resolves.toBe(false);
	});
});
