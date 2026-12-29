// Copyright (c) Mysten Labs, Inc.
// Copyright (c) The Social Proof Foundation, LLC.
// SPDX-License-Identifier: Apache-2.0

import type { Transaction, TransactionArgument } from '@socialproof/myso/transactions';

import type { MySoGroupsCall } from '@socialproof/myso-groups';

import type { EnvelopeEncryption } from './encryption/envelope-encryption.js';
import * as messaging from './contracts/messaging/messaging.js';
import * as paidMessagingPolicy from './contracts/messaging/paid_messaging_policy.js';
import { dmUuid, type MySoMessagingStackDerive } from './derive.js';
import { MySoMessagingStackClientError } from './error.js';
import {
	formatEncryptedGroupName,
	groupNameAad,
	padGroupName,
} from './content/group-name.js';
import type {
	ArchiveGroupCallOptions,
	ClearGroupHandleCallOptions,
	CreateGroupCallOptions,
	CreateAgentGroupCallOptions,
	EnsureAgentOversightCallOptions,
	GroupAndMessageLogArgs,
	GroupAndMessageLogRef,
	InsertGroupDataCallOptions,
	LeaveCallOptions,
	MySoMessagingStackPackageConfig,
	RejoinDmCallOptions,
	RemoveGroupDataCallOptions,
	RemoveMembersAndRotateKeyCallOptions,
	RotateEncryptionKeyCallOptions,
	SetGroupNameCallOptions,
	SetGroupHandleCallOptions,
	ShareGroupCallOptions,
} from './types.js';

export interface MySoMessagingStackCallOptions {
	packageConfig: MySoMessagingStackPackageConfig;
	// eslint-disable-next-line @typescript-eslint/no-explicit-any -- Call only uses context-independent methods (generateGroupDEK, generateRotationDEK)
	encryption: EnvelopeEncryption<any>;
	derive: MySoMessagingStackDerive;
	/** Full Move type name for PermissionedGroup<Messaging> (resolved from groups BCS). */
	permissionedGroupTypeName: string;
	/** Full Move type name for EncryptionHistory (resolved from messaging BCS). */
	encryptionHistoryTypeName: string;
	/** Full Move type name for the shared `MessageLog` object (`...::message_log::MessageLog`). */
	messageLogTypeName: string;
	/** PermissionedGroups call layer (needed for removeMembersAndRotateKey). */
	groupsCall: MySoGroupsCall;
	/** Resolves a principal MemoryAccount id for human group creation, or null when absent. */
	resolveMemoryAccountId: (owner: string) => Promise<string | null>;
	/** Wallets that hold MessagingReader. Used when sealing a rotated data key. */
	listReaders?: (groupId: string) => Promise<readonly string[]>;
}

/**
 * Transaction building methods for messaging groups.
 *
 * Methods that involve encryption (group creation, key rotation)
 * return async thunks that are resolved at transaction `build()` time.
 *
 * @example
 * ```ts
 * const tx = new Transaction();
 * tx.add(client.messaging.call.createAndShareGroup({
 *   name: 'My Group',
 *   initialMembers: ['0x...', '0x...'],
 * }));
 * ```
 */
export class MySoMessagingStackCall {
	#packageConfig: MySoMessagingStackPackageConfig;
	// eslint-disable-next-line @typescript-eslint/no-explicit-any -- Call only uses context-independent methods (generateGroupDEK, generateRotationDEK)
	#encryption: EnvelopeEncryption<any>;
	#derive: MySoMessagingStackDerive;
	#permissionedGroupTypeName: string;
	#encryptionHistoryTypeName: string;
	#messageLogTypeName: string;
	#groupsCall: MySoGroupsCall;
	#resolveMemoryAccountId: (owner: string) => Promise<string | null>;
	#listReaders: ((groupId: string) => Promise<readonly string[]>) | undefined;

