// Copyright (c) The Social Proof Foundation, LLC.
// SPDX-License-Identifier: Apache-2.0

import type { Signer } from '@socialproof/myso/cryptography';
import { parseSerializedSignature } from '@socialproof/myso/cryptography';
import { fromBase64, toHex } from '@socialproof/myso/utils';

import { MULTISIG_PUBLIC_KEY_HEX } from '../multisig.js';

/** `public_key` the relayer reads as "the signature is a full zkLogin signature". */
export const ZKLOGIN_PUBLIC_KEY_HEX = '05';

function extractRawSignature(serializedSignature: string): Uint8Array {
	const parsed = parseSerializedSignature(serializedSignature);
	if (!parsed.signature) {
		throw new Error(
			'Unsupported signature scheme: only keypair signatures (Ed25519, Secp256k1, Secp256r1) are supported',
		);
	}
	return parsed.signature;
}

function getPublicKeyHex(signer: Signer): string {
	return toHex(signer.getPublicKey().toMySoBytes());
}

export async function signAndCreateAuthHeaders(
	signer: Signer,
	messageBytes: Uint8Array,
): Promise<Record<string, string>> {
	const { signature } = await signer.signPersonalMessage(messageBytes);
	const scheme = parseSerializedSignature(signature).signatureScheme;
	// zkLogin: the relayer verifies the whole signature (proof + ephemeral signature) and
	// authenticates the zkLogin address, so send it intact with the `05` marker.
	if (scheme === 'ZkLogin') {
		return {
			'x-signature': toHex(fromBase64(signature)),
			'x-public-key': ZKLOGIN_PUBLIC_KEY_HEX,
		};
	}
	// Multisig (social account): the relayer checks the multisig hashes to the sender and the one
	// member signature, so send the whole signature with the `03` marker.
	if (scheme === 'MultiSig') {
		return {
			'x-signature': toHex(fromBase64(signature)),
			'x-public-key': MULTISIG_PUBLIC_KEY_HEX,
		};
	}
	const rawSig = extractRawSignature(signature);
	return {
		'x-signature': toHex(rawSig),
		'x-public-key': getPublicKeyHex(signer),
	};
}

export async function createBodyAuth(
	signer: Signer,
	payload: Record<string, unknown>,
): Promise<{ body: Record<string, unknown>; headers: Record<string, string> }> {
	const timestamp = Math.floor(Date.now() / 1000);
	const senderAddress = signer.toMySoAddress().toLowerCase();
	const body: Record<string, unknown> = {
		...payload,
		sender_address: senderAddress,
		timestamp,
	};
	if (typeof body.group_id === 'string') {
		body.group_id = body.group_id.toLowerCase();
	}
	const bodyStr = JSON.stringify(body);
	const bodyBytes = new TextEncoder().encode(bodyStr);
	const headers = await signAndCreateAuthHeaders(signer, bodyBytes);
	return { body, headers };
}

/** Header-based auth for GET/DELETE and WebSocket upgrade. */
export async function createHeaderAuth(
	signer: Signer,
	groupId: string,
): Promise<Record<string, string>> {
	const timestamp = Math.floor(Date.now() / 1000);
	const senderAddress = signer.toMySoAddress().toLowerCase();
	const normalizedGroupId = groupId.toLowerCase();
	const canonical = `${timestamp}:${senderAddress}:${normalizedGroupId}`;
	const canonicalBytes = new TextEncoder().encode(canonical);
	const authHeaders = await signAndCreateAuthHeaders(signer, canonicalBytes);
	return {
		...authHeaders,
		'x-sender-address': senderAddress,
		'x-timestamp': timestamp.toString(),
		'x-group-id': normalizedGroupId,
	};
}

export async function createWalletHeaderAuth(signer: Signer): Promise<Record<string, string>> {
	const timestamp = Math.floor(Date.now() / 1000);
	const senderAddress = signer.toMySoAddress().toLowerCase();
	const canonical = `${timestamp}:${senderAddress}`;
	const canonicalBytes = new TextEncoder().encode(canonical);
	const authHeaders = await signAndCreateAuthHeaders(signer, canonicalBytes);
	return {
		...authHeaders,
		'x-sender-address': senderAddress,
		'x-timestamp': timestamp.toString(),
	};
}

/** Query-string auth for browser WebSocket connections (cannot set custom headers). */
export async function createWsAuthQuery(
	signer: Signer,
	groupId: string,
	afterOrder?: number,
): Promise<string> {
	const headers = await createHeaderAuth(signer, groupId);
	const params = new URLSearchParams({
		group_id: headers['x-group-id'],
		sender_address: headers['x-sender-address'],
		timestamp: headers['x-timestamp'],
		signature: headers['x-signature'],
		public_key: headers['x-public-key'],
	});
	if (afterOrder !== undefined) {
		params.set('after_order', String(afterOrder));
	}
	return params.toString();
}

/** Query-string wallet auth for the user feed WebSocket (`/v1/users/ws`). */
export async function createUserWsAuthQuery(signer: Signer): Promise<string> {
	const headers = await createWalletHeaderAuth(signer);
	const params = new URLSearchParams({
		sender_address: headers['x-sender-address'],
		timestamp: headers['x-timestamp'],
		signature: headers['x-signature'],
		public_key: headers['x-public-key'],
	});
	return params.toString();
}
