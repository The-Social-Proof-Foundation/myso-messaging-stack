/**************************************************************
 * THIS FILE IS GENERATED AND SHOULD NOT BE MANUALLY MODIFIED *
 **************************************************************/

/**
 * MLS device registry (E2EE M6: certificate renewal).
 *
 * Anchors each messaging device's long-lived **authority key** (ML-DSA-65, so it
 * still authorizes once the network requires post-quantum signatures) to its
 * account on-chain, so device certificates can be renewed by the device alone (no
 * new zkLogin proof), verified by anyone at any time, and revoked.
 *
 * - `register`: the **account** (tx sender; for zkLogin the chain checked the
 *   proof when the tx ran) binds `(owner, device_id)` to an authority key. Once
 *   per device id; gas sponsored by the app.
 * - `rotate`: the **device itself** replaces its authority key. The tx sender must
 *   be the current authority key's address, so no account signature (and no
 *   zkLogin proof) is needed. The old key keeps verifying for `ROTATION_GRACE_MS`,
 *   so certificates in flight don't fail.
 * - `revoke` (by the account) / `revoke_by_device` (by any active device of the
 *   same account, including itself): permanent for that device id; both keys stop
 *   verifying at once.
 *
 * The registry is a derived object of `MessagingNamespace` (key
 * `mls_device_registry`), so its address is deterministic. It is created once, at
 * genesis, in `messaging::create_genesis_objects`.
 *
 * Verification rule (clients; docs/myso-messaging-stack/E2EE-Protocol-MLS.md): a
 * v2 device certificate signed by key K is valid iff the record for
 * `(wallet, device_id)` exists, is not revoked, and K is `authority_key`, or K is
 * `previous_key` and now < `previous_valid_until_ms`.
 */

