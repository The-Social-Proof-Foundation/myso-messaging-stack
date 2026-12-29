// Copyright (c) Mysten Labs, Inc.
// Copyright (c) The Social Proof Foundation, LLC.
// SPDX-License-Identifier: Apache-2.0

export { MySoMessagingStackClient, mysoMessagingStack } from './client.js';
export {
	createMySoMessagingStackClient,
	createMySoMessagingStackClientAsync,
	type CreateMySoMessagingStackClientOptions,
	type CreateMySoMessagingStackClientAsyncOptions,
} from './factory.js';
export { MySoMessagingStackCall } from './call.js';
export { MySoMessagingStackTransactions } from './transactions.js';
export { MySoMessagingStackView, type MessagingConfigView } from './view.js';
export { MySoMessagingStackDerive, DM_UUID_PREFIX, dmUuid, isDmUuid } from './derive.js';
export { MySoMessagingStackBCS } from './bcs.js';
export { MySoMessagingStackClientError, EncryptionAccessDeniedError } from './error.js';
export {
	generateKemKeypair,
	deriveHybridDek,
	encodeHybridDekBlob,
	decodeHybridDekBlob,
	collectKemMembers,
	MLKEM768_PUBLIC_KEY_LENGTH,
	MLKEM768_SECRET_KEY_LENGTH,
} from './encryption/hybrid-dek.js';
export { ChainKemKeyRegistry } from './kem/registry.js';
export type { ChainKemKeyRegistryOptions, KemKeyRecord } from './kem/registry.js';
export {
	messagingPermissionTypes,
	defaultMemberPermissionTypes,
	metadataKeyType,
	METADATA_SCHEMA_VERSION,
	GROUP_HANDLE_REGISTRY_DERIVATION_KEY,
	KEM_KEY_REGISTRY_DERIVATION_KEY,
	GROUP_LEAVER_DERIVATION_KEY,
	GROUP_MANAGER_DERIVATION_KEY,
	PAID_MESSAGING_REGISTRY_DERIVATION_KEY,
} from './constants.js';
export {
	GENESIS_PACKAGE_IDS,
	GENESIS_MYSO_GROUPS_PACKAGE_CONFIG,
	GENESIS_MYSO_MESSAGING_STACK_PACKAGE_CONFIG,
	GENESIS_MESSAGING_WITNESS_TYPE,
	resolveGenesisMessagingConfig,
	clearGenesisMessagingConfigCache,
	type ResolvedGenesisMessagingConfig,
	type ResolveGenesisMessagingConfigOptions,
} from './genesis.js';
export {
	MessagingGatingClient,
	createMessagingGatingClient,
	type WalletMessagingPolicy,
	type MessagingGatingClientOptions,
} from './gating.js';
export {
	BlockGatingClient,
	createBlockGatingClient,
	BlockedMessagingError,
	type BlockGatingClientOptions,
} from './block-gating.js';
export {
	MessagingSyncManager,
	ReadStateManager,
	encryptReadState,
	decryptReadState,
	createEmptyReadState,
	mergeReadState,
	type UserReadState,
} from './sync/index.js';
export * from './types.js';
export * from './encryption/index.js';
export * from './relayer/index.js';
export * from './storage/index.js';
export * from './http/index.js';
export * from './attachments/index.js';
export * from './recovery/index.js';
export * from './messaging-types.js';
export * from './content/index.js';
export * from './mls/index.js';
export { emojiToStorage, storageToEmoji } from './emoji.js';
export { MIST_PER_MYSO, mistToMyso, mysoToMist } from './coin.js';
export {
	verifyMessageSender,
	buildCanonicalMessage,
	normalizeSharedPostAddress,
	transferIdempotencyKey,
	type VerifyMessageSenderParams,
} from './verification.js';
export * from './payments.js';
export {
	createAgentMessagingClient,
	createPrincipalMessagingClient,
	waitForMembership,
	type AgentMessagingClient,
	type AgentSignerContext,
	type AgentSendMessageOptions,
	type CreateAgentGroupOptions,
	type CreateAgentGroupAndWaitOptions,
	type PrincipalMessagingClient,
	type CreateAgentMessagingClientOptions,
	type CreatePrincipalMessagingClientOptions,
	type AgentMessagingPermission,
	type WaitForMembershipOptions,
	type AgentSendPaidMessageOptions,
	createPrincipalOversightPolicy,
	type PrincipalOversightPolicyOptions,
} from './agent-messaging.js';
export {
	fetchAgentConversations,
	fetchGroupsForAgent,
	type AgentConversation,
	type AgentDiscoveryClientOptions,
} from './agent-discovery.js';
export {
	revokeAgentFromAllGroups,
	type RevokeAgentFromAllGroupsOptions,
} from './agent-lifecycle.js';
export {
	createPaidMessagingClient,
	createPaidMessagingClientWithGating,
	PaidMessagingClient,
	PAID_DM_MIN_REPLY_CHARS,
	PAID_MSG_NO_PLATFORM_FEE_RECIPIENT,
	type PaidMessagingClientOptions,
	type OpenPaidDmOptions,
	type OpenAgentPaidDmOptions,
	type PayDmEscrowOptions,
	type BuildOpenPaidDmOptions,
	type BuildOpenPaidDmResult,
	type BuildPayDmEscrowOptions,
	type BuildReplyAndClaimSettledOptions,
	type BuildReplyAndClaimSettledWithPlatformOptions,
	type ReplyAndClaimSettledOptions,
	type ReplyAndClaimSettledWithPlatformOptions,
	type RefundPaidEscrowOptions,
	type SetPaidPolicyOptions,
} from './paid-messaging.js';
export type {
	ParsedMessagingNamespace,
	ParsedMessaging,
	ParsedMessagingSender,
	ParsedMessagingReader,
	ParsedMessagingEditor,
	ParsedMessagingDeleter,
	ParsedEncryptionHistory,
	ParsedEncryptionHistoryCreated,
	ParsedEncryptionKeyRotated,
	ParsedEncryptionKeyRotator,
	ParsedEncryptionHistoryTag,
	ParsedPermissionedGroupTag,
	ParsedGroupHandleAdmin,
	ParsedMetadataAdmin,
	ParsedMetadata,
	ParsedMetadataKey,
	ParsedGroupManager,
	ParsedGroupLeaver,
} from './bcs.js';

export * from './anchors.js';
export * from './public-groups.js';
export * from './room-evidence.js';

export * from './room-history.js';
export {
	MULTISIG_PUBLIC_KEY_HEX,
	multisigMemberRawSignature,
	parseSingleMemberMultisig,
	verifyMultisigEd25519Member,
	verifyMultisigKeyMember,
	verifyMultisigStoredKey,
} from './multisig.js';
export type { MultisigMemberSignature } from './multisig.js';
