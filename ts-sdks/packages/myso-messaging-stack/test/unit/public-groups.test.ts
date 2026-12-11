// Copyright (c) The Social Proof Foundation, LLC.
// SPDX-License-Identifier: Apache-2.0

import { Ed25519Keypair } from '@socialproof/myso/keypairs/ed25519';
import { MLDSA65Keypair } from '@socialproof/myso/keypairs/mldsa65';
import { MultiSigPublicKey, MultiSigSigner } from '@socialproof/myso/multisig';
import { fromBase64 } from '@socialproof/myso/utils';
import { toZkLoginPublicIdentifier } from '@socialproof/myso/zklogin';
import { describe, expect, it, vi } from 'vitest';

import {
	canonicalV3,
	canSignPublicMessages,
	normalizeMentions,
	PqSignatureRequiredError,
	PublicGroupsError,
	PublicGroupsRelayer,
	signPublicMessage,
	verifyPublicMessage,
	type PublicCanonicalFields,
	type PublicMessage,
	type PublicMessageSignature,
} from '../../src/public-groups.js';

const GROUP = '0x' + 'ab'.repeat(32);
const SEED = 13322897930163218532266430409510394316985274769125667290600321564259466511711n;
const ISS = 'https://accounts.google.com';

function mldsa(seed: number) {
	return MLDSA65Keypair.fromSecretKey(new Uint8Array(32).fill(seed));
}

function socialAccount(phrase: MLDSA65Keypair) {
	const account = MultiSigPublicKey.fromPublicKeys({
		threshold: 1,
		publicKeys: [
			{ publicKey: toZkLoginPublicIdentifier(SEED, ISS, { legacyAddress: false }), weight: 1 },
			{ publicKey: phrase.getPublicKey(), weight: 1 },
		],
	});
	return { account, signer: new MultiSigSigner(account, [phrase]) };
}

function fields(
	text: string,
	overrides: Partial<PublicCanonicalFields> = {},
): PublicCanonicalFields {
	return {
		groupId: GROUP,
		kind: 'text',
		text,
		nonce: 'aa'.repeat(16),
		createdAtMs: 1,
		...overrides,
	};
}

/** The message and stored signature the relayer would return for `signer` posting `text`. */
async function posted(
	signer: Parameters<typeof signPublicMessage>[0],
	sender: string,
	text: string,
	stored: Pick<PublicMessageSignature, 'publicKey' | 'multisigPublicKey' | 'memberIndex'>,
): Promise<{ message: PublicMessage; signature: PublicMessageSignature }> {
	const f = fields(text);
	const signature = await signPublicMessage(signer, f);
	const message: PublicMessage = {
		id: 'm1',
		groupId: GROUP,
		order: 1,
		sender,
		kind: 'text',
		text,
		sharedPostAddress: null,
		replyTo: null,
		mentions: [],
		attachments: [],
		nonce: f.nonce,
		clientCreatedAtMs: f.createdAtMs,
		createdAt: '2026-12-08T00:00:00Z',
		keyId: '',
		deleted: false,
		hidden: false,
	};
	return {
		message,
		signature: {
			messageId: 'm1',
			groupId: GROUP,
			sender,
			signatureVersion: 3,
			canonical: canonicalV3(f),
			scheme: 'ML-DSA-65',
			signature: fromBase64(signature),
			...stored,
		},
	};
}

describe('canonicalV3', () => {
	it('matches the relayer byte for byte (shared vector in handlers::public_groups tests)', () => {
		const canonical = canonicalV3({
			groupId: GROUP,
			kind: 'post',
			text: 'hello',
			sharedPostAddress: '0x' + 'cd'.repeat(32),
			replyTo: '00000000-0000-0000-0000-000000000001',
			mentions: normalizeMentions(['0x1']),
			attachments: [
				{ id: '00000000-0000-0000-0000-000000000002', mimeType: 'image/png', size: 10, hash: 'ef' },
			],
			nonce: 'aa'.repeat(16),
			createdAtMs: 1_700_000_000_000,
		});
		expect(canonical).toBe(
			`myso-public-msg:v3:0x${'ab'.repeat(32)}:post:324dcf027dd4a30a932c441f365a25e86b173defa4b8e58948253471b81b72cf:0x${'cd'.repeat(32)}:00000000-0000-0000-0000-000000000001:0x${'1'.padStart(64, '0')}:00000000-0000-0000-0000-000000000002;image/png;10;ef:${'aa'.repeat(16)}:1700000000000`,
		);
	});

	it('normalizes mentions like the relayer', () => {
		expect(normalizeMentions(['0x2', '0X2', '0x1'])).toEqual([
			'0x' + '1'.padStart(64, '0'),
			'0x' + '2'.padStart(64, '0'),
		]);
		expect(() => normalizeMentions(['nope'])).toThrow();
	});
});

