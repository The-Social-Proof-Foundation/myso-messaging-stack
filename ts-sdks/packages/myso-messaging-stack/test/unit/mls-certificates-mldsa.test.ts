// Copyright (c) The Social Proof Foundation, LLC.
// SPDX-License-Identifier: Apache-2.0

import { MLDSA65Keypair } from '@socialproof/myso/keypairs/mldsa65';
import { fromBase64, normalizeMySoAddress, toHex } from '@socialproof/myso/utils';
import { describe, expect, it, vi } from 'vitest';

import { createCertificateVerifier } from '../../src/mls/certificates.js';
import type { MlsDeviceCertificate } from '../../src/mls/types.js';

const SIGNATURE_LENGTH = 3309;

describe('ML-DSA-65 MLS certificates', () => {
	const key = MLDSA65Keypair.generate();
	const keyAddress = normalizeMySoAddress(key.toMySoAddress());
	const account = normalizeMySoAddress('0xae0b');
	const canonical = (c: MlsDeviceCertificate) => `${c.wallet}:${c.device_id}:${c.mls_key}:${c.issued_at_ms}`;

	async function certificate(wallet: string): Promise<MlsDeviceCertificate> {
		const base = { v: 1, wallet, device_id: 'd1', mls_key: 'aa', issued_at_ms: 1 } as MlsDeviceCertificate;
		const { signature } = await key.signPersonalMessage(new TextEncoder().encode(canonical(base)));
		const raw = fromBase64(signature).slice(1, 1 + SIGNATURE_LENGTH);
		return {
			...base,
			sig: toHex(raw),
			signer_key: toHex(new Uint8Array([0x07, ...key.getPublicKey().toRawBytes()])),
		};
	}

	it('accepts the key signing for its own address', async () => {
		const isAlias = vi.fn();
		const verify = createCertificateVerifier(canonical, { isAlias });
		await expect(verify(await certificate(keyAddress))).resolves.toBe('valid');
		expect(isAlias).not.toHaveBeenCalled();
	});

	it('accepts an on-chain alias of the certified wallet', async () => {
		const isAlias = vi.fn(async () => true);
		const verify = createCertificateVerifier(canonical, { isAlias });
		await expect(verify(await certificate(account))).resolves.toBe('valid');
		expect(isAlias).toHaveBeenCalledWith(account, keyAddress);
	});

	it('rejects a key the wallet does not list as an alias', async () => {
		const verify = createCertificateVerifier(canonical, { isAlias: async () => false });
		await expect(verify(await certificate(account))).resolves.toBe('invalid');
	});

	it('pauses instead of removing when aliases cannot be read', async () => {
		const unreachable = createCertificateVerifier(canonical, {
			isAlias: async () => {
				throw new Error('fullnode down');
			},
		});
		await expect(unreachable(await certificate(account))).resolves.toBe('unknown');
		await expect(createCertificateVerifier(canonical)(await certificate(account))).resolves.toBe('unknown');
	});

	it('rejects a tampered certificate', async () => {
		const verify = createCertificateVerifier(canonical, { isAlias: async () => true });
		const cert = await certificate(account);
		await expect(verify({ ...cert, mls_key: 'bb' })).resolves.toBe('invalid');
	});
});
