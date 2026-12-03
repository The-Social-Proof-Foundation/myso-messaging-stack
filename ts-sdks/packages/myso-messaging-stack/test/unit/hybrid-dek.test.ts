// Copyright (c) The Social Proof Foundation, LLC.
// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it } from 'vitest';

import { DEKManager } from '../../src/encryption/dek-manager.js';
import {
	collectKemMembers,
	decapsulateShare,
	decodeHybridDekBlob,
	deriveHybridDek,
	encapsulateShare,
	encapsulationFor,
	encodeHybridDekBlob,
	generateKemKeypair,
	isHybridDekBlob,
} from '../../src/encryption/hybrid-dek.js';
import { DefaultMyDataPolicy } from '../../src/encryption/mydata-policy.js';
import { createMockMyDataClient } from './helpers/mock-mydata-client.js';

const GROUP = '0x' + 'cd'.repeat(32);
const PACKAGE = '0x' + 'ab'.repeat(32);

describe('hybrid DEK', () => {
	it('recovers the same share from encapsulate and decapsulate', () => {
		const { publicKey, secretKey } = generateKemKeypair();
		const share = new Uint8Array(32).fill(7);
		const boxed = encapsulateShare(publicKey, share);
		expect(Array.from(decapsulateShare(secretKey, boxed))).toEqual(Array.from(share));
	});

	it('changes the data key when either share changes', () => {
		const group = new Uint8Array(32).fill(1);
		const a = new Uint8Array(32).fill(2);
		const b = new Uint8Array(32).fill(3);
		const dek = deriveHybridDek(a, b, group, 4n);
		const flipped = new Uint8Array(a);
		flipped[0] ^= 1;
		expect(Array.from(deriveHybridDek(flipped, b, group, 4n))).not.toEqual(Array.from(dek));
		expect(Array.from(deriveHybridDek(a, new Uint8Array(32).fill(9), group, 4n))).not.toEqual(
			Array.from(dek),
		);
	});

	it('round-trips a hybrid blob through MyData share A and ML-KEM share B', async () => {
		const alice = generateKemKeypair();
		const manager = new DEKManager({
			mydataClient: createMockMyDataClient(),
			mydataPolicy: new DefaultMyDataPolicy(PACKAGE, PACKAGE, '0x' + '11'.repeat(32)),
		});
		const { dek, encryptedDek } = await manager.generateDEK({
			groupId: GROUP,
			keyVersion: 2n,
			shareA: new Uint8Array(32).fill(4),
			shareB: new Uint8Array(32).fill(5),
			kemMembers: [{ address: new Uint8Array(32).fill(9), publicKey: alice.publicKey }],
		});
		expect(isHybridDekBlob(encryptedDek)).toBe(true);
		const opened = await manager.decryptDEK({
			encryptedDek,
			sessionKey: {} as never,
			txBytes: new Uint8Array(),
			groupId: GROUP,
			keyVersion: 2n,
			kemSecretKey: alice.secretKey,
			kemAddress: new Uint8Array(32).fill(9),
		});
		expect(Array.from(opened)).toEqual(Array.from(dek));
	});

	it('fails closed when the ML-KEM ciphertext is altered', () => {
		const { publicKey, secretKey } = generateKemKeypair();
		const share = new Uint8Array(32).fill(1);
		const boxed = encapsulateShare(publicKey, share);
		boxed[40] ^= 1;
		let recovered: Uint8Array | undefined;
		try {
			recovered = decapsulateShare(secretKey, boxed);
		} catch {
			recovered = undefined;
		}
		expect(recovered == null || Array.from(recovered).join() !== Array.from(share).join()).toBe(true);
	});

	it('fails closed when the member is missing from the blob', () => {
		const alice = generateKemKeypair();
		const blob = encodeHybridDekBlob(new Uint8Array([1, 2, 3]), [
			{ address: new Uint8Array(32).fill(1), publicKey: alice.publicKey },
		], new Uint8Array(32).fill(8));
		expect(isHybridDekBlob(blob)).toBe(true);
		expect(() => encapsulationFor(decodeHybridDekBlob(blob), new Uint8Array(32).fill(2))).toThrow(
			/no ML-KEM encapsulation/,
		);
	});

	it('drops a removed member from the next blob', () => {
		const alice = generateKemKeypair();
		const bob = generateKemKeypair();
		const share = new Uint8Array(32).fill(8);
		const withBob = encodeHybridDekBlob(
			new Uint8Array([1]),
			[
				{ address: new Uint8Array(32).fill(1), publicKey: alice.publicKey },
				{ address: new Uint8Array(32).fill(2), publicKey: bob.publicKey },
			],
			share,
		);
		const withoutBob = encodeHybridDekBlob(
			new Uint8Array([1]),
			[{ address: new Uint8Array(32).fill(1), publicKey: alice.publicKey }],
			share,
		);
		expect(() => encapsulationFor(decodeHybridDekBlob(withBob), new Uint8Array(32).fill(2))).not.toThrow();
		expect(() => encapsulationFor(decodeHybridDekBlob(withoutBob), new Uint8Array(32).fill(2))).toThrow(
			/no ML-KEM encapsulation/,
		);
	});

	it('refuses to seal when a reader has no public key', async () => {
		await expect(
			collectKemMembers(['0x' + '11'.repeat(32)], async () => null),
		).rejects.toThrow(/No ML-KEM public key/);
	});

	it('decrypts a legacy MyData blob without an ML-KEM secret', async () => {
		const manager = new DEKManager({
			mydataClient: createMockMyDataClient(),
			mydataPolicy: new DefaultMyDataPolicy(PACKAGE, PACKAGE, '0x' + '11'.repeat(32)),
		});
		const { dek, encryptedDek } = await manager.generateDEK({ groupId: GROUP });
		expect(isHybridDekBlob(encryptedDek)).toBe(false);
		const opened = await manager.decryptDEK({
			encryptedDek,
			sessionKey: {} as never,
			txBytes: new Uint8Array(),
		});
		expect(Array.from(opened)).toEqual(Array.from(dek));
	});
});
