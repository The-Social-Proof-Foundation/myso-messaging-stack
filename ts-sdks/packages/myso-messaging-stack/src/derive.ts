// Copyright (c) Mysten Labs, Inc.
// Copyright (c) The Social Proof Foundation, LLC.
// SPDX-License-Identifier: Apache-2.0

import { blake2b } from '@noble/hashes/blake2.js';
import { bcs } from '@socialproof/myso/bcs';
import { deriveObjectID, fromHex, normalizeMySoAddress, toHex } from '@socialproof/myso/utils';

import {
	GROUP_HANDLE_REGISTRY_DERIVATION_KEY,
	KEM_KEY_REGISTRY_DERIVATION_KEY,
	MLS_DEVICE_REGISTRY_DERIVATION_KEY,
	GROUP_LEAVER_DERIVATION_KEY,
	GROUP_MANAGER_DERIVATION_KEY,
	PAID_MESSAGING_REGISTRY_DERIVATION_KEY,
} from './constants.js';
import type { GroupRef, MySoMessagingStackPackageConfig } from './types.js';

/** Prefix of every 1:1 DM uuid; the contract rejects it for any other group. */
export const DM_UUID_PREFIX = 'dm:';

/**
 * The uuid of the one DM between two addresses, matching `messaging::dm_uuid` in Move:
 * `"dm:"` + hex(blake2b256(lower address bytes ‖ higher address bytes)). Order doesn't matter.
 */
export function dmUuid(a: string, b: string): string {
	const [lo, hi] = [normalizeMySoAddress(a), normalizeMySoAddress(b)].sort((x, y) =>
		BigInt(x) < BigInt(y) ? -1 : BigInt(x) > BigInt(y) ? 1 : 0,
	);
	const bytes = new Uint8Array(64);
	bytes.set(fromHex(lo!), 0);
	bytes.set(fromHex(hi!), 32);
	return DM_UUID_PREFIX + toHex(blake2b(bytes, { dkLen: 32 }));
}

export function isDmUuid(uuid: string): boolean {
	return uuid.startsWith(DM_UUID_PREFIX);
}

export interface MySoMessagingStackDeriveOptions {
	packageConfig: MySoMessagingStackPackageConfig;
}

/**
 * Deterministic address derivation for messaging group objects.
 *
 * Given a UUID and the namespace configuration, derives the on-chain object IDs
 * for both the `PermissionedGroup<Messaging>` and `EncryptionHistory` objects.
 *
 * These derivations are pure and synchronous — no network calls needed.
 *
 * @example
 * ```ts
 * const uuid = crypto.randomUUID();
 * const groupId = client.messaging.derive.groupId({ uuid });
 * const encryptionHistoryId = client.messaging.derive.encryptionHistoryId({ uuid });
 * ```
 */
export class MySoMessagingStackDerive {
	#packageConfig: MySoMessagingStackPackageConfig;

	constructor(options: MySoMessagingStackDeriveOptions) {
		this.#packageConfig = options.packageConfig;
	}

