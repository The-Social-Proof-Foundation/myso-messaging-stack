// Copyright (c) The Social Proof Foundation, LLC.
// SPDX-License-Identifier: Apache-2.0

/**
 * Public groups: open-join groups whose messages are plain text, signed with ML-DSA-65.
 *
 * - {@link PublicGroupsCall}: transactions (create, join, leave, moderation, settings).
 * - {@link PublicGroupsRelayer}: the relayer's public routes. Reads need no signer; posting,
 *   deleting, reporting and uploads are signed.
 * - {@link canonicalV3} / {@link signPublicMessage} / {@link verifyPublicMessage}: the signed
 *   payload. It must match the relayer's `handlers::public_groups::canonical_v3` byte for byte.
 *
 * There is no classical fallback: a zkLogin session (or any non-ML-DSA-65 key) can read and
 * join, but {@link signPublicMessage} throws {@link PqSignatureRequiredError} until the account's
 * ML-DSA-65 phrase key is available.
 */

import { blake2b } from '@noble/hashes/blake2.js';
import type { Signer } from '@socialproof/myso/cryptography';
import { parseSerializedSignature } from '@socialproof/myso/cryptography';
import { MultiSigPublicKey } from '@socialproof/myso/multisig';
import { Transaction } from '@socialproof/myso/transactions';
import { fromBase64, normalizeMySoAddress, toBase64, toHex } from '@socialproof/myso/utils';
import { publicKeyFromRawBytes } from '@socialproof/myso/verify';

import * as messaging from './contracts/messaging/messaging.js';
import * as publicGroup from './contracts/messaging/public_group.js';
import type { MySoMessagingStackDerive } from './derive.js';
import { parseSingleMemberMultisig } from './multisig.js';
import { createBodyAuth, createWalletHeaderAuth } from './relayer/auth-headers.js';
import type { MySoMessagingStackPackageConfig } from './types.js';

// === Constants (mirror `messaging::public_group` and the relayer) ===

export const PUBLIC_SIGNATURE_VERSION = 3;
export const PUBLIC_JOIN_MODE_OPEN = 0;
export const PUBLIC_JOIN_MODE_CLOSED = 2;
export const PUBLIC_POSTING_ALL_MEMBERS = 0;
export const PUBLIC_POSTING_ADMINS_ONLY = 1;
export const PUBLIC_PERMANENT_BAN = 0;
export const PUBLIC_MAX_TEXT_CHARS = 4000;
export const PUBLIC_MAX_MENTIONS = 5;
export const PUBLIC_MAX_ATTACHMENTS = 4;
/** Group metadata keys the relayer mirrors for discovery and posting rules. */
export const PUBLIC_GROUP_DATA_KEYS = {
	avatarUrl: 'avatar_url',
	rules: 'rules',
	/** Comma-separated domains new accounts may link to. */
	linkAllowlist: 'link_allowlist',
} as const;

const CANONICAL_PREFIX = 'myso-public-msg:v3';
const MLDSA65_FLAG = 0x07;

export type PublicMessageKind = 'text' | 'post' | 'poll';
export type PublicReportReason = 'spam' | 'harassment' | 'scam' | 'illegal' | 'other';
export type PublicDiscoverySort = 'trending' | 'members' | 'new';

// === Errors ===

/** The signer can't produce an ML-DSA-65 signature (zkLogin session, classical key). */
export class PqSignatureRequiredError extends Error {
	constructor(scheme: string) {
		super(
			`Public-group messages must be signed with an ML-DSA-65 key (got ${scheme}); recover the phrase key to post`,
		);
		this.name = 'PqSignatureRequiredError';
	}
}

/** A non-2xx relayer response. `retryAfterSecs` is set for 429s (rate limits, slow mode). */
export class PublicGroupsError extends Error {
	readonly status: number;
	readonly code: string | undefined;
	readonly retryAfterSecs: number | undefined;

	constructor(status: number, message: string, code?: string, retryAfterSecs?: number) {
		super(message);
		this.name = 'PublicGroupsError';
		this.status = status;
		this.code = code;
		this.retryAfterSecs = retryAfterSecs;
	}
}

// === Types ===

export interface PublicAttachmentRef {
	id: string;
	mimeType: string;
	size: number;
	/** Hex blake2b-256 of the file bytes. */
	hash: string;
}

