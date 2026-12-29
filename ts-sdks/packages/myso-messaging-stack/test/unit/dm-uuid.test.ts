// Copyright (c) The Social Proof Foundation, LLC.
// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it } from 'vitest';

import { MySoMessagingStackDerive, dmUuid, isDmUuid } from '../../src/derive.js';

import { MOCK_PACKAGE_CONFIG } from './helpers/mock-package-config.js';

describe('dmUuid', () => {
	// Same value as `dm_uuid_known_value` in the Move tests (messaging/tests/dm_tests.move).
	it('matches messaging::dm_uuid in Move', () => {
		expect(dmUuid('0x1', '0x2')).toBe(
			'dm:3b2badc3d858b0b6120818c8c8c0c4c5f82376b8cfcd213be46db8e6321febc9',
		);
	});

	it('is the same in either order and for any address spelling', () => {
		const a = '0xa11ce';
		const b = '0x' + '0'.repeat(61) + 'B0B';
		expect(dmUuid(a, b)).toBe(dmUuid(b, a));
		expect(dmUuid(a, b)).toBe(dmUuid('0x' + '0'.repeat(59) + 'A11CE', b.toLowerCase()));
	});

	it('differs per pair and carries the dm: prefix', () => {
		expect(dmUuid('0x1', '0x2')).not.toBe(dmUuid('0x1', '0x3'));
		expect(isDmUuid(dmUuid('0x1', '0x2'))).toBe(true);
		expect(isDmUuid('550e8400-e29b-41d4-a716-446655440000')).toBe(false);
	});

	it('derives the DM group id from the pair', () => {
		const derive = new MySoMessagingStackDerive({ packageConfig: MOCK_PACKAGE_CONFIG });
		expect(derive.dmGroupId({ a: '0x1', b: '0x2' })).toBe(
			derive.groupId({ uuid: dmUuid('0x2', '0x1') }),
		);
	});
});
