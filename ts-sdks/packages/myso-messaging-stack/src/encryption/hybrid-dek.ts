// Copyright (c) The Social Proof Foundation, LLC.
// SPDX-License-Identifier: Apache-2.0

import { hkdf } from '@noble/hashes/hkdf.js';
import { sha256 } from '@noble/hashes/sha2.js';
import { ml_kem768 } from '@noble/post-quantum/ml-kem.js';

/** ML-KEM-768 sizes (FIPS 203). */
export const MLKEM768_PUBLIC_KEY_LENGTH = 1184;
export const MLKEM768_SECRET_KEY_LENGTH = 2400;
export const MLKEM768_CIPHERTEXT_LENGTH = 1088;
export const MLKEM768_SHARED_SECRET_LENGTH = 32;

const HYBRID_VERSION = 0x02;
const INFO_LABEL = new TextEncoder().encode('myso-messaging-dek-v2');
const ADDRESS_LENGTH = 32;

export interface KemMember {
	/** 32-byte address. */
	address: Uint8Array;
	publicKey: Uint8Array;
}

export interface HybridDekParts {
	mydata: Uint8Array;
	encapsulations: { address: Uint8Array; ciphertext: Uint8Array }[];
}

export function addressBytes(address: string): Uint8Array {
	const hex = address.toLowerCase().replace(/^0x/, '');
	if (hex.length !== 64 || !/^[0-9a-f]+$/.test(hex)) {
		throw new Error(`Invalid address for hybrid DEK: ${address}`);
	}
	const out = new Uint8Array(ADDRESS_LENGTH);
	for (let i = 0; i < ADDRESS_LENGTH; i++) out[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
	return out;
}

export function sameAddress(left: Uint8Array, right: Uint8Array): boolean {
	if (left.length !== right.length) return false;
	let diff = 0;
	for (let i = 0; i < left.length; i++) diff |= left[i]! ^ right[i]!;
	return diff === 0;
}

/** True when the blob is a version-2 hybrid wrap, not a raw MyData object. */
export function isHybridDekBlob(bytes: Uint8Array): boolean {
	return bytes.length > 1 + 4 + 2 + ADDRESS_LENGTH + MLKEM768_CIPHERTEXT_LENGTH && bytes[0] === HYBRID_VERSION;
}

export function generateKemKeypair(): { publicKey: Uint8Array; secretKey: Uint8Array } {
	const keys = ml_kem768.keygen();
	return { publicKey: keys.publicKey, secretKey: keys.secretKey };
}

export function encapsulateShare(publicKey: Uint8Array, share: Uint8Array): Uint8Array {
	if (publicKey.length !== MLKEM768_PUBLIC_KEY_LENGTH) {
		throw new Error('ML-KEM-768 public key must be 1184 bytes.');
	}
	if (share.length !== 32) throw new Error('shareB must be 32 bytes.');
	const { cipherText, sharedSecret } = ml_kem768.encapsulate(publicKey);
	if (sharedSecret.length !== 32) throw new Error('ML-KEM shared secret must be 32 bytes.');
	// The encapsulated secret is not shareB. Store shareB XOR the shared secret
	// in front of the ciphertext so every member recovers the same shareB.
	const masked = new Uint8Array(32 + cipherText.length);
	for (let i = 0; i < 32; i++) masked[i] = share[i]! ^ sharedSecret[i]!;
	masked.set(cipherText, 32);
	return masked;
}

export function decapsulateShare(secretKey: Uint8Array, encapsulated: Uint8Array): Uint8Array {
	if (secretKey.length !== MLKEM768_SECRET_KEY_LENGTH) {
		throw new Error('ML-KEM-768 secret key must be 2400 bytes.');
	}
	if (encapsulated.length !== 32 + MLKEM768_CIPHERTEXT_LENGTH) {
		throw new Error('Hybrid encapsulation has the wrong length.');
	}
	const sharedSecret = ml_kem768.decapsulate(encapsulated.subarray(32), secretKey);
	const share = new Uint8Array(32);
	for (let i = 0; i < 32; i++) share[i] = encapsulated[i]! ^ sharedSecret[i]!;
	return share;
}

/**
 * DEK = HKDF-SHA256(shareA || shareB), info = "myso-messaging-dek-v2" || groupId || keyVersion.
 * Either share alone is not the key.
 */
export function deriveHybridDek(
	shareA: Uint8Array,
	shareB: Uint8Array,
	groupId: Uint8Array,
	keyVersion: bigint,
): Uint8Array {
	if (shareA.length !== 32 || shareB.length !== 32) throw new Error('Hybrid shares must be 32 bytes.');
	if (groupId.length !== 32) throw new Error('groupId must be 32 bytes.');
	const ikm = new Uint8Array(64);
	ikm.set(shareA, 0);
	ikm.set(shareB, 32);
	const info = new Uint8Array(INFO_LABEL.length + 32 + 8);
	info.set(INFO_LABEL, 0);
	info.set(groupId, INFO_LABEL.length);
	const view = new DataView(info.buffer);
	view.setBigUint64(INFO_LABEL.length + 32, keyVersion, true);
	return hkdf(sha256, ikm, new Uint8Array(0), info, 32);
}

export function encodeHybridDekBlob(mydata: Uint8Array, members: KemMember[], shareB: Uint8Array): Uint8Array {
	if (members.length === 0) throw new Error('Hybrid DEK requires at least one member key.');
	const sorted = [...members].sort((a, b) => compareBytes(a.address, b.address));
	const seen = new Set<string>();
	const bodies: Uint8Array[] = [];
	for (const member of sorted) {
		if (member.address.length !== ADDRESS_LENGTH) throw new Error('Member address must be 32 bytes.');
		const key = [...member.address].map((byte) => byte.toString(16).padStart(2, '0')).join('');
		if (seen.has(key)) throw new Error('Duplicate member in hybrid DEK.');
		seen.add(key);
		const encapsulated = encapsulateShare(member.publicKey, shareB);
		const row = new Uint8Array(ADDRESS_LENGTH + encapsulated.length);
		row.set(member.address, 0);
		row.set(encapsulated, ADDRESS_LENGTH);
		bodies.push(row);
	}
	const rows = bodies.reduce((n, row) => n + row.length, 0);
	const out = new Uint8Array(1 + 4 + mydata.length + 2 + rows);
	const view = new DataView(out.buffer);
	out[0] = HYBRID_VERSION;
	view.setUint32(1, mydata.length, true);
	out.set(mydata, 5);
	view.setUint16(5 + mydata.length, sorted.length, true);
	let offset = 5 + mydata.length + 2;
	for (const row of bodies) {
		out.set(row, offset);
		offset += row.length;
	}
	return out;
}

export function decodeHybridDekBlob(bytes: Uint8Array): HybridDekParts {
	if (!isHybridDekBlob(bytes)) throw new Error('Not a hybrid DEK blob.');
	const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
	const mydataLen = view.getUint32(1, true);
	if (5 + mydataLen + 2 > bytes.length) throw new Error('Hybrid DEK blob is truncated.');
	const mydata = bytes.slice(5, 5 + mydataLen);
	const count = view.getUint16(5 + mydataLen, true);
	const rowLen = ADDRESS_LENGTH + 32 + MLKEM768_CIPHERTEXT_LENGTH;
	if (5 + mydataLen + 2 + count * rowLen !== bytes.length) {
		throw new Error('Hybrid DEK member list has the wrong length.');
	}
	const encapsulations: HybridDekParts['encapsulations'] = [];
	let offset = 5 + mydataLen + 2;
	for (let i = 0; i < count; i++) {
		encapsulations.push({
			address: bytes.slice(offset, offset + ADDRESS_LENGTH),
			ciphertext: bytes.slice(offset + ADDRESS_LENGTH, offset + rowLen),
		});
		offset += rowLen;
	}
	return { mydata, encapsulations };
}

/**
 * Public keys for `addresses`, skipping `skip` (system actors). Fails when any
 * remaining reader has no 1184-byte key, or when nobody remains.
 */
export async function collectKemMembers(
	addresses: readonly string[],
	lookup: (address: string) => Promise<Uint8Array | null>,
	skip: ReadonlySet<string> = new Set(),
): Promise<KemMember[]> {
	const seen = new Set<string>();
	const members: KemMember[] = [];
	for (const raw of addresses) {
		const address = raw.toLowerCase();
		if (skip.has(address) || seen.has(address)) continue;
		seen.add(address);
		const publicKey = await lookup(address);
		if (!publicKey || publicKey.length !== MLKEM768_PUBLIC_KEY_LENGTH) {
			throw new Error(
				`No ML-KEM public key for ${address}. They must sign in before they can join.`,
			);
		}
		members.push({ address: addressBytes(address), publicKey });
	}
	if (members.length === 0) {
		throw new Error('Refusing a classical-only data key: publish an ML-KEM public key for every member.');
	}
	return members;
}

export function encapsulationFor(parts: HybridDekParts, address: Uint8Array): Uint8Array {
	const found = parts.encapsulations.find((row) => sameAddress(row.address, address));
	if (!found) throw new Error('This member has no ML-KEM encapsulation.');
	return found.ciphertext;
}

function compareBytes(left: Uint8Array, right: Uint8Array): number {
	const n = Math.min(left.length, right.length);
	for (let i = 0; i < n; i++) {
		if (left[i] !== right[i]) return left[i]! - right[i]!;
	}
	return left.length - right.length;
}