export interface PublicGroup {
	groupId: string;
	name: string;
	handle: string | null;
	avatarUrl: string | null;
	rules: string | null;
	creator: string;
	joinOpen: boolean;
	slowModeSecs: number;
	announcementsOnly: boolean;
	memberCap: number;
	memberCount: number;
	/** Creator, admins and moderators. */
	staff: string[];
	/** The moderators among `staff`; the others are admins. */
	moderators: string[];
	latestOrder: number;
	lastMessageAt: string | null;
	createdAt: string;
}

export interface PublicMessage {
	id: string;
	groupId: string;
	order: number;
	sender: string;
	kind: PublicMessageKind;
	/** `null` when deleted or hidden pending review. */
	text: string | null;
	sharedPostAddress: string | null;
	replyTo: string | null;
	mentions: string[];
	attachments: PublicAttachmentRef[];
	nonce: string;
	clientCreatedAtMs: number;
	createdAt: string;
	/** Hex `blake2b256(0x07 || public key)`. */
	keyId: string;
	deleted: boolean;
	hidden: boolean;
}

export interface PublicMessageSignature {
	messageId: string;
	groupId: string;
	sender: string;
	signatureVersion: number;
	canonical: string;
	scheme: string;
	publicKey: Uint8Array;
	signature: Uint8Array;
	/** Social accounts: BCS `MultiSigPublicKey` and the signing member's index. */
	multisigPublicKey: Uint8Array | null;
	memberIndex: number | null;
}

/** One wallet's standing in a public group. */
export interface PublicMembership {
	member: boolean;
	canPost: boolean;
	/** Joined but muted on chain. */
	muted: boolean;
	staff: boolean;
	/** Can appoint moderators and change settings. */
	admin: boolean;
	moderator: boolean;
	canDelete: boolean;
}

export interface PublicReportResult {
	recorded: boolean;
	messageHidden: boolean;
	groupHidden: boolean;
}

// === Canonical payload ===

/** `0x` + 64 lowercase hex, left-padded (the relayer's address form). */
export function normalizePublicAddress(raw: string): string {
	let hex = raw.trim();
	if (hex.startsWith('0x') || hex.startsWith('0X')) hex = hex.slice(2);
	if (!hex || hex.length > 64 || !/^[0-9a-fA-F]+$/.test(hex)) {
		throw new Error(`invalid address: ${raw}`);
	}
	return `0x${hex.toLowerCase().padStart(64, '0')}`;
}

/** Lowercase full addresses, sorted and deduplicated, as the relayer stores and signs them. */
export function normalizeMentions(mentions: readonly string[]): string[] {
	return [...new Set(mentions.map(normalizePublicAddress))].sort();
}

function blake2b256Hex(bytes: Uint8Array): string {
	return toHex(blake2b(bytes, { dkLen: 32 }));
}

export interface PublicCanonicalFields {
	groupId: string;
	kind: PublicMessageKind;
	text: string;
	sharedPostAddress?: string | null;
	replyTo?: string | null;
	/** Already normalized ({@link normalizeMentions}). */
	mentions?: readonly string[];
	attachments?: readonly PublicAttachmentRef[];
	nonce: string;
	createdAtMs: number;
}

/**
 * `myso-public-msg:v3:{group_id}:{kind}:{blake2b256(text) hex}:{shared_post_address}:
 * {reply_to}:{mentions}:{attachments}:{nonce}:{created_at_ms}`.
 */
export function canonicalV3(fields: PublicCanonicalFields): string {
	const attachments = (fields.attachments ?? [])
		.map((a) => `${a.id};${a.mimeType};${a.size};${a.hash}`)
		.join(',');
	return [
		CANONICAL_PREFIX,
		fields.groupId.toLowerCase(),
		fields.kind,
		blake2b256Hex(new TextEncoder().encode(fields.text)),
		fields.sharedPostAddress ?? '',
		fields.replyTo ?? '',
		(fields.mentions ?? []).join(','),
		attachments,
		fields.nonce,
		String(fields.createdAtMs),
	].join(':');
}

/**
 * Signs the canonical payload and returns the raw ML-DSA-65 signature (base64). Social accounts
 * sign with their ML-DSA-65 phrase member; anything else throws {@link PqSignatureRequiredError}.
 */