import { MoveStruct, normalizeMoveArguments, type RawTransactionArgument } from '../utils/index.js';
import { bcs } from '@socialproof/myso/bcs';
import { type Transaction } from '@socialproof/myso/transactions';
import * as table from './deps/myso/table.js';
const $moduleName = '@local-pkg/messaging::mls_device_registry';
export const MlsDeviceRegistry = new MoveStruct({
	name: `${$moduleName}::MlsDeviceRegistry`,
	fields: {
		id: bcs.Address,
		devices: table.Table,
		/**
		 * Current authority key address → its device (authorizes `rotate` /
		 * `revoke_by_device`).
		 */
		by_authority: table.Table,
	},
});
export const DeviceKey = new MoveStruct({
	name: `${$moduleName}::DeviceKey`,
	fields: {
		owner: bcs.Address,
		device_id: bcs.string(),
	},
});
export const DeviceRecord = new MoveStruct({
	name: `${$moduleName}::DeviceRecord`,
	fields: {
		/** Current ML-DSA-65 authority public key (1952 bytes). */
		authority_key: bcs.vector(bcs.u8()),
		/** Key replaced by the last rotation (empty if never rotated). */
		previous_key: bcs.vector(bcs.u8()),
		/** `previous_key` verifies until this time (0 if never rotated). */
		previous_valid_until_ms: bcs.u64(),
		/** 1 at registration, +1 per rotation. */
		generation: bcs.u64(),
		registered_at_ms: bcs.u64(),
		/** 0 = active. */
		revoked_at_ms: bcs.u64(),
	},
});
export const MlsDeviceRegistered = new MoveStruct({
	name: `${$moduleName}::MlsDeviceRegistered`,
	fields: {
		owner: bcs.Address,
		device_id: bcs.string(),
		authority_key: bcs.vector(bcs.u8()),
	},
});
export const MlsDeviceKeyRotated = new MoveStruct({
	name: `${$moduleName}::MlsDeviceKeyRotated`,
	fields: {
		owner: bcs.Address,
		device_id: bcs.string(),
		authority_key: bcs.vector(bcs.u8()),
		previous_key: bcs.vector(bcs.u8()),
		generation: bcs.u64(),
	},
});
export const MlsDeviceRevoked = new MoveStruct({
	name: `${$moduleName}::MlsDeviceRevoked`,
	fields: {
		owner: bcs.Address,
		device_id: bcs.string(),
		/** The device that revoked it (`none` = the account itself). */
		by_device: bcs.option(bcs.string()),
	},
});
export interface AuthorityAddressArguments {
	key: RawTransactionArgument<number[]>;
}
export interface AuthorityAddressOptions {
	package?: string;
	arguments: AuthorityAddressArguments | [key: RawTransactionArgument<number[]>];
}
/** The MySo address of an ML-DSA-65 public key: `blake2b256(0x07 || key)`. */
export function authorityAddress(options: AuthorityAddressOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = ['vector<u8>'] satisfies (string | null)[];
	const parameterNames = ['key'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'mls_device_registry',
			function: 'authority_address',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface RegisterArguments {
	registry: RawTransactionArgument<string>;
	version: RawTransactionArgument<string>;
	deviceId: RawTransactionArgument<string>;
	authorityKey: RawTransactionArgument<number[]>;
}
export interface RegisterOptions {
	package?: string;
	arguments:
		| RegisterArguments
		| [
				registry: RawTransactionArgument<string>,
				version: RawTransactionArgument<string>,
				deviceId: RawTransactionArgument<string>,
				authorityKey: RawTransactionArgument<number[]>,
		  ];
}
/**
 * The account (tx sender) registers one of its devices. Gas is sponsored by the
 * app.
 */
export function register(options: RegisterOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [
		null,
		null,
		'0x1::string::String',
		'vector<u8>',
		'0x2::clock::Clock',
	] satisfies (string | null)[];
	const parameterNames = ['registry', 'version', 'deviceId', 'authorityKey'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'mls_device_registry',
			function: 'register',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface RotateArguments {
	registry: RawTransactionArgument<string>;
	version: RawTransactionArgument<string>;
	newKey: RawTransactionArgument<number[]>;
}
export interface RotateOptions {
	package?: string;
	arguments:
		| RotateArguments
		| [
				registry: RawTransactionArgument<string>,
				version: RawTransactionArgument<string>,
				newKey: RawTransactionArgument<number[]>,
		  ];
}
/**
 * The device (tx sender = its current authority key's address) rotates to
 * `new_key`.
 */
export function rotate(options: RotateOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, 'vector<u8>', '0x2::clock::Clock'] satisfies (
		| string
		| null
	)[];
	const parameterNames = ['registry', 'version', 'newKey'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'mls_device_registry',
			function: 'rotate',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface RevokeArguments {
	registry: RawTransactionArgument<string>;
	version: RawTransactionArgument<string>;
	deviceId: RawTransactionArgument<string>;
}
export interface RevokeOptions {
	package?: string;
	arguments:
		| RevokeArguments
		| [
				registry: RawTransactionArgument<string>,
				version: RawTransactionArgument<string>,
				deviceId: RawTransactionArgument<string>,
		  ];
}
/** The account revokes one of its devices (permanent for that device id). */
export function revoke(options: RevokeOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, '0x1::string::String', '0x2::clock::Clock'] satisfies (
		| string
		| null
	)[];
	const parameterNames = ['registry', 'version', 'deviceId'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'mls_device_registry',
			function: 'revoke',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface RevokeByDeviceArguments {
	registry: RawTransactionArgument<string>;
	version: RawTransactionArgument<string>;
	deviceId: RawTransactionArgument<string>;
}
export interface RevokeByDeviceOptions {
	package?: string;
	arguments:
		| RevokeByDeviceArguments
		| [
				registry: RawTransactionArgument<string>,
				version: RawTransactionArgument<string>,
				deviceId: RawTransactionArgument<string>,
		  ];
}
/**
 * An active device of the same account (tx sender = its authority key's address)
 * revokes `device_id`: another device, or itself (logout). No account signature
 * needed.
 */
export function revokeByDevice(options: RevokeByDeviceOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, '0x1::string::String', '0x2::clock::Clock'] satisfies (
		| string
		| null
	)[];
	const parameterNames = ['registry', 'version', 'deviceId'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'mls_device_registry',
			function: 'revoke_by_device',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface DeviceArguments {
	registry: RawTransactionArgument<string>;
	owner: RawTransactionArgument<string>;
	deviceId: RawTransactionArgument<string>;
}
export interface DeviceOptions {
	package?: string;
	arguments:
		| DeviceArguments
		| [
				registry: RawTransactionArgument<string>,
				owner: RawTransactionArgument<string>,
				deviceId: RawTransactionArgument<string>,
		  ];
}
export function device(options: DeviceOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, 'address', '0x1::string::String'] satisfies (string | null)[];
	const parameterNames = ['registry', 'owner', 'deviceId'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'mls_device_registry',
			function: 'device',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface IsValidKeyArguments {
	registry: RawTransactionArgument<string>;
	owner: RawTransactionArgument<string>;
	deviceId: RawTransactionArgument<string>;
	key: RawTransactionArgument<number[]>;
	nowMs: RawTransactionArgument<number | bigint>;
}
export interface IsValidKeyOptions {
	package?: string;
	arguments:
		| IsValidKeyArguments
		| [
				registry: RawTransactionArgument<string>,
				owner: RawTransactionArgument<string>,
				deviceId: RawTransactionArgument<string>,
				key: RawTransactionArgument<number[]>,
				nowMs: RawTransactionArgument<number | bigint>,
		  ];
}
/**
 * Whether a certificate signed by `key` verifies for `(owner, device_id)` at
 * `now_ms`.
 */
export function isValidKey(options: IsValidKeyOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, 'address', '0x1::string::String', 'vector<u8>', 'u64'] satisfies (
		| string
		| null
	)[];
	const parameterNames = ['registry', 'owner', 'deviceId', 'key', 'nowMs'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'mls_device_registry',
			function: 'is_valid_key',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface AuthorityKeyArguments {
	r: RawTransactionArgument<string>;
}
export interface AuthorityKeyOptions {
	package?: string;
	arguments: AuthorityKeyArguments | [r: RawTransactionArgument<string>];
}
export function authorityKey(options: AuthorityKeyOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null] satisfies (string | null)[];
	const parameterNames = ['r'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'mls_device_registry',
			function: 'authority_key',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface PreviousKeyArguments {
	r: RawTransactionArgument<string>;
}
export interface PreviousKeyOptions {
	package?: string;
	arguments: PreviousKeyArguments | [r: RawTransactionArgument<string>];
}
export function previousKey(options: PreviousKeyOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null] satisfies (string | null)[];
	const parameterNames = ['r'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'mls_device_registry',
			function: 'previous_key',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface PreviousValidUntilMsArguments {
	r: RawTransactionArgument<string>;
}
export interface PreviousValidUntilMsOptions {
	package?: string;
	arguments: PreviousValidUntilMsArguments | [r: RawTransactionArgument<string>];
}
export function previousValidUntilMs(options: PreviousValidUntilMsOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null] satisfies (string | null)[];
	const parameterNames = ['r'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'mls_device_registry',
			function: 'previous_valid_until_ms',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface GenerationArguments {
	r: RawTransactionArgument<string>;
}
export interface GenerationOptions {
	package?: string;
	arguments: GenerationArguments | [r: RawTransactionArgument<string>];
}
export function generation(options: GenerationOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null] satisfies (string | null)[];
	const parameterNames = ['r'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'mls_device_registry',
			function: 'generation',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface RegisteredAtMsArguments {
	r: RawTransactionArgument<string>;
}
export interface RegisteredAtMsOptions {
	package?: string;
	arguments: RegisteredAtMsArguments | [r: RawTransactionArgument<string>];
}
export function registeredAtMs(options: RegisteredAtMsOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null] satisfies (string | null)[];
	const parameterNames = ['r'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'mls_device_registry',
			function: 'registered_at_ms',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface RevokedAtMsArguments {
	r: RawTransactionArgument<string>;
}
export interface RevokedAtMsOptions {
	package?: string;
	arguments: RevokedAtMsArguments | [r: RawTransactionArgument<string>];
}
export function revokedAtMs(options: RevokedAtMsOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null] satisfies (string | null)[];
	const parameterNames = ['r'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'mls_device_registry',
			function: 'revoked_at_ms',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface RotationGraceMsOptions {
	package?: string;
	arguments?: [];
}
export function rotationGraceMs(options: RotationGraceMsOptions = {}) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'mls_device_registry',
			function: 'rotation_grace_ms',
		});
}
