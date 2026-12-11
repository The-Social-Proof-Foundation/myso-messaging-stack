/**************************************************************
 * THIS FILE IS GENERATED AND SHOULD NOT BE MANUALLY MODIFIED *
 **************************************************************/

/**
 * Wallet ML-KEM-768 public keys for hybrid messaging data keys.
 *
 * The secret stays on the device. The transaction sender binds the key to its
 * address, so no separate signature is checked: accounts may sign with ML-DSA-65,
 * whose signatures don't fit the old 64-byte Ed25519 field. The registry is a
 * derived object of `MessagingNamespace` (key `kem_key_registry`), created once at
 * genesis.
 */

import { MoveStruct, normalizeMoveArguments, type RawTransactionArgument } from '../utils/index.js';
import { bcs } from '@socialproof/myso/bcs';
import { type Transaction } from '@socialproof/myso/transactions';
import * as table from './deps/myso/table.js';
const $moduleName = '@local-pkg/messaging::kem_key';
export const KemKeyRegistry = new MoveStruct({
	name: `${$moduleName}::KemKeyRegistry`,
	fields: {
		id: bcs.Address,
		keys: table.Table,
	},
});
export const KemKeyRecord = new MoveStruct({
	name: `${$moduleName}::KemKeyRecord`,
	fields: {
		public_key: bcs.vector(bcs.u8()),
		/** Kept for layout compatibility; always empty for keys published now. */
		signature: bcs.vector(bcs.u8()),
	},
});
export const KemKeyPublished = new MoveStruct({
	name: `${$moduleName}::KemKeyPublished`,
	fields: {
		owner: bcs.Address,
		public_key: bcs.vector(bcs.u8()),
	},
});
export interface PublishArguments {
	registry: RawTransactionArgument<string>;
	version: RawTransactionArgument<string>;
	publicKey: RawTransactionArgument<number[]>;
	Signature: RawTransactionArgument<number[]>;
}
export interface PublishOptions {
	package?: string;
	arguments:
		| PublishArguments
		| [
				registry: RawTransactionArgument<string>,
				version: RawTransactionArgument<string>,
				publicKey: RawTransactionArgument<number[]>,
				Signature: RawTransactionArgument<number[]>,
		  ];
}
/**
 * Publish or replace the sender's ML-KEM-768 public key. `_signature` is ignored
 * and kept only so existing callers' argument lists stay valid; pass an empty
 * vector.
 */
export function publish(options: PublishOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, 'vector<u8>', 'vector<u8>'] satisfies (string | null)[];
	const parameterNames = ['registry', 'version', 'publicKey', 'Signature'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'kem_key',
			function: 'publish',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface PublicKeyArguments {
	registry: RawTransactionArgument<string>;
	owner: RawTransactionArgument<string>;
}
export interface PublicKeyOptions {
	package?: string;
	arguments:
		| PublicKeyArguments
		| [registry: RawTransactionArgument<string>, owner: RawTransactionArgument<string>];
}
export function publicKey(options: PublicKeyOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, 'address'] satisfies (string | null)[];
	const parameterNames = ['registry', 'owner'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'kem_key',
			function: 'public_key',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface SignatureArguments {
	registry: RawTransactionArgument<string>;
	owner: RawTransactionArgument<string>;
}
export interface SignatureOptions {
	package?: string;
	arguments:
		| SignatureArguments
		| [registry: RawTransactionArgument<string>, owner: RawTransactionArgument<string>];
}
/** Deprecated: always empty for keys published now. Nothing on chain reads it. */
export function signature(options: SignatureOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, 'address'] satisfies (string | null)[];
	const parameterNames = ['registry', 'owner'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'kem_key',
			function: 'signature',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
