// Copyright (c) The Social Proof Foundation, LLC.
// SPDX-License-Identifier: Apache-2.0

/**
 * Public groups through the real relayer: the SDK's signed posts, history, live feed, signature
 * verification, attachments, reports and moderation against the production router. The chain is
 * replaced by the test server's `/__test/public-groups` and `/__test/members` hooks.
 *
 * Prereq: `cargo build --example mls_e2e_server` (relayer/). Run: `pnpm test:mls-relayer`.
 */

import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync } from 'node:fs';

import { Ed25519Keypair } from '@socialproof/myso/keypairs/ed25519';
import { MLDSA65Keypair } from '@socialproof/myso/keypairs/mldsa65';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

import {
	PqSignatureRequiredError,
	PublicGroupsError,
	PublicGroupsRelayer,
	type PublicMessage,
} from '../../../src/public-groups.js';

const root = new URL('../../../../../../', import.meta.url).pathname;
const serverBin = `${root}relayer/target/debug/examples/mls_e2e_server`;
const ready = existsSync(serverBin);
const GROUP = '0x' + 'f0'.repeat(32);
const PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3]);

describe.skipIf(!ready)('public groups through the real relayer', () => {
	let server: ChildProcess;
	let url = '';
	let relayer: PublicGroupsRelayer;
	const creator = MLDSA65Keypair.fromSecretKey(new Uint8Array(32).fill(11));
	const member = MLDSA65Keypair.fromSecretKey(new Uint8Array(32).fill(12));
	const outsider = MLDSA65Keypair.fromSecretKey(new Uint8Array(32).fill(13));
	const addr = (k: { toMySoAddress(): string }) => k.toMySoAddress().toLowerCase();

	const hook = (path: string, body: unknown) =>
		fetch(`${url}${path}`, {
			method: 'POST',
			headers: { 'content-type': 'application/json' },
			body: JSON.stringify(body),
		});

	beforeAll(async () => {
		server = spawn(serverBin, [], {
			env: { ...process.env, RUST_LOG: 'warn' },
			stdio: ['ignore', 'pipe', 'inherit'],
		});
		const port = await new Promise<string>((resolve, reject) => {
			const timer = setTimeout(() => reject(new Error('relayer did not start')), 30_000);
			server.stdout!.on('data', (chunk: Buffer) => {
				const m = /MLS_E2E_READY (\d+)/.exec(chunk.toString());
				if (m) {
					clearTimeout(timer);
					resolve(m[1]!);
				}
			});
			server.on('exit', (code) => reject(new Error(`relayer exited ${code}`)));
		});
		url = `http://127.0.0.1:${port}`;
		relayer = new PublicGroupsRelayer({ relayerUrl: url });
		await hook('/__test/public-groups', {
			group: GROUP,
			creator: addr(creator),
			name: 'SDK Room',
			handle: 'sdkroom',
		});
		await hook('/__test/members', { group: GROUP, add: [addr(creator), addr(member)] });
	});

	afterAll(() => {
		server?.kill();
	});

	it('reports a wallet’s standing', async () => {
		await expect(relayer.getMembership(GROUP, addr(creator))).resolves.toMatchObject({
			member: true,
			staff: true,
			admin: true,
			moderator: false,
		});
		await expect(relayer.getMembership(GROUP, addr(outsider))).resolves.toMatchObject({
			member: false,
		});
	});

	it('lists the groups a wallet joined', async () => {
		const joined = await relayer.listJoinedGroups(member);
		expect(joined.map((g) => g.groupId)).toEqual([GROUP]);
	});

	it('discovers the group by search and handle', async () => {
		const { groups } = await relayer.listGroups({ query: 'sdk' });
		expect(groups.map((g) => g.groupId)).toContain(GROUP);
		expect((await relayer.getGroupByHandle('@sdkroom')).name).toBe('SDK Room');
	});

	it('posts, reads, streams and verifies', async () => {
		const live: PublicMessage[] = [];
		const close = relayer.subscribe(GROUP, { onMessage: (m) => live.push(m) });
		await new Promise((r) => setTimeout(r, 300));

		const sent = await relayer.sendMessage({
			signer: member,
			groupId: GROUP,
			text: 'hello from the SDK',
			mentions: [addr(creator)],
		});
		expect(sent.order).toBeGreaterThan(0);

		const { messages } = await relayer.getMessages(GROUP);
		const fetched = messages.find((m) => m.id === sent.id)!;
		expect(fetched.text).toBe('hello from the SDK');
		await expect(relayer.verify(fetched)).resolves.toBe(true);
		await expect(relayer.getAddressedCount(GROUP, addr(creator), sent.order - 1)).resolves.toBe(1);
		await expect(relayer.getAddressedCount(GROUP, addr(creator), sent.order)).resolves.toBe(0);
		await expect(relayer.getAddressedCount(GROUP, addr(member), 0)).resolves.toBe(0);

		await new Promise((r) => setTimeout(r, 300));
		close();
		expect(live.map((m) => m.id)).toContain(sent.id);
	});

	it('posts with an attachment and serves it', async () => {
		const attachment = await relayer.uploadAttachment({
			signer: member,
			groupId: GROUP,
			mimeType: 'image/png',
			data: PNG,
		});
		const sent = await relayer.sendMessage({
			signer: member,
			groupId: GROUP,
			text: '',
			attachments: [attachment],
		});
		expect(sent.attachments[0]!.hash).toBe(attachment.hash);
		await expect(relayer.verify(sent)).resolves.toBe(true);
		const file = await fetch(relayer.attachmentUrl(attachment.id));
		expect(file.headers.get('content-type')).toBe('image/png');
		expect(new Uint8Array(await file.arrayBuffer())).toEqual(PNG);
	});

	it('refuses non-members and classical keys', async () => {
		const notMember = await relayer
			.sendMessage({ signer: outsider, groupId: GROUP, text: 'let me in' })
			.catch((e: unknown) => e);
		expect(notMember).toBeInstanceOf(PublicGroupsError);
		expect(notMember).toMatchObject({ status: 403, code: 'NOT_ALLOWED_TO_POST' });

		await expect(
			relayer.sendMessage({ signer: new Ed25519Keypair(), groupId: GROUP, text: 'classical' }),
		).rejects.toBeInstanceOf(PqSignatureRequiredError);
	});

	it('moderates: staff delete, members report', async () => {
		const sent = await relayer.sendMessage({
			signer: member,
			groupId: GROUP,
			text: 'to be removed',
		});
		const report = await relayer.report({
			signer: creator,
			groupId: GROUP,
			messageId: sent.id,
			reason: 'spam',
		});
		expect(report).toMatchObject({ recorded: true, messageHidden: false });
		const deleted = await relayer.deleteMessage({
			signer: creator,
			groupId: GROUP,
			messageId: sent.id,
		});
		expect(deleted).toMatchObject({ deleted: true, text: null });
	});
});