export async function signPublicMessage(
	signer: Signer,
	fields: PublicCanonicalFields,
): Promise<string> {
	const bytes = new TextEncoder().encode(canonicalV3(fields));
	const { signature } = await signer.signPersonalMessage(bytes);
	const parsed = parseSerializedSignature(signature);
	if (parsed.signatureScheme === 'MultiSig') {
		const member = parseSingleMemberMultisig(signature);
		if (member.scheme !== 'MLDSA65') throw new PqSignatureRequiredError(member.scheme);
		return toBase64(member.signature);
	}
	if (parsed.signatureScheme !== 'MLDSA65' || !parsed.signature) {
		throw new PqSignatureRequiredError(parsed.signatureScheme);
	}
	return toBase64(parsed.signature);
}

/** Whether `signer` will produce an ML-DSA-65 signature, without asking it to sign anything. */
export function canSignPublicMessages(signer: Signer): boolean {
	try {
		const key = signer.getPublicKey();
		if (key.flag() === MLDSA65_FLAG) return true;
		if (key instanceof MultiSigPublicKey) {
			return key.getPublicKeys().some((m) => m.publicKey.flag() === MLDSA65_FLAG);
		}
		return false;
	} catch {
		return false;
	}
}

function sameAddress(a: string, b: string): boolean {
	try {
		return normalizeMySoAddress(a) === normalizeMySoAddress(b);
	} catch {
		return false;
	}
}

/**
 * Checks a public message against its stored signature: the canonical payload rebuilt from the
 * message must equal what was signed, the ML-DSA-65 signature must verify, and the key must
 * belong to the sender (its own address, or a weighted member of the sender's multisig).
 */
export async function verifyPublicMessage(
	message: PublicMessage,
	signature: PublicMessageSignature,
): Promise<boolean> {
	try {
		if (message.text === null || signature.signatureVersion !== PUBLIC_SIGNATURE_VERSION)
			return false;
		if (signature.messageId !== message.id || !sameAddress(signature.sender, message.sender))
			return false;
		const canonical = canonicalV3({
			groupId: message.groupId,
			kind: message.kind,
			text: message.text,
			sharedPostAddress: message.sharedPostAddress,
			replyTo: message.replyTo,
			mentions: message.mentions,
			attachments: message.attachments,
			nonce: message.nonce,
			createdAtMs: message.clientCreatedAtMs,
		});
		if (canonical !== signature.canonical) return false;
		const key = publicKeyFromRawBytes('MLDSA65', signature.publicKey);
		if (signature.multisigPublicKey) {
			const multisig = new MultiSigPublicKey(signature.multisigPublicKey);
			if (!sameAddress(multisig.toMySoAddress(), message.sender)) return false;
			const member = multisig.getPublicKeys()[signature.memberIndex ?? -1];
			if (!member || member.weight < multisig.getThreshold()) return false;
			if (member.publicKey.flag() !== MLDSA65_FLAG) return false;
			const a = member.publicKey.toRawBytes();
			if (
				a.length !== signature.publicKey.length ||
				a.some((v, i) => v !== signature.publicKey[i])
			) {
				return false;
			}
		} else if (!sameAddress(key.toMySoAddress(), message.sender)) {
			return false;
		}
		return await key.verifyPersonalMessage(
			new TextEncoder().encode(canonical),
			signature.signature,
		);
	} catch {
		return false;
	}
}

// === Transactions ===

export interface PublicGroupsCallOptions {
	packageConfig: MySoMessagingStackPackageConfig;
	derive: MySoMessagingStackDerive;
	/** `PermissionedGroup<Messaging>` type name, for sharing the new group. */
	permissionedGroupTypeName: string;
	resolveMemoryAccountId: (owner: string) => Promise<string | null>;
}

export interface CreatePublicGroupOptions {
	/** Transaction sender: the creator (needs a MemoryAccount; agents can't create groups). */
	sender: string;
	name: string;
	/** Set on the group in the same transaction. */
	handle?: string;
	uuid?: string;
	creatorMemoryAccountId?: string;
	/** Initial `avatar_url`, `rules`, `link_allowlist`… */
	groupData?: Record<string, string>;
}

type GroupArg = { groupId: string };

/** Transaction thunks for `messaging::public_group`. Add them with `tx.add(...)`. */
export class PublicGroupsCall {
	#config: MySoMessagingStackPackageConfig;
	#derive: MySoMessagingStackDerive;
	#groupTypeName: string;
	#resolveMemoryAccountId: (owner: string) => Promise<string | null>;

	constructor(options: PublicGroupsCallOptions) {
		this.#config = options.packageConfig;
		this.#derive = options.derive;
		this.#groupTypeName = options.permissionedGroupTypeName;
		this.#resolveMemoryAccountId = options.resolveMemoryAccountId;
	}

