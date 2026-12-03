// Copyright (c) Mysten Labs, Inc.
// Copyright (c) The Social Proof Foundation, LLC.
// SPDX-License-Identifier: Apache-2.0

import type { MyDataClient, SessionKey } from '@socialproof/mydata';
import { toHex } from '@socialproof/myso/utils';

import type { CryptoPrimitives } from './crypto-primitives.js';
import { getDefaultCryptoPrimitives } from './crypto-primitives.js';
import {
	addressBytes,
	decodeHybridDekBlob,
	decapsulateShare,
	deriveHybridDek,
	encapsulationFor,
	encodeHybridDekBlob,
	isHybridDekBlob,
	type KemMember,
} from './hybrid-dek.js';
import { DefaultMyDataPolicy, type MyDataPolicy } from './mydata-policy.js';

export type { KemMember };

/** AES-256 key length in bytes. */
export const DEK_LENGTH = 32;

/** AES-GCM standard nonce length in bytes. */
export const NONCE_LENGTH = 12;

export interface DEKManagerConfig {
	mydataClient: MyDataClient;
	/** Only `packageId` is needed — identity bytes are always the standard format. */
	mydataPolicy: Pick<MyDataPolicy, 'packageId'>;
	cryptoPrimitives?: CryptoPrimitives;
	defaultThreshold?: number;
}

/** Result of generating a new DEK. */
export interface GeneratedDEK {
	/** The plaintext 32-byte data encryption key. */
	dek: Uint8Array;
	/** The MyData-encrypted DEK bytes (ready to store on-chain). */
	encryptedDek: Uint8Array;
	/** The identity bytes that were used for MyData encryption. */
	identityBytes: Uint8Array;
}

/**
 * Handles DEK generation and decryption via MyData threshold encryption.
 *
 * Identity bytes are always the standard format `[groupId][keyVersion]`
 * (via {@link DefaultMyDataPolicy.encodeIdentity}). Only `packageId` is taken
 * from the configured policy.
 *
 * This is an internal building block — use {@link EnvelopeEncryption} for the
 * top-level API.
 */
export class DEKManager {
	readonly #mydataClient: MyDataClient;
	readonly #mydataPolicy: Pick<MyDataPolicy, 'packageId'>;
	readonly #crypto: CryptoPrimitives;
	readonly #defaultThreshold: number;

	constructor(config: DEKManagerConfig) {
		this.#mydataClient = config.mydataClient;
		this.#mydataPolicy = config.mydataPolicy;
		this.#crypto = config.cryptoPrimitives ?? getDefaultCryptoPrimitives();
		this.#defaultThreshold = config.defaultThreshold ?? 2;
	}

	/** Generate an AES-256-GCM DEK and encrypt it with MyData. */
	async generateDEK(options: {
		groupId: string;
		keyVersion?: bigint;
		threshold?: number;
		/** When set, the data key requires both MyData and ML-KEM-768. */
		kemMembers?: KemMember[];
		shareA?: Uint8Array;
		shareB?: Uint8Array;
	}): Promise<GeneratedDEK> {
		const keyVersion = options.keyVersion ?? 0n;
		const identityBytes = DefaultMyDataPolicy.encodeIdentity(options.groupId, keyVersion);
		const members = options.kemMembers;

		if (!members) {
			const dek = await this.#crypto.generateAesKey();
			const { encryptedObject } = await this.#mydataClient.encrypt({
				threshold: options.threshold ?? this.#defaultThreshold,
				packageId: this.#mydataPolicy.packageId,
				id: toHex(identityBytes),
				data: dek,
			});
			return { dek, encryptedDek: encryptedObject, identityBytes };
		}
		if (members.length === 0) {
			throw new Error('Refusing a classical-only data key: publish an ML-KEM public key for every member.');
		}

		const shareA = options.shareA ?? this.#crypto.generateRandomBytes(32);
		const shareB = options.shareB ?? this.#crypto.generateRandomBytes(32);
		const { encryptedObject } = await this.#mydataClient.encrypt({
			threshold: options.threshold ?? this.#defaultThreshold,
			packageId: this.#mydataPolicy.packageId,
			id: toHex(identityBytes),
			data: shareA,
		});
		const dek = deriveHybridDek(shareA, shareB, addressBytes(options.groupId), keyVersion);
		return {
			dek,
			encryptedDek: encodeHybridDekBlob(encryptedObject, members, shareB),
			identityBytes,
		};
	}

	/** Decrypt a DEK from its MyData-encrypted bytes, or from a hybrid wrap. */
	async decryptDEK(options: {
		encryptedDek: Uint8Array;
		sessionKey: SessionKey;
		txBytes: Uint8Array;
		groupId?: string;
		keyVersion?: bigint;
		kemSecretKey?: Uint8Array;
		kemAddress?: Uint8Array;
	}): Promise<Uint8Array> {
		if (!isHybridDekBlob(options.encryptedDek)) {
			return this.#mydataClient.decrypt({
				data: options.encryptedDek,
				sessionKey: options.sessionKey,
				txBytes: options.txBytes,
			});
		}
		if (!options.groupId || options.keyVersion == null || !options.kemSecretKey || !options.kemAddress) {
			throw new Error('Hybrid DEK decrypt needs the member ML-KEM secret.');
		}
		const parts = decodeHybridDekBlob(options.encryptedDek);
		const shareA = await this.#mydataClient.decrypt({
			data: parts.mydata,
			sessionKey: options.sessionKey,
			txBytes: options.txBytes,
		});
		const shareB = decapsulateShare(options.kemSecretKey, encapsulationFor(parts, options.kemAddress));
		return deriveHybridDek(shareA, shareB, addressBytes(options.groupId), options.keyVersion);
	}
}