	constructor(options: MySoMessagingStackCallOptions) {
		this.#packageConfig = options.packageConfig;
		this.#encryption = options.encryption;
		this.#derive = options.derive;
		this.#permissionedGroupTypeName = options.permissionedGroupTypeName;
		this.#encryptionHistoryTypeName = options.encryptionHistoryTypeName;
		this.#messageLogTypeName = options.messageLogTypeName;
		this.#groupsCall = options.groupsCall;
		this.#resolveMemoryAccountId = options.resolveMemoryAccountId;
		this.#listReaders = options.listReaders;
	}

	#createReaders(sender: string | undefined, initialMembers: readonly string[] | undefined): string[] {
		const readers: string[] = [];
		if (sender) readers.push(sender);
		if (initialMembers) readers.push(...initialMembers);
		return readers;
	}

	async #rotationReaders(groupId: string, exclude: readonly string[] = []): Promise<string[]> {
		const listed = this.#listReaders ? await this.#listReaders(groupId) : [];
		const drop = new Set(exclude.map((address) => address.toLowerCase()));
		return listed.filter((address) => !drop.has(address.toLowerCase()));
	}

	async #resolveCreatorMemoryAccountId(
		options: CreateGroupCallOptions,
		sender: string,
	): Promise<string | null> {
		if (options.creatorMemoryAccountId) {
			return options.creatorMemoryAccountId;
		}
		return this.#resolveMemoryAccountId(sender);
	}

	// === Group Creation Functions ===

	/**
	 * Creates a new messaging group with encryption.
	 * The transaction sender automatically becomes the creator with all permissions.
	 *
	 * Internally generates a UUID (if not provided), derives the group ID,
	 * and generates a MyData-encrypted DEK for the group's initial encryption key.
	 *
	 * Returns a tuple of `(PermissionedGroup<Messaging>, EncryptionHistory, MessageLog)`.
	 */
	createGroup(options: CreateGroupCallOptions & { sender: string }) {
		return async (tx: Transaction) => {
			const { uuid, encryptedDek } = await this.#encryption.generateGroupDEK(
				options?.uuid ?? defaultGroupUuid(options.sender, options?.initialMembers),
				this.#createReaders(options.sender, options?.initialMembers),
			);
			const initialMembers = this.#buildAddressVecSet(tx, options?.initialMembers ?? []);
			const groupManagerId = this.#derive.groupManagerId();
			const creatorMemoryAccount = await this.#resolveCreatorMemoryAccountId(
				options,
				options.sender,
			);

			const commonArgs = {
				version: this.#packageConfig.versionId,
				namespace: this.#packageConfig.namespaceId,
				groupManager: groupManagerId,
				blockList: this.#packageConfig.blockListRegistryId,
				name: options.name,
				uuid,
				initialEncryptedDek: Array.from(encryptedDek),
			};

			if (creatorMemoryAccount) {
				return tx.add(
					messaging.createGroup({
						package: this.#packageConfig.latestPackageId,
						arguments: {
							...commonArgs,
							creatorMemoryAccount,
							initialMembers,
						},
					}),
				);
			}

			return tx.add(
				messaging.createWalletGroup({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						...commonArgs,
						initialMembers,
					},
				}),
			);
		};
	}

	/** Seal a group name with the group's version-0 DEK (`enc:v1:0:…`). */
	async #sealGroupName(uuid: string, name: string): Promise<string> {
		const groupId = this.#derive.groupId({ uuid });
		const sealed = await this.#encryption.encrypt({
			uuid,
			data: padGroupName(name),
			keyVersion: 0n,
			aad: groupNameAad(groupId),
		} as Parameters<EnvelopeEncryption<any>['encrypt']>[0]);
		return formatEncryptedGroupName(0n, sealed.nonce, sealed.ciphertext);
	}

	/**
	 * Creates a new messaging group and shares both objects.
	 * The transaction sender automatically becomes the creator with all permissions.
	 *
	 * Internally generates a UUID (if not provided), derives the group ID,
	 * and generates a MyData-encrypted DEK for the group's initial encryption key.
	 */
	createAndShareGroup(options: CreateGroupCallOptions & { sender: string }) {
		return async (tx: Transaction) => {
			const { uuid, encryptedDek } = await this.#encryption.generateGroupDEK(
				options?.uuid ?? defaultGroupUuid(options.sender, options?.initialMembers),
				this.#createReaders(options.sender, options?.initialMembers),
			);
			const groupManagerId = this.#derive.groupManagerId();
			// The plaintext DEK was cached by generateGroupDEK, so this seals locally.
			const name = options.encryptName
				? await this.#sealGroupName(uuid, options.name)
				: options.name;
			const creatorMemoryAccount = await this.#resolveCreatorMemoryAccountId(
				options,
				options.sender,
			);

			const commonArgs = {
				version: this.#packageConfig.versionId,
				namespace: this.#packageConfig.namespaceId,
				groupManager: groupManagerId,
				blockList: this.#packageConfig.blockListRegistryId,
				name,
				uuid,
				initialEncryptedDek: Array.from(encryptedDek),
				initialMembers: options?.initialMembers ?? [],
			};

			// Initial metadata (e.g. `e2ee=mls1`): create, write the data, then share, all in this
			// transaction, so no one ever sees the group without it.
			const groupData = Object.entries(options.groupData ?? {});
			if (groupData.length > 0) {
				const args = { ...commonArgs, initialMembers: this.#buildAddressVecSet(tx, commonArgs.initialMembers) };
				const [group, encryptionHistory, messageLog] = creatorMemoryAccount
					? tx.add(
							messaging.createGroup({
								package: this.#packageConfig.latestPackageId,
								arguments: { ...args, creatorMemoryAccount },
							}),
						)
					: tx.add(
							messaging.createWalletGroup({
								package: this.#packageConfig.latestPackageId,
								arguments: args,
							}),
						);
				for (const [key, value] of groupData) {
					tx.add(
						messaging.insertGroupData({
							package: this.#packageConfig.latestPackageId,
							arguments: { groupManager: groupManagerId, group: group!, key, value },
						}),
					);
				}
				this.shareGroup({ group: group!, encryptionHistory: encryptionHistory!, messageLog: messageLog! })(tx);
				return;
			}

			if (creatorMemoryAccount) {
				return tx.add(
					messaging.createAndShareGroup({
						package: this.#packageConfig.latestPackageId,
						arguments: {
							...commonArgs,
							creatorMemoryAccount,
						},
					}),
				);
			}

			return tx.add(
				messaging.createAndShareWalletGroup({
					package: this.#packageConfig.latestPackageId,
					arguments: commonArgs,
				}),
			);
		};
	}

	/**
	 * Creates a messaging group on behalf of a sub-agent without sharing.
	 * Returns a `(PermissionedGroup<Messaging>, EncryptionHistory, MessageLog)`
	 * tuple result; compose with `shareGroup` after any same-transaction uses
	 * (e.g. `sendAgentPaidMessageDigest` borrowing the created values).
	 */
	createAgentGroup(options: CreateAgentGroupCallOptions & { sender?: string }) {
		return async (tx: Transaction) => {
			const args = await this.#agentGroupArgs(tx, options);
			if (options.e2ee) {
				return tx.add(
					messaging.createAgentGroupWithE2ee({
						package: this.#packageConfig.latestPackageId,
						arguments: { ...args, e2ee: options.e2ee },
					}),
				);
			}
			return tx.add(messaging.createAgentGroup({ package: this.#packageConfig.latestPackageId, arguments: args }));
		};
	}

	/** Arguments shared by the agent group create calls (DEK generated here). */
	async #agentGroupArgs(
		tx: Transaction,
		options: CreateAgentGroupCallOptions & { sender?: string },
	): Promise<messaging.CreateAgentGroupArguments> {
		const { uuid, encryptedDek } = await this.#encryption.generateGroupDEK(
			options?.uuid ??
				(options.room ? undefined : defaultGroupUuid(options.sender, options?.initialMembers)),
			this.#createReaders(options.sender, options?.initialMembers),
		);
		return {
			version: this.#packageConfig.versionId,
			namespace: this.#packageConfig.namespaceId,
			groupManager: this.#derive.groupManagerId(),
			groupLeaver: this.#derive.groupLeaverId(),
			blockList: this.#packageConfig.blockListRegistryId,
			platform: options.platformId,
			memoryConfig: this.#packageConfig.memoryConfigId,
			creatorMemoryAccount: options.creatorMemoryAccountId,
			crossPrincipalPeerAccount: options.crossPrincipalPeerMemoryAccountId,
			name: options.name,
			uuid,
			initialEncryptedDek: Array.from(encryptedDek),
			initialMembers: this.#buildAddressVecSet(tx, options?.initialMembers ?? []),
			roomKind: options.room?.kind ?? null,
			roomTaskId: options.room?.taskId ?? null,
		};
	}

	/**
	 * Creates and shares a messaging group on behalf of a sub-agent.
	 * The transaction sender must be the agent derived address with CAP_MESSAGE_SEND.
	 * With `e2ee`, the flag is written during creation and the group is shared afterwards in
	 * the same transaction.
	 */
	createAgentAndShareGroup(options: CreateAgentGroupCallOptions & { sender?: string }) {
		return async (tx: Transaction) => {
			if (options.e2ee) {
				const args = await this.#agentGroupArgs(tx, options);
				const [group, encryptionHistory, messageLog] = tx.add(
					messaging.createAgentGroupWithE2ee({
						package: this.#packageConfig.latestPackageId,
						arguments: { ...args, e2ee: options.e2ee },
					}),
				);
				this.shareGroup({ group: group!, encryptionHistory: encryptionHistory!, messageLog: messageLog! })(tx);
				return;
			}
			const { uuid, encryptedDek } = await this.#encryption.generateGroupDEK(
				options?.uuid ?? defaultGroupUuid(options.sender, options?.initialMembers),
				this.#createReaders(options.sender, options?.initialMembers),
			);
			return tx.add(
				messaging.createAgentAndShareGroup({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						version: this.#packageConfig.versionId,
						namespace: this.#packageConfig.namespaceId,
						groupManager: this.#derive.groupManagerId(),
						groupLeaver: this.#derive.groupLeaverId(),
						blockList: this.#packageConfig.blockListRegistryId,
						platform: options.platformId,
						memoryConfig: this.#packageConfig.memoryConfigId,
						creatorMemoryAccount: options.creatorMemoryAccountId,
						crossPrincipalPeerAccount: options.crossPrincipalPeerMemoryAccountId,
						name: options.name,
						uuid,
						initialEncryptedDek: Array.from(encryptedDek),
						initialMembers: options?.initialMembers ?? [],
						roomKind: options.room?.kind ?? null,
						roomTaskId: options.room?.taskId ?? null,
					},
				}),
			);
		};
	}

	/**
	 * Shares a PermissionedGroup<Messaging>, its EncryptionHistory, and the group's MessageLog.
	 * Meant to be composed with `createGroup` in the same transaction.
	 *
	 * @example
	 * ```ts
	 * const tx = new Transaction();
	 * const [group, encryptionHistory, messageLog] = tx.add(client.messaging.call.createGroup({ name: 'My Group' }));
	 * tx.add(client.messaging.call.shareGroup({ group, encryptionHistory, messageLog }));
	 * ```
	 */
	shareGroup(options: ShareGroupCallOptions) {
		return (tx: Transaction) => {
			tx.moveCall({
				package: '0x2',
				module: 'transfer',
				function: 'public_share_object',
				typeArguments: [this.#permissionedGroupTypeName],
				arguments: [options.group],
			});
			tx.moveCall({
				package: '0x2',
				module: 'transfer',
				function: 'public_share_object',
				typeArguments: [this.#encryptionHistoryTypeName],
				arguments: [options.encryptionHistory],
			});
			tx.moveCall({
				package: '0x2',
				module: 'transfer',
				function: 'public_share_object',
				typeArguments: [this.#messageLogTypeName],
				arguments: [options.messageLog],
			});
		};
	}

	// === Encryption Functions ===

	/**
	 * Rotates the encryption key for a group.
	 * Requires EncryptionKeyRotator permission.
	 *
	 * Internally fetches the current key version, generates a new DEK
	 * for the next version, and MyData-encrypts it.
	 *
	 * Accepts either explicit `groupId` + `encryptionHistoryId`, or a `uuid`
	 * (which derives both IDs internally).
	 */
	rotateEncryptionKey(options: RotateEncryptionKeyCallOptions) {
		return async (tx: Transaction) => {
			const groupRef = this.#derive.resolveGroupRef(options);
			const { encryptedDek, groupId, encryptionHistoryId } =
				await this.#encryption.generateRotationDEK({
					...options,
					readerAddresses: await this.#rotationReaders(groupRef.groupId),
				});

			return tx.add(
				messaging.rotateEncryptionKey({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						version: this.#packageConfig.versionId,
						encryptionHistory: encryptionHistoryId,
						group: groupId,
						newEncryptedDek: Array.from(encryptedDek),
					},
				}),
			);
		};
	}

	/**
	 * Atomically removes one or more members and rotates the encryption key.
	 *
	 * Composes `removeMember` (from permissioned-groups) for each member and a
	 * single `rotateEncryptionKey` into one PTB so that removed members cannot
	 * decrypt new messages.
	 */
	removeMembersAndRotateKey(options: RemoveMembersAndRotateKeyCallOptions) {
		return async (tx: Transaction) => {
			const { groupId, encryptionHistoryId } = this.#derive.resolveGroupRef(options);

			// 1. Remove each member.
			for (const member of options.members) {
				tx.add(this.#groupsCall.removeMember({ groupId, member }));
			}

			// 2. Generate new DEK and rotate (once).
			const { encryptedDek } = await this.#encryption.generateRotationDEK({
				groupId,
				encryptionHistoryId,
				readerAddresses: await this.#rotationReaders(groupId, options.members),
			});

			tx.add(
				messaging.rotateEncryptionKey({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						version: this.#packageConfig.versionId,
						encryptionHistory: encryptionHistoryId,
						group: groupId,
						newEncryptedDek: Array.from(encryptedDek),
					},
				}),
			);
		};
	}

	// === Group Lifecycle Functions ===

	/**
	 * Permanently archives a messaging group.
	 * Requires `PermissionsAdmin` permission.
	 *
	 * Pauses the group and burns the `UnpauseCap`, making it impossible to unpause.
	 * After this call, `is_paused()` returns `true` on-chain and all mutations are blocked.
	 */
	archiveGroup(options: ArchiveGroupCallOptions) {
		return (tx: Transaction) => {
			return tx.add(
				messaging.archiveGroup({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						version: this.#packageConfig.versionId,
						group: options.groupId,
					},
				}),
			);
		};
	}

	/**
	 * Removes the transaction sender from a messaging group.
	 *
	 * Internally derives the `GroupLeaver` singleton ID from the namespace.
	 * No caller-provided `groupLeaverId` is needed.
	 *
	 * @throws if the caller is not a member, or is the last `PermissionsAdmin`
	 */
	leave(options: LeaveCallOptions) {
		return (tx: Transaction) => {
			const groupLeaverId = this.#derive.groupLeaverId();
			return tx.add(
				messaging.leave({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						groupLeaver: groupLeaverId,
						group: options.groupId,
					},
				}),
			);
		};
	}

	/**
	 * Rejoins a DM the sender left. Only the DM's two people can rejoin, and only
	 * when neither has blocked the other.
	 */
	rejoinDm(options: RejoinDmCallOptions) {
		return (tx: Transaction) =>
			tx.add(
				messaging.rejoinDm({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						version: this.#packageConfig.versionId,
						groupLeaver: this.#derive.groupLeaverId(),
						groupManager: this.#derive.groupManagerId(),
						blockList: this.#packageConfig.blockListRegistryId,
						group: options.groupId,
						peer: options.peer,
					},
				}),
			);
	}

	/**
	 * Sent by an agent before it first acts in a group someone else added it to:
	 * gives its owner read access and limits the agent to agent rights.
	 */
	ensureAgentOversight(options: EnsureAgentOversightCallOptions) {
		return (tx: Transaction) =>
			tx.add(
				messaging.ensureAgentOversight({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						version: this.#packageConfig.versionId,
						groupLeaver: this.#derive.groupLeaverId(),
						blockList: this.#packageConfig.blockListRegistryId,
						platform: options.platformId,
						memoryConfig: this.#packageConfig.memoryConfigId,
						memoryAccount: options.memoryAccountId,
						group: options.groupId,
					},
				}),
			);
	}

	// === Metadata Functions ===

	/**
	 * Sets the group name.
	 * Requires `MetadataAdmin` permission.
	 */
	setGroupName(options: SetGroupNameCallOptions) {
		return (tx: Transaction) => {
			const groupManagerId = this.#derive.groupManagerId();
			return tx.add(
				messaging.setGroupName({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						groupManager: groupManagerId,
						group: options.groupId,
						name: options.name,
					},
				}),
			);
		};
	}

	/**
	 * Inserts a key-value pair into the group's metadata data map.
	 * Requires `MetadataAdmin` permission.
	 */
	insertGroupData(options: InsertGroupDataCallOptions) {
		return (tx: Transaction) => {
			const groupManagerId = this.#derive.groupManagerId();
			return tx.add(
				messaging.insertGroupData({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						groupManager: groupManagerId,
						group: options.groupId,
						key: options.key,
						value: options.value,
					},
				}),
			);
		};
	}

	/**
	 * Removes a key-value pair from the group's metadata data map.
	 * Requires `MetadataAdmin` permission.
	 */
	removeGroupData(options: RemoveGroupDataCallOptions) {
		return (tx: Transaction) => {
			const groupManagerId = this.#derive.groupManagerId();
			return tx.add(
				messaging.removeGroupData({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						groupManager: groupManagerId,
						group: options.groupId,
						key: options.key,
					},
				}),
			);
		};
	}

	// === On-chain paid MYSO escrow (MessageLog shared object) ===

	#resolveGroupAndLog(ref: GroupAndMessageLogRef): { groupId: string; messageLogId: string } {
		const resolved = this.#derive.resolveGroupRef(ref);
		const messageLogId = ref.messageLogId ?? resolved.messageLogId;
		if (!messageLogId) {
			throw new MySoMessagingStackClientError(
				'messageLogId is required when using explicit groupId/encryptionHistoryId without uuid.',
			);
		}
		return { groupId: resolved.groupId, messageLogId };
	}

	/**
	 * Resolves a {@link GroupAndMessageLogArgs} to binding-ready arguments:
	 * same-transaction results pass through as-is; id/uuid refs resolve to the
	 * existing shared-object ids.
	 */
	#resolveGroupAndLogArgs(ref: GroupAndMessageLogArgs): {
		group: string | TransactionArgument;
		log: string | TransactionArgument;
	} {
		if ('group' in ref) {
			return { group: ref.group, log: ref.messageLog };
		}
		const { groupId, messageLogId } = this.#resolveGroupAndLog(ref);
		return { group: groupId, log: messageLogId };
	}

	#byteVec(v: Uint8Array | number[]): number[] {
		return Array.from(v instanceof Uint8Array ? v : v);
	}

	sendPaidMessageDigest(
		options: GroupAndMessageLogArgs & {
			recipient: string;
			/** Coin object ID, or a `TransactionArgument` (e.g. a gas split). */
			payment: string | TransactionArgument;
			escrowAmount: number | bigint;
			dedupeKey: Uint8Array | number[];
			nonce: number | bigint;
		},
	) {
		return (tx: Transaction) => {
			const { group, log } = this.#resolveGroupAndLogArgs(options);
			return tx.add(
				messaging.sendPaidMessageDigest({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						version: this.#packageConfig.versionId,
						config: this.#packageConfig.messagingConfigId,
						group,
						log,
						paidRegistry: this.#derive.paidMessagingRegistryId(),
						socialGraph: this.#packageConfig.socialGraphId,
						blockList: this.#packageConfig.blockListRegistryId,
						groupManager: this.#derive.groupManagerId(),
						recipient: options.recipient,
						payment: options.payment,
						escrowAmount: options.escrowAmount,
						dedupeKey: this.#byteVec(options.dedupeKey),
						nonce: options.nonce,
					},
				}),
			);
		};
	}

	sendAgentPaidMessageDigest(
		options: GroupAndMessageLogArgs & {
			platformId: string;
			memoryAccountId: string;
			recipient: string;
			/** Coin object ID, or a `TransactionArgument` (e.g. a gas split). */
			payment: string | TransactionArgument;
			escrowAmount: number | bigint;
			dedupeKey: Uint8Array | number[];
			nonce: number | bigint;
		},
	) {
		return (tx: Transaction) => {
			const { group, log } = this.#resolveGroupAndLogArgs(options);
			return tx.add(
				messaging.sendAgentPaidMessageDigest({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						version: this.#packageConfig.versionId,
						config: this.#packageConfig.messagingConfigId,
						group,
						log,
						paidRegistry: this.#derive.paidMessagingRegistryId(),
						socialGraph: this.#packageConfig.socialGraphId,
						blockList: this.#packageConfig.blockListRegistryId,
						groupManager: this.#derive.groupManagerId(),
						platform: options.platformId,
						memoryConfig: this.#packageConfig.memoryConfigId,
						memoryAccount: options.memoryAccountId,
						recipient: options.recipient,
						payment: options.payment,
						escrowAmount: options.escrowAmount,
						dedupeKey: this.#byteVec(options.dedupeKey),
						nonce: options.nonce,
					},
				}),
			);
		};
	}

	setPaidMessagingPolicy(options: { enabled: boolean; minCost: number | bigint | null }) {
		return (tx: Transaction) =>
			tx.add(
				paidMessagingPolicy.setPaidMessagingPolicy({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						registry: this.#derive.paidMessagingRegistryId(),
						enabled: options.enabled,
						minCost: options.minCost,
					},
				}),
			);
	}

	replyToPaidMessageClaimCoin(
		options: GroupAndMessageLogRef & {
			paidMsgSeq: number | bigint;
			charCount: number;
			dedupeKey: Uint8Array | number[];
			nonce: number | bigint;
		},
	) {
		return (tx: Transaction) => {
			const { groupId, messageLogId } = this.#resolveGroupAndLog(options);
			return tx.add(
				messaging.replyToPaidMessageClaimCoin({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						version: this.#packageConfig.versionId,
						config: this.#packageConfig.messagingConfigId,
						group: groupId,
						log: messageLogId,
						blockList: this.#packageConfig.blockListRegistryId,
						paidMsgSeq: options.paidMsgSeq,
						charCount: options.charCount,
						dedupeKey: this.#byteVec(options.dedupeKey),
						nonce: options.nonce,
					},
				}),
			);
		};
	}

	replyToPaidMessageClaimSettled(
		options: GroupAndMessageLogRef & {
			paidMsgSeq: number | bigint;
			charCount: number;
			dedupeKey: Uint8Array | number[];
			nonce: number | bigint;
			platformFeeRecipient: string;
		},
	) {
		return (tx: Transaction) => {
			const { groupId, messageLogId } = this.#resolveGroupAndLog(options);
			return tx.add(
				messaging.replyToPaidMessageClaimSettled({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						version: this.#packageConfig.versionId,
						config: this.#packageConfig.messagingConfigId,
						group: groupId,
						log: messageLogId,
						blockList: this.#packageConfig.blockListRegistryId,
						paidMsgSeq: options.paidMsgSeq,
						charCount: options.charCount,
						dedupeKey: this.#byteVec(options.dedupeKey),
						nonce: options.nonce,
						platformFeeRecipient: options.platformFeeRecipient,
						ecosystemTreasury: this.#packageConfig.ecosystemTreasuryId,
					},
				}),
			);
		};
	}

	replyToPaidMessageClaimSettledWithPlatform(
		options: GroupAndMessageLogRef & {
			paidMsgSeq: number | bigint;
			charCount: number;
			dedupeKey: Uint8Array | number[];
			nonce: number | bigint;
			platformId: string;
		},
	) {
		return (tx: Transaction) => {
			const { groupId, messageLogId } = this.#resolveGroupAndLog(options);
			return tx.add(
				messaging.replyToPaidMessageClaimSettledWithPlatform({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						version: this.#packageConfig.versionId,
						config: this.#packageConfig.messagingConfigId,
						group: groupId,
						log: messageLogId,
						blockList: this.#packageConfig.blockListRegistryId,
						paidMsgSeq: options.paidMsgSeq,
						charCount: options.charCount,
						dedupeKey: this.#byteVec(options.dedupeKey),
						nonce: options.nonce,
						platform: options.platformId,
						ecosystemTreasury: this.#packageConfig.ecosystemTreasuryId,
					},
				}),
			);
		};
	}

	refundPaidEscrow(
		options: GroupAndMessageLogRef & {
			paidMsgSeq: number | bigint;
		},
	) {
		return (tx: Transaction) => {
			const { groupId, messageLogId } = this.#resolveGroupAndLog(options);
			return tx.add(
				messaging.refundPaidEscrow({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						version: this.#packageConfig.versionId,
						config: this.#packageConfig.messagingConfigId,
						group: groupId,
						log: messageLogId,
						blockList: this.#packageConfig.blockListRegistryId,
						paidMsgSeq: options.paidMsgSeq,
					},
				}),
			);
		};
	}

	// === Group handle registry (separate from profile usernames) ===

	/**
	 * Registers or replaces the canonical handle for this group in [`GroupHandleRegistry`].
	 * Requires `GroupHandleAdmin`.
	 */
	setGroupHandle(options: SetGroupHandleCallOptions) {
		return (tx: Transaction) => {
			const registryId = this.#derive.groupHandleRegistryId();
			return tx.add(
				messaging.setGroupHandle({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						version: this.#packageConfig.versionId,
						registry: registryId,
						group: options.groupId,
						handle: options.handle,
					},
				}),
			);
		};
	}

	/** Clears this group's handle from the registry. Requires `GroupHandleAdmin`. */
	clearGroupHandle(options: ClearGroupHandleCallOptions) {
		return (tx: Transaction) => {
			const registryId = this.#derive.groupHandleRegistryId();
			return tx.add(
				messaging.clearGroupHandle({
					package: this.#packageConfig.latestPackageId,
					arguments: {
						version: this.#packageConfig.versionId,
						registry: registryId,
						group: options.groupId,
					},
				}),
			);
		};
	}

	// === Private Helpers ===

	/**
	 * Build a VecSet<address> from an array of address strings.
	 * Used by createGroup which still takes VecSet<address>.
	 */
	#buildAddressVecSet(tx: Transaction, members: string[]) {
		if (members.length === 0) {
			return tx.moveCall({
				package: '0x2',
				module: 'vec_set',
				function: 'empty',
				arguments: [],
				typeArguments: ['address'],
			});
		}

		const addressVec = tx.makeMoveVec({
			type: 'address',
			elements: members.map((member) => tx.pure.address(member)),
		});

		return tx.moveCall({
			package: '0x2',
			module: 'vec_set',
			function: 'from_keys',
			arguments: [addressVec],
			typeArguments: ['address'],
		});
	}
}

/**
 * A chat with exactly one other person is that pair's DM and must use {@link dmUuid}
 * (the contract aborts otherwise). Any other chat gets a random uuid.
 */
function defaultGroupUuid(
	sender: string | undefined,
	initialMembers: readonly string[] | undefined,
): string | undefined {
	if (!sender) return undefined;
	const self = sender.toLowerCase();
	const peers = [...new Set((initialMembers ?? []).map((m) => m.toLowerCase()))].filter(
		(m) => m !== self,
	);
	return peers.length === 1 ? dmUuid(sender, peers[0]!) : undefined;
}