	get #pkg(): string {
		return this.#config.latestPackageId;
	}

	/** The group id a `uuid` derives to (known before the transaction runs). */
	groupIdFor(uuid: string): string {
		return this.#derive.groupId({ uuid });
	}

	/**
	 * Creates a public group, sets its handle and data, and shares it, all in one transaction.
	 * Returns the uuid; the group id is {@link groupIdFor}(uuid).
	 */
	create(options: CreatePublicGroupOptions & { uuid: string }) {
		return async (tx: Transaction) => {
			const memoryAccount =
				options.creatorMemoryAccountId ?? (await this.#resolveMemoryAccountId(options.sender));
			if (!memoryAccount) {
				throw new Error(`No MemoryAccount for ${options.sender}: create a profile first`);
			}
			const groupManager = this.#derive.groupManagerId();
			const group = tx.add(
				publicGroup.createPublicGroup({
					package: this.#pkg,
					arguments: {
						version: this.#config.versionId,
						namespace: this.#config.namespaceId,
						groupManager,
						creatorMemoryAccount: memoryAccount,
						name: options.name,
						uuid: options.uuid,
					},
				}),
			);
			if (options.handle) {
				tx.add(
					messaging.setGroupHandle({
						package: this.#pkg,
						arguments: {
							version: this.#config.versionId,
							registry: this.#derive.groupHandleRegistryId(),
							group,
							handle: options.handle,
						},
					}),
				);
			}
			for (const [key, value] of Object.entries(options.groupData ?? {})) {
				tx.add(
					messaging.insertGroupData({
						package: this.#pkg,
						arguments: { groupManager, group, key, value },
					}),
				);
			}
			tx.moveCall({
				package: '0x2',
				module: 'transfer',
				function: 'public_share_object',
				typeArguments: [this.#groupTypeName],
				arguments: [group],
			});
		};
	}

	join({ groupId }: GroupArg) {
		return publicGroup.joinPublicGroup({
			package: this.#pkg,
			arguments: {
				version: this.#config.versionId,
				groupLeaver: this.#derive.groupLeaverId(),
				groupManager: this.#derive.groupManagerId(),
				group: groupId,
			},
		});
	}

	leave({ groupId }: GroupArg) {
		return publicGroup.leavePublicGroup({
			package: this.#pkg,
			arguments: {
				version: this.#config.versionId,
				groupLeaver: this.#derive.groupLeaverId(),
				groupManager: this.#derive.groupManagerId(),
				group: groupId,
			},
		});
	}

	/** `untilMs` = {@link PUBLIC_PERMANENT_BAN} (0) for a permanent ban. */
	ban({ groupId, member, untilMs }: GroupArg & { member: string; untilMs: number | bigint }) {
		return publicGroup.banMember({
			package: this.#pkg,
			arguments: {
				version: this.#config.versionId,
				groupLeaver: this.#derive.groupLeaverId(),
				groupManager: this.#derive.groupManagerId(),
				group: groupId,
				member,
				untilMs,
			},
		});
	}

	unban({ groupId, member }: GroupArg & { member: string }) {
		return publicGroup.unbanMember({
			package: this.#pkg,
			arguments: {
				version: this.#config.versionId,
				groupManager: this.#derive.groupManagerId(),
				group: groupId,
				member,
			},
		});
	}

	setMuted({ groupId, member, muted }: GroupArg & { member: string; muted: boolean }) {
		return publicGroup.setMemberMuted({
			package: this.#pkg,
			arguments: {
				version: this.#config.versionId,
				groupLeaver: this.#derive.groupLeaverId(),
				groupManager: this.#derive.groupManagerId(),
				group: groupId,
				member,
				muted,
			},
		});
	}

	setModerator({
		groupId,
		member,
		isModerator,
	}: GroupArg & { member: string; isModerator: boolean }) {
		return publicGroup.setModerator({
			package: this.#pkg,
			arguments: {
				version: this.#config.versionId,
				groupLeaver: this.#derive.groupLeaverId(),
				groupManager: this.#derive.groupManagerId(),
				group: groupId,
				member,
				isModerator,
			},
		});
	}

	#admin() {
		return { version: this.#config.versionId, groupManager: this.#derive.groupManagerId() };
	}

	/** {@link PUBLIC_JOIN_MODE_OPEN} or {@link PUBLIC_JOIN_MODE_CLOSED}. */
	setJoinMode({ groupId, joinMode }: GroupArg & { joinMode: number }) {
		return publicGroup.setJoinMode({
			package: this.#pkg,
			arguments: { ...this.#admin(), group: groupId, joinMode },
		});
	}

	setSlowMode({ groupId, slowModeSecs }: GroupArg & { slowModeSecs: number }) {
		return publicGroup.setSlowMode({
			package: this.#pkg,
			arguments: { ...this.#admin(), group: groupId, slowModeSecs },
		});
	}

	/** {@link PUBLIC_POSTING_ALL_MEMBERS} or {@link PUBLIC_POSTING_ADMINS_ONLY}. */
	setPostingMode({ groupId, postingMode }: GroupArg & { postingMode: number }) {
		return publicGroup.setPostingMode({
			package: this.#pkg,
			arguments: { ...this.#admin(), group: groupId, postingMode },
		});
	}

	/** 0 = unlimited. */
	setMemberCap({ groupId, memberCap }: GroupArg & { memberCap: number | bigint }) {
		return publicGroup.setMemberCap({
			package: this.#pkg,
			arguments: { ...this.#admin(), group: groupId, memberCap },
		});
	}

	/** Sets a mirrored metadata key ({@link PUBLIC_GROUP_DATA_KEYS}); needs `MetadataAdmin`. */
	setGroupData({ groupId, key, value }: GroupArg & { key: string; value: string }) {
		return messaging.insertGroupData({
			package: this.#pkg,
			arguments: { groupManager: this.#derive.groupManagerId(), group: groupId, key, value },
		});
	}
}

/** Ready-to-sign transactions for {@link PublicGroupsCall}. */
export class PublicGroupsTransactions {
	#call: PublicGroupsCall;

	constructor(call: PublicGroupsCall) {
		this.#call = call;
	}

	/** Creates, configures and shares a public group. Returns the transaction and new group id. */
	create(options: CreatePublicGroupOptions & { transaction?: Transaction }): {
		transaction: Transaction;
		groupId: string;
		uuid: string;
	} {
		const uuid = options.uuid ?? crypto.randomUUID();
		const transaction = options.transaction ?? new Transaction();
		transaction.add(this.#call.create({ ...options, uuid }));
		return { transaction, groupId: this.#call.groupIdFor(uuid), uuid };
	}

	join({ transaction = new Transaction(), ...options }: GroupArg & { transaction?: Transaction }) {
		transaction.add(this.#call.join(options));
		return transaction;
	}

	leave({ transaction = new Transaction(), ...options }: GroupArg & { transaction?: Transaction }) {
		transaction.add(this.#call.leave(options));
		return transaction;
	}
}

// === Relayer ===

interface WireAttachment {
	id: string;
	mime_type: string;
	size: number;
	hash: string;
}

interface WireMessage {
	id: string;
	group_id: string;
	order: number;
	sender: string;
	kind: PublicMessageKind;
	text: string | null;
	shared_post_address: string | null;
	reply_to: string | null;
	mentions: string[];
	attachments: WireAttachment[];
	nonce: string;
	client_created_at_ms: number;
	created_at: string;
	key_id: string;
	deleted: boolean;
	hidden: boolean;
}

interface WireGroup {
	group_id: string;
	name: string;
	handle: string | null;
	avatar_url: string | null;
	rules: string | null;
	creator: string;
	join_open: boolean;
	slow_mode_secs: number;
	announcements_only: boolean;
	member_cap: number;
	member_count: number;
	staff: string[];
	moderators: string[];
	latest_order: number;
	last_message_at: string | null;
	created_at: string;
}

function fromWireAttachment(a: WireAttachment): PublicAttachmentRef {
	return { id: a.id, mimeType: a.mime_type, size: a.size, hash: a.hash };
}

export function fromWirePublicMessage(m: WireMessage): PublicMessage {
	return {
		id: m.id,
		groupId: m.group_id,
		order: m.order,
		sender: m.sender,
		kind: m.kind,
		text: m.text,
		sharedPostAddress: m.shared_post_address,
		replyTo: m.reply_to,
		mentions: m.mentions,
		attachments: (m.attachments ?? []).map(fromWireAttachment),
		nonce: m.nonce,
		clientCreatedAtMs: m.client_created_at_ms,
		createdAt: m.created_at,
		keyId: m.key_id,
		deleted: m.deleted,
		hidden: m.hidden,
	};
}

function fromWireGroup(g: WireGroup): PublicGroup {
	return {
		groupId: g.group_id,
		name: g.name,
		handle: g.handle,
		avatarUrl: g.avatar_url,
		rules: g.rules,
		creator: g.creator,
		joinOpen: g.join_open,
		slowModeSecs: g.slow_mode_secs,
		announcementsOnly: g.announcements_only,
		memberCap: g.member_cap,
		memberCount: g.member_count,
		staff: g.staff,
		moderators: g.moderators ?? [],
		latestOrder: g.latest_order,
		lastMessageAt: g.last_message_at,
		createdAt: g.created_at,
	};
}

/** Live-feed callbacks for {@link PublicGroupsRelayer.subscribe}. */
export interface PublicFeedHandlers {
	onMessage?: (message: PublicMessage) => void;
	/** Deleted, or hidden pending review: replace the content. */
	onWithheld?: (message: PublicMessage) => void;
	/** A hidden message a review restored. */
	onRestored?: (message: PublicMessage) => void;
	/** The relayer dropped this reader for falling behind: refetch history after `afterOrder`. */
	onResync?: (afterOrder: number) => void;
	onClose?: () => void;
}

export interface PublicGroupsRelayerOptions {
	relayerUrl: string;
	fetch?: typeof fetch;
	/** WebSocket constructor (defaults to the global one). */
	WebSocket?: typeof WebSocket;
}

export interface SendPublicMessageOptions {
	signer: Signer;
	groupId: string;
	text: string;
	kind?: PublicMessageKind;
	sharedPostAddress?: string;
	replyTo?: string;
	mentions?: readonly string[];
	attachments?: readonly PublicAttachmentRef[];
	/** Reuse to retry the same post idempotently. Default: random 32 hex. */
	nonce?: string;
}

function randomNonce(): string {
	return toHex(crypto.getRandomValues(new Uint8Array(16)));
}

/** Client for the relayer's `/v1/public-*` routes. */
export class PublicGroupsRelayer {
	#base: string;
	#fetch: typeof fetch;
	#WebSocket: typeof WebSocket | undefined;

	constructor(options: PublicGroupsRelayerOptions) {
		this.#base = options.relayerUrl.replace(/\/+$/, '');
		this.#fetch = options.fetch ?? globalThis.fetch.bind(globalThis);
		this.#WebSocket = options.WebSocket ?? globalThis.WebSocket;
	}

	async #json<T>(path: string, init?: RequestInit): Promise<T> {
		const response = await this.#fetch(`${this.#base}${path}`, init);
		const text = await response.text();
		const body = text ? (JSON.parse(text) as Record<string, unknown>) : {};
		if (!response.ok) {
			const retryAfter = response.headers.get('retry-after');
			throw new PublicGroupsError(
				response.status,
				typeof body.error === 'string' ? body.error : `relayer returned ${response.status}`,
				typeof body.code === 'string' ? body.code : undefined,
				retryAfter ? Number(retryAfter) : undefined,
			);
		}
		return body as T;
	}

	async #signedPost<T>(
		signer: Signer,
		path: string,
		groupId: string,
		payload: Record<string, unknown>,
	): Promise<T> {
		const { body, headers } = await createBodyAuth(signer, { group_id: groupId, ...payload });
		return this.#json<T>(path, {
			method: 'POST',
			headers: { 'content-type': 'application/json', ...headers },
			body: JSON.stringify(body),
		});
	}

	// --- Reads (no signer) ---

	async listGroups(
		options: { query?: string; sort?: PublicDiscoverySort; cursor?: number; limit?: number } = {},
	): Promise<{ groups: PublicGroup[]; nextCursor: number | null }> {
		const params = new URLSearchParams();
		if (options.query) params.set('query', options.query);
		if (options.sort) params.set('sort', options.sort);
		if (options.cursor !== undefined) params.set('cursor', String(options.cursor));
		if (options.limit !== undefined) params.set('limit', String(options.limit));
		const wire = await this.#json<{ groups: WireGroup[]; next_cursor: number | null }>(
			`/v1/public-groups?${params}`,
		);
		return { groups: wire.groups.map(fromWireGroup), nextCursor: wire.next_cursor };
	}

	async getGroup(groupId: string): Promise<PublicGroup> {
		return fromWireGroup(await this.#json<WireGroup>(`/v1/public-groups/${groupId}`));
	}

	async getGroupByHandle(handle: string): Promise<PublicGroup> {
		const h = encodeURIComponent(handle.replace(/^@/, ''));
		return fromWireGroup(await this.#json<WireGroup>(`/v1/public-groups/by-handle/${h}`));
	}

	/** Newest page by default; older with `beforeOrder`, newer with `afterOrder`. Ascending. */
	async getMessages(
		groupId: string,
		options: { beforeOrder?: number; afterOrder?: number; limit?: number } = {},
	): Promise<{ messages: PublicMessage[]; hasMore: boolean }> {
		const params = new URLSearchParams();
		if (options.beforeOrder !== undefined) params.set('before_order', String(options.beforeOrder));
		if (options.afterOrder !== undefined) params.set('after_order', String(options.afterOrder));
		if (options.limit !== undefined) params.set('limit', String(options.limit));
		const wire = await this.#json<{ messages: WireMessage[]; has_more: boolean }>(
			`/v1/public-groups/${groupId}/messages?${params}`,
		);
		return { messages: wire.messages.map(fromWirePublicMessage), hasMore: wire.has_more };
	}

	async getMembers(
		groupId: string,
		options: { cursor?: string; limit?: number; role?: 'staff' } = {},
	): Promise<{ members: string[]; nextCursor: string | null }> {
		const params = new URLSearchParams();
		if (options.cursor) params.set('cursor', options.cursor);
		if (options.limit !== undefined) params.set('limit', String(options.limit));
		if (options.role) params.set('role', options.role);
		const wire = await this.#json<{ members: string[]; next_cursor: string | null }>(
			`/v1/public-groups/${groupId}/members?${params}`,
		);
		return { members: wire.members, nextCursor: wire.next_cursor };
	}

	async getMembership(groupId: string, address: string): Promise<PublicMembership> {
		const w = await this.#json<{
			member: boolean;
			can_post: boolean;
			muted: boolean;
			staff: boolean;
			admin: boolean;
			moderator: boolean;
			can_delete: boolean;
		}>(`/v1/public-groups/${groupId}/members/${address}`);
		return {
			member: w.member,
			canPost: w.can_post,
			muted: w.muted,
			staff: w.staff,
			admin: w.admin,
			moderator: w.moderator,
			canDelete: w.can_delete,
		};
	}

	/**
	 * Unread messages after `afterOrder` that mention `address` or reply to one of its
	 * messages, counted up to 100. For members whose notifications are mentions-only.
	 */
	async getAddressedCount(groupId: string, address: string, afterOrder: number): Promise<number> {
		return (
			await this.#json<{ count: number }>(
				`/v1/public-groups/${groupId}/addressed/${address}?after_order=${afterOrder}`,
			)
		).count;
	}

	async getOnlineCount(groupId: string): Promise<number> {
		return (await this.#json<{ online: number }>(`/v1/public-groups/${groupId}/online-count`))
			.online;
	}

	async getSignature(messageId: string): Promise<PublicMessageSignature> {
		const w = await this.#json<{
			message_id: string;
			group_id: string;
			sender: string;
			signature_version: number;
			canonical: string;
			scheme: string;
			public_key: string;
			signature: string;
			multisig_public_key: string | null;
			member_index: number | null;
		}>(`/v1/public-messages/${messageId}/signature`);
		return {
			messageId: w.message_id,
			groupId: w.group_id,
			sender: w.sender,
			signatureVersion: w.signature_version,
			canonical: w.canonical,
			scheme: w.scheme,
			publicKey: fromBase64(w.public_key),
			signature: fromBase64(w.signature),
			multisigPublicKey: w.multisig_public_key ? fromBase64(w.multisig_public_key) : null,
			memberIndex: w.member_index,
		};
	}

	/** Fetches the signature and checks it ({@link verifyPublicMessage}). */
	async verify(message: PublicMessage): Promise<boolean> {
		return verifyPublicMessage(message, await this.getSignature(message.id));
	}

	attachmentUrl(attachmentId: string): string {
		return `${this.#base}/v1/public-attachments/${attachmentId}`;
	}

	/** Public groups `signer` has joined, most recently active first. */
	async listJoinedGroups(signer: Signer): Promise<PublicGroup[]> {
		const headers = await createWalletHeaderAuth(signer);
		const wire = await this.#json<WireGroup[]>('/v1/users/public-groups', { headers });
		return wire.map(fromWireGroup);
	}

	// --- Signed writes ---

	async uploadAttachment(options: {
		signer: Signer;
		groupId: string;
		mimeType: string;
		data: Uint8Array;
	}): Promise<PublicAttachmentRef> {
		const wire = await this.#signedPost<WireAttachment>(
			options.signer,
			'/v1/public-attachments',
			options.groupId,
			{
				mime_type: options.mimeType,
				data: toBase64(options.data),
			},
		);
		return fromWireAttachment(wire);
	}

	/** Signs (ML-DSA-65) and posts. Throws {@link PqSignatureRequiredError} for other keys. */
	async sendMessage(options: SendPublicMessageOptions): Promise<PublicMessage> {
		const kind = options.kind ?? 'text';
		const mentions = normalizeMentions(options.mentions ?? []);
		const sharedPostAddress = options.sharedPostAddress
			? normalizePublicAddress(options.sharedPostAddress)
			: undefined;
		const nonce = (options.nonce ?? randomNonce()).toLowerCase();
		const createdAtMs = Date.now();
		const attachments = options.attachments ?? [];
		const messageSignature = await signPublicMessage(options.signer, {
			groupId: options.groupId,
			kind,
			text: options.text,
			sharedPostAddress,
			replyTo: options.replyTo,
			mentions,
			attachments,
			nonce,
			createdAtMs,
		});
		const wire = await this.#signedPost<WireMessage>(
			options.signer,
			'/v1/public-messages',
			options.groupId,
			{
				kind,
				text: options.text,
				...(sharedPostAddress ? { shared_post_address: sharedPostAddress } : {}),
				...(options.replyTo ? { reply_to: options.replyTo } : {}),
				mentions,
				attachments: attachments.map((a) => a.id),
				nonce,
				created_at_ms: createdAtMs,
				message_signature: messageSignature,
				signature_version: PUBLIC_SIGNATURE_VERSION,
			},
		);
		return fromWirePublicMessage(wire);
	}

	/** The author, staff or a `MessagingDeleter` holder. */
	async deleteMessage(options: {
		signer: Signer;
		groupId: string;
		messageId: string;
	}): Promise<PublicMessage> {
		const wire = await this.#signedPost<WireMessage>(
			options.signer,
			'/v1/public-messages/delete',
			options.groupId,
			{
				message_id: options.messageId,
			},
		);
		return fromWirePublicMessage(wire);
	}

	/** Reports a message, or the group itself when `messageId` is omitted. Members only. */
	async report(options: {
		signer: Signer;
		groupId: string;
		messageId?: string;
		reason: PublicReportReason;
		note?: string;
	}): Promise<PublicReportResult> {
		const wire = await this.#signedPost<{
			recorded: boolean;
			message_hidden: boolean;
			group_hidden: boolean;
		}>(options.signer, '/v1/public-messages/report', options.groupId, {
			...(options.messageId ? { message_id: options.messageId } : {}),
			reason: options.reason,
			...(options.note ? { note: options.note } : {}),
		});
		return {
			recorded: wire.recorded,
			messageHidden: wire.message_hidden,
			groupHidden: wire.group_hidden,
		};
	}

	// --- Live feed ---

	/**
	 * Opens the read-only live feed. Frames at or below `afterOrder` are skipped by the relayer.
	 * Returns a function that closes the socket. Send nothing; the relayer pings.
	 */
	subscribe(groupId: string, handlers: PublicFeedHandlers, afterOrder = 0): () => void {
		const WS = this.#WebSocket;
		if (!WS) throw new Error('No WebSocket implementation available');
		const url = `${this.#base.replace(/^http/, 'ws')}/v1/public-groups/${groupId}/ws?after_order=${afterOrder}`;
		const socket = new WS(url);
		// Keeps the connection inside the relayer's 15-minute idle window.
		const keepAlive = setInterval(() => {
			if (socket.readyState === 1) socket.send('{"type":"ping"}');
		}, 60_000);
		socket.onmessage = (event: MessageEvent) => {
			let frame: { type?: string; message?: WireMessage; after_order?: number };
			try {
				frame = JSON.parse(String(event.data));
			} catch {
				return;
			}
			const message = frame.message ? fromWirePublicMessage(frame.message) : undefined;
			switch (frame.type) {
				case 'public_message.created':
					if (message) handlers.onMessage?.(message);
					break;
				case 'public_message.deleted':
					if (message) handlers.onWithheld?.(message);
					break;
				case 'public_message.restored':
					if (message) handlers.onRestored?.(message);
					break;
				case 'resync':
					handlers.onResync?.(frame.after_order ?? 0);
					break;
			}
		};
		socket.onclose = () => {
			clearInterval(keepAlive);
			handlers.onClose?.();
		};
		return () => {
			clearInterval(keepAlive);
			socket.close();
		};
	}
}
