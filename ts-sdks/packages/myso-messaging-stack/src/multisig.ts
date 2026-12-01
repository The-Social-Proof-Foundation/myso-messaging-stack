// Copyright (c) The Social Proof Foundation, LLC.
// SPDX-License-Identifier: Apache-2.0

/**
 * Multisig senders (social accounts: 1-of-2 of {zkLogin, phrase Ed25519 key}).
 *
 * No single key derives a multisig address, so every check here is "the multisig public key
 * hashes to the sender, and one member signed", never "this key's own address is the sender".
 */

import { bcs } from '@socialproof/myso/bcs';
import { parseSerializedSignature } from '@socialproof/myso/cryptography';
import type { PublicKey } from '@socialproof/myso/cryptography';
import { Ed25519PublicKey } from '@socialproof/myso/keypairs/ed25519';
import { MultiSigPublicKey } from '@socialproof/myso/multisig';
import { normalizeMySoAddress, toBase64 } from '@socialproof/myso/utils';
import { publicKeyFromRawBytes } from '@socialproof/myso/verify';
import { parseZkLoginSignature } from '@socialproof/myso/zklogin';

/** Scheme flag of a multisig signature, and the `public_key` marker for multisig relayer auth. */
export const MULTISIG_FLAG = 0x03;
export const MULTISIG_PUBLIC_KEY_HEX = '03';

const ED25519_FLAG = 0x00;
const ZKLOGIN_FLAG = 0x05;

const KEY_LENGTH: Record<number, number> = { 0x00: 32, 0x01: 33, 0x02: 33 };
const SCHEME: Record<number, 'ED25519' | 'Secp256k1' | 'Secp256r1'> = {
	0x00: 'ED25519',
	0x01: 'Secp256k1',
	0x02: 'Secp256r1',
};

function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
	return a.length === b.length && a.every((v, i) => v === b[i]);
}

function sameAddress(a: string, b: string): boolean {
	try {
		return normalizeMySoAddress(a) === normalizeMySoAddress(b);
	} catch {
		return false;
	}
}

function bitmapIndices(bitmap: number): number[] {
	const out: number[] = [];
	for (let i = 0; i < 10; i++) if (bitmap & (1 << i)) out.push(i);
	return out;
}

/** The one member signature in a serialized multisig. */
export interface MultisigMemberSignature {
	publicKey: MultiSigPublicKey;
	address: string;
	index: number;
	scheme: string;
	/**
	 * Compressed member signature: 64 raw bytes for a key; for zkLogin the serialized zkLogin
	 * signature, flag `05` included.
	 */
	signature: Uint8Array;
}

/** Parse a serialized multisig (base64) that carries exactly one member signature. */
export function parseSingleMemberMultisig(serialized: string): MultisigMemberSignature {
	const parsed = parseSerializedSignature(serialized);
	if (parsed.signatureScheme !== 'MultiSig') throw new Error('Not a multisig signature');
	const { multisig } = parsed;
	const indices = bitmapIndices(multisig.bitmap);
	if (multisig.sigs.length !== 1 || indices.length !== 1) {
		throw new Error('Expected exactly one multisig member signature');
	}
	const [scheme, signature] = Object.entries(multisig.sigs[0]).filter(([k]) => k !== '$kind')[0] as [
		string,
		Uint8Array,
	];
	const publicKey = new MultiSigPublicKey(bcs.MultiSigPublicKey.serialize(multisig.multisig_pk).toBytes());
	return { publicKey, address: publicKey.toMySoAddress(), index: indices[0], scheme, signature: Uint8Array.from(signature) };
}

/**
 * The raw 64-byte signature a multisig member made, which the relayer checks per-message
 * signatures with: the phrase key's signature, or a zkLogin member's ephemeral signature.
 */
export function multisigMemberRawSignature(serialized: string): Uint8Array {
	const member = parseSingleMemberMultisig(serialized);
	if (member.scheme === 'ZkLogin') {
		const { userSignature } = parseZkLoginSignature(member.signature.slice(1));
		const inner = parseSerializedSignature(toBase64(Uint8Array.from(userSignature)));
		if (!inner.signature) throw new Error('Unsupported zkLogin ephemeral signature');
		return inner.signature;
	}
	return member.signature;
}

/**
 * Check a message from a multisig sender against the relayer's stored key:
 * `03 || member index (u8) || signing key (flag || bytes) || BCS(MultiSigPublicKey)`.
 *
 * Passes when the multisig key hashes to `sender` and the message signature verifies under the
 * signing key. For an Ed25519 member the signing key must be that member's key, so the check is
 * fully local. For a zkLogin member it is the proof's ephemeral key the relayer checked: the same
 * trust as a `05` zkLogin sender.
 */
export async function verifyMultisigStoredKey(
	message: Uint8Array,
	rawSignature: Uint8Array,
	storedKey: Uint8Array,
	sender: string,
): Promise<boolean> {
	try {
		if (storedKey[0] !== MULTISIG_FLAG || storedKey.length < 4) return false;
		const index = storedKey[1];
		const flag = storedKey[2];
		const keyLength = KEY_LENGTH[flag];
		if (keyLength === undefined) return false;
		const signingKey = storedKey.slice(3, 3 + keyLength);
		const multisig = new MultiSigPublicKey(storedKey.slice(3 + keyLength));
		if (!sameAddress(multisig.toMySoAddress(), sender)) return false;

		const members = multisig.getPublicKeys();
		const member = members[index];
		if (!member || member.weight < multisig.getThreshold()) return false;
		if (member.publicKey.flag() === ED25519_FLAG) {
			if (flag !== ED25519_FLAG || !bytesEqual(member.publicKey.toRawBytes(), signingKey)) return false;
		} else if (member.publicKey.flag() !== ZKLOGIN_FLAG) {
			return false;
		}

		const key: PublicKey = publicKeyFromRawBytes(SCHEME[flag], signingKey);
		return await key.verifyPersonalMessage(message, rawSignature);
	} catch {
		return false;
	}
}

/**
 * Local check of a serialized multisig over a personal message, for an Ed25519 member.
 * `null` when the signing member is zkLogin: check that through GraphQL `verifySignature`.
 */
export async function verifyMultisigEd25519Member(
	message: Uint8Array,
	serialized: string,
	address: string,
): Promise<boolean | null> {
	let member: MultisigMemberSignature;
	try {
		member = parseSingleMemberMultisig(serialized);
	} catch {
		return false;
	}
	if (!sameAddress(member.address, address)) return false;
	const entry = member.publicKey.getPublicKeys()[member.index];
	if (!entry || entry.weight < member.publicKey.getThreshold()) return false;
	if (member.scheme === 'ZkLogin' && entry.publicKey.flag() === ZKLOGIN_FLAG) return null;
	if (member.scheme !== 'ED25519' || entry.publicKey.flag() !== ED25519_FLAG) return false;
	try {
		return await new Ed25519PublicKey(entry.publicKey.toRawBytes()).verifyPersonalMessage(message, member.signature);
	} catch {
		return false;
	}
}

