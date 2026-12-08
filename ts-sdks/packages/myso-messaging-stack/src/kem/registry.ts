// Copyright (c) The Social Proof Foundation, LLC.
// SPDX-License-Identifier: Apache-2.0

/**
 * Wallet ML-KEM-768 public keys — the TS side of `messaging::kem_key`
 * (myso-core `crates/myso-framework/packages/messaging`).
 *
 * The secret stays on the device. `publish` is signed by the account. The
 * 64-byte signature is stored and length-checked on chain; the account binding
 * is the transaction sender.
 */

import { bcs } from '@socialproof/myso/bcs';
import type { ClientWithCoreApi } from '@socialproof/myso/client';
import { Transaction } from '@socialproof/myso/transactions';
import { toHex } from '@socialproof/myso/utils';

import { MLKEM768_PUBLIC_KEY_LENGTH } from '../encryption/hybrid-dek.js';

export { KEM_KEY_REGISTRY_DERIVATION_KEY } from '../constants.js';

export interface KemKeyRecord {
	publicKey: Uint8Array;
	signature: Uint8Array;
}

const KemKeyRecordBcs = bcs.struct('KemKeyRecord', {
	public_key: bcs.vector(bcs.u8()),
	signature: bcs.vector(bcs.u8()),
});

function isNotFound(error: unknown): boolean {
	const code = (error as { code?: string } | null)?.code;
	return code === 'notExists' || code === 'dynamicFieldNotFound' || code === 'deleted';
}

export interface ChainKemKeyRegistryOptions {
	client: ClientWithCoreApi;
	/** Original messaging package id (type names). */
	originalPackageId: string;
	/** Latest messaging package id (moveCall targets). */
	latestPackageId: string;
	/** The derived `KemKeyRegistry` object id (`derive.kemKeyRegistryId()`). */
	registryId: string;
	/** Messaging `Version` shared object id. */
	versionId: string;
}

/** Fullnode-backed registry: dynamic-field reads plus the publish transaction. */
export class ChainKemKeyRegistry {
	readonly #o: ChainKemKeyRegistryOptions;
	#keysTable: Promise<string> | null = null;

	constructor(options: ChainKemKeyRegistryOptions) {
		this.#o = options;
	}

	/** `KemKeyRegistry { id, keys: Table { id, size } }`: the table's id. */
	#tableId(): Promise<string> {
		this.#keysTable ??= (async () => {
			const { object } = await this.#o.client.core.getObject({
				objectId: this.#o.registryId,
				include: { content: true },
			});
			const content = await object.content;
			if (!content || content.length < 64) throw new Error('unexpected KemKeyRegistry layout');
			return `0x${toHex(content.slice(32, 64))}`;
		})().catch((error) => {
			this.#keysTable = null;
			throw error;
		});
		return this.#keysTable;
	}

	/** The record for `owner`, or `null` when they have not published. */
	async lookup(owner: string): Promise<KemKeyRecord | null> {
		const parentId = await this.#tableId();
		let field;
		try {
			field = await this.#o.client.core.getDynamicField({
				parentId,
				name: {
					type: 'address',
					bcs: bcs.Address.serialize(owner).toBytes(),
				},
			});
		} catch (error) {
			if (isNotFound(error)) return null;
			throw error;
		}
		const record = KemKeyRecordBcs.parse(field.dynamicField.value.bcs);
		const publicKey = Uint8Array.from(record.public_key);
		if (publicKey.length !== MLKEM768_PUBLIC_KEY_LENGTH) return null;
		return { publicKey, signature: Uint8Array.from(record.signature) };
	}

	async publicKey(owner: string): Promise<Uint8Array | null> {
		const record = await this.lookup(owner);
		return record?.publicKey ?? null;
	}

	/**
	 * Account-signed: publish or replace the sender's ML-KEM-768 public key. The transaction
	 * sender binds the key to its address; `kem_key::publish` ignores `signature` (kept for the
	 * function's argument list), so the default empty vector is all callers need.
	 */
	publishTx(publicKey: Uint8Array, signature: Uint8Array = new Uint8Array()): Transaction {
		const tx = new Transaction();
		tx.moveCall({
			target: `${this.#o.latestPackageId}::kem_key::publish`,
			arguments: [
				tx.object(this.#o.registryId),
				tx.object(this.#o.versionId),
				tx.pure.vector('u8', publicKey),
				tx.pure.vector('u8', signature),
			],
		});
		return tx;
	}
}