describe('signing', () => {
	it('signs with a plain ML-DSA-65 key and verifies', async () => {
		const key = mldsa(1);
		expect(canSignPublicMessages(key)).toBe(true);
		const { message, signature } = await posted(key, key.toMySoAddress(), 'hi', {
			publicKey: key.getPublicKey().toRawBytes(),
			multisigPublicKey: null,
			memberIndex: null,
		});
		expect(signature.signature).toHaveLength(3309);
		await expect(verifyPublicMessage(message, signature)).resolves.toBe(true);
		await expect(verifyPublicMessage({ ...message, text: 'changed' }, signature)).resolves.toBe(
			false,
		);
		await expect(
			verifyPublicMessage({ ...message, sender: mldsa(2).toMySoAddress() }, signature),
		).resolves.toBe(false);
	});

	it('signs with a social account’s ML-DSA-65 phrase member', async () => {
		const phrase = mldsa(3);
		const { account, signer } = socialAccount(phrase);
		expect(canSignPublicMessages(signer)).toBe(true);
		const { message, signature } = await posted(signer, account.toMySoAddress(), 'hello', {
			publicKey: phrase.getPublicKey().toRawBytes(),
			multisigPublicKey: account.toRawBytes(),
			memberIndex: 1,
		});
		await expect(verifyPublicMessage(message, signature)).resolves.toBe(true);
		// The zkLogin member (index 0) didn't sign.
		await expect(verifyPublicMessage(message, { ...signature, memberIndex: 0 })).resolves.toBe(
			false,
		);
		// A key that isn't a member doesn't verify as the account.
		await expect(
			verifyPublicMessage(message, {
				...signature,
				publicKey: mldsa(4).getPublicKey().toRawBytes(),
			}),
		).resolves.toBe(false);
	});

	it('refuses classical keys', async () => {
		const ed = new Ed25519Keypair();
		expect(canSignPublicMessages(ed)).toBe(false);
		await expect(signPublicMessage(ed, fields('hi'))).rejects.toBeInstanceOf(
			PqSignatureRequiredError,
		);
	});

	it('withheld messages never verify', async () => {
		const key = mldsa(5);
		const { message, signature } = await posted(key, key.toMySoAddress(), 'x', {
			publicKey: key.getPublicKey().toRawBytes(),
			multisigPublicKey: null,
			memberIndex: null,
		});
		await expect(
			verifyPublicMessage({ ...message, text: null, deleted: true }, signature),
		).resolves.toBe(false);
	});
});

function jsonResponse(status: number, body: unknown, headers: Record<string, string> = {}) {
	return new Response(JSON.stringify(body), {
		status,
		headers: { 'content-type': 'application/json', ...headers },
	});
}

describe('PublicGroupsRelayer', () => {
	it('signs both the request and the message, and maps the wire', async () => {
		const key = mldsa(6);
		const fetch = vi.fn(async (_url: string, init?: RequestInit) => {
			const body = JSON.parse(String(init!.body));
			return jsonResponse(201, {
				id: 'm1',
				group_id: body.group_id,
				order: 7,
				sender: body.sender_address,
				kind: body.kind,
				text: body.text,
				shared_post_address: null,
				reply_to: null,
				mentions: body.mentions,
				attachments: [],
				nonce: body.nonce,
				client_created_at_ms: body.created_at_ms,
				created_at: '2026-12-08T00:00:00Z',
				key_id: 'ab',
				deleted: false,
				hidden: false,
			});
		});
		const relayer = new PublicGroupsRelayer({
			relayerUrl: 'http://relayer/',
			fetch: fetch as unknown as typeof globalThis.fetch,
		});
		const message = await relayer.sendMessage({
			signer: key,
			groupId: GROUP,
			text: 'hello',
			mentions: ['0x1'],
		});

		const [url, init] = fetch.mock.calls[0];
		expect(url).toBe('http://relayer/v1/public-messages');
		const headers = init!.headers as Record<string, string>;
		expect(headers['x-public-key'].startsWith('07')).toBe(true);
		const body = JSON.parse(String(init!.body));
		expect(body).toMatchObject({
			signature_version: 3,
			kind: 'text',
			text: 'hello',
			group_id: GROUP,
		});
		expect(body.mentions).toEqual(['0x' + '1'.padStart(64, '0')]);
		expect(fromBase64(body.message_signature)).toHaveLength(3309);
		expect(message.order).toBe(7);
		expect(message.clientCreatedAtMs).toBe(body.created_at_ms);
	});

	it('surfaces 429 codes and Retry-After', async () => {
		const fetch = vi.fn(async () =>
			jsonResponse(
				429,
				{ error: 'Too many requests', code: 'SLOW_MODE', retry_after: 20 },
				{ 'retry-after': '20' },
			),
		);
		const relayer = new PublicGroupsRelayer({
			relayerUrl: 'http://relayer',
			fetch: fetch as unknown as typeof globalThis.fetch,
		});
		const error = await relayer
			.sendMessage({ signer: mldsa(7), groupId: GROUP, text: 'again' })
			.catch((e: unknown) => e);
		expect(error).toBeInstanceOf(PublicGroupsError);
		expect(error).toMatchObject({ status: 429, code: 'SLOW_MODE', retryAfterSecs: 20 });
	});

	it('reads history without signing', async () => {
		const fetch = vi.fn(async () => jsonResponse(200, { messages: [], has_more: false }));
		const relayer = new PublicGroupsRelayer({
			relayerUrl: 'http://relayer',
			fetch: fetch as unknown as typeof globalThis.fetch,
		});
		await relayer.getMessages(GROUP, { beforeOrder: 10, limit: 20 });
		const [url, init] = fetch.mock.calls[0] as unknown as [string, RequestInit | undefined];
		expect(url).toBe(`http://relayer/v1/public-groups/${GROUP}/messages?before_order=10&limit=20`);
		expect(init).toBeUndefined();
	});
});
