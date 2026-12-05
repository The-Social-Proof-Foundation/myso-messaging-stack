import { describe, expect, it } from 'vitest';

import { decodeInner, encodeInner, encodeSealedInner } from '../../src/mls/types.js';

const inner = {
	nonce: new Uint8Array(12).fill(7),
	keyVersion: 3n,
	ciphertext: new Uint8Array(40).fill(9),
};

describe('sealed inner framing', () => {
	it('round-trips the sender header with the DEK row', () => {
		const decoded = decodeInner(encodeSealedInner(inner, { s: '0xabc', k: 'message' }));
		expect(decoded?.header).toEqual({ s: '0xabc', k: 'message' });
		expect(decoded?.nonce).toEqual(inner.nonce);
		expect(decoded?.keyVersion).toBe(3n);
		expect(decoded?.ciphertext).toEqual(inner.ciphertext);
	});

	it('still reads v1 rows without a header', () => {
		const decoded = decodeInner(encodeInner(inner));
		expect(decoded?.header).toBeUndefined();
		expect(decoded?.ciphertext).toEqual(inner.ciphertext);
	});

	it('rejects a truncated or malformed header', () => {
		const sealed = encodeSealedInner(inner, { s: '0xabc', k: 'message' });
		expect(decodeInner(sealed.slice(0, 30))).toBeNull();
		const broken = sealed.slice();
		broken[7] = 0x00;
		expect(decodeInner(broken)).toBeNull();
	});
});