	/**
	 * Derive the `PermissionedGroup<Messaging>` object ID from a UUID.
	 *
	 * @param options.uuid - The client-provided UUID used at group creation
	 * @returns The deterministic object ID for the PermissionedGroup
	 */
	groupId(options: { uuid: string }): string {
		const typeTag = `${this.#packageConfig.originalPackageId}::encryption_history::PermissionedGroupTag`;
		const key = bcs.string().serialize(options.uuid).toBytes();
		return deriveObjectID(this.#packageConfig.namespaceId, typeTag, key);
	}

	/** The uuid of the one DM between `a` and `b` (see {@link dmUuid}). */
	dmUuid(options: { a: string; b: string }): string {
		return dmUuid(options.a, options.b);
	}

	/** The `PermissionedGroup<Messaging>` object ID of the one DM between `a` and `b`. */
	dmGroupId(options: { a: string; b: string }): string {
		return this.groupId({ uuid: dmUuid(options.a, options.b) });
	}

	/**
	 * Derive the `EncryptionHistory` object ID from a UUID.
	 *
	 * @param options.uuid - The client-provided UUID used at group creation
	 * @returns The deterministic object ID for the EncryptionHistory
	 */
	encryptionHistoryId(options: { uuid: string }): string {
		const typeTag = `${this.#packageConfig.originalPackageId}::encryption_history::EncryptionHistoryTag`;
		const key = bcs.string().serialize(options.uuid).toBytes();
		return deriveObjectID(this.#packageConfig.namespaceId, typeTag, key);
	}

	/**
	 * Derive the shared **paid escrow** `MessageLog` object ID from a UUID.
	 *
	 * Matches `message_log::MessageLogTag` derivation in Move (same namespace + UUID key
	 * pattern as `EncryptionHistory`).
	 */
	messageLogId(options: { uuid: string }): string {
		const typeTag = `${this.#packageConfig.originalPackageId}::message_log::MessageLogTag`;
		const key = bcs.string().serialize(options.uuid).toBytes();
		return deriveObjectID(this.#packageConfig.namespaceId, typeTag, key);
	}

	/**
	 * Resolve a {@link GroupRef} to explicit `groupId` and `encryptionHistoryId`.
	 *
	 * When the ref contains a `uuid`, both IDs are derived deterministically.
	 * When explicit IDs are provided, they are returned as-is.
	 */
	resolveGroupRef(ref: GroupRef): {
		groupId: string;
		encryptionHistoryId: string;
		/** Present when the ref includes a `uuid` (deterministic third object). */
		messageLogId?: string;
	} {
		if ('uuid' in ref && ref.uuid) {
			return {
				groupId: this.groupId({ uuid: ref.uuid }),
				encryptionHistoryId: this.encryptionHistoryId({ uuid: ref.uuid }),
				messageLogId: this.messageLogId({ uuid: ref.uuid }),
			};
		}
		return {
			groupId: (ref as { groupId: string }).groupId,
			encryptionHistoryId: (ref as { encryptionHistoryId: string }).encryptionHistoryId,
		};
	}

	/**
	 * Derive the `GroupLeaver` singleton object ID.
	 *
	 * `GroupLeaver` is derived from `MessagingNamespace` with the fixed string key
	 * `GROUP_LEAVER_DERIVATION_KEY`. This matches the Move constant in `group_leaver.move`.
	 *
	 * @returns The deterministic object ID for the GroupLeaver shared object
	 */
	groupLeaverId(): string {
		const key = bcs.string().serialize(GROUP_LEAVER_DERIVATION_KEY).toBytes();
		return deriveObjectID(this.#packageConfig.namespaceId, '0x1::string::String', key);
	}

	/**
	 * Derive the `GroupManager` singleton object ID.
	 *
	 * `GroupManager` is derived from `MessagingNamespace` with the fixed string key
	 * `GROUP_MANAGER_DERIVATION_KEY`. This matches the Move constant in `group_manager.move`.
	 *
	 * @returns The deterministic object ID for the GroupManager shared object
	 */
	groupManagerId(): string {
		const key = bcs.string().serialize(GROUP_MANAGER_DERIVATION_KEY).toBytes();
		return deriveObjectID(this.#packageConfig.namespaceId, '0x1::string::String', key);
	}

	/**
	 * Derive the `GroupHandleRegistry` singleton object ID (handle → group id table).
	 *
	 * Matches `group_handle_registry::new` derivation from `MessagingNamespace`.
	 */
	groupHandleRegistryId(): string {
		const key = bcs.string().serialize(GROUP_HANDLE_REGISTRY_DERIVATION_KEY).toBytes();
		return deriveObjectID(this.#packageConfig.namespaceId, '0x1::string::String', key);
	}

	/**
	 * Derive the `MlsDeviceRegistry` singleton object ID (E2EE device authority keys).
	 *
	 * Matches `mls_device_registry::new` derivation from `MessagingNamespace`.
	 */
	mlsDeviceRegistryId(): string {
		const key = bcs.string().serialize(MLS_DEVICE_REGISTRY_DERIVATION_KEY).toBytes();
		return deriveObjectID(this.#packageConfig.namespaceId, '0x1::string::String', key);
	}

	/**
	 * Derive the `KemKeyRegistry` singleton object ID (wallet ML-KEM-768 public keys).
	 *
	 * Matches `kem_key::new` derivation from `MessagingNamespace`.
	 */
	kemKeyRegistryId(): string {
		const key = bcs.string().serialize(KEM_KEY_REGISTRY_DERIVATION_KEY).toBytes();
		return deriveObjectID(this.#packageConfig.namespaceId, '0x1::string::String', key);
	}

	/**
	 * Derive the `PaidMessagingRegistry` singleton object ID.
	 *
	 * Matches `paid_messaging_policy::new` derivation from `MessagingNamespace`.
	 */
	paidMessagingRegistryId(): string {
		const key = bcs.string().serialize(PAID_MESSAGING_REGISTRY_DERIVATION_KEY).toBytes();
		return deriveObjectID(this.#packageConfig.namespaceId, '0x1::string::String', key);
	}

	/**
	 * Returns the addresses of all singleton actor objects created by the messaging contract.
	 *
	 * These are system-level members automatically added to every group at creation:
	 * - `groupLeaver`: holds `PermissionsAdmin` — enables `leave()` for any member
	 * - `groupManager`: holds `ObjectAdmin` — metadata dynamic fields on the group UID
	 *
	 * Useful for filtering system entries out of the member list in UI:
	 * ```ts
	 * const system = client.messaging.derive.systemObjectAddresses();
	 * const humanMembers = allMembers.filter(m => !system.has(m.address));
	 * ```
	 */
	systemObjectAddresses(): Set<string> {
		return new Set([this.groupLeaverId(), this.groupManagerId()]);
	}
}
