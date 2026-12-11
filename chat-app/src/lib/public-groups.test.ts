import {describe, expect, it} from 'vitest';

import {formatRetry, isGroupId, mentionedUsernames, publicGroupPath, validateHandle} from './public-groups';

describe('public group helpers', () => {
  it('tells group ids from handles', () => {
    expect(isGroupId('0x' + 'ab'.repeat(32))).toBe(true);
    expect(isGroupId('rustbuilders')).toBe(false);
    expect(isGroupId('0xnothex')).toBe(false);
  });

  it('links by handle when there is one', () => {
    expect(publicGroupPath({groupId: '0xab', handle: 'rust'})).toBe('/g/rust');
    expect(publicGroupPath({groupId: '0xab', handle: null})).toBe('/g/0xab');
  });

  it('validates handles like the on-chain registry', () => {
    expect(validateHandle('rust_builders')).toBeNull();
    expect(validateHandle('@Rust')).toBeNull();
    expect(validateHandle('a')).not.toBeNull();
    expect(validateHandle('has space')).not.toBeNull();
    expect(validateHandle('admin')).toBe('That handle is reserved');
  });

  it('finds at most five distinct @mentions', () => {
    expect(mentionedUsernames('hi @Alice and @bob, @alice again')).toEqual(['alice', 'bob']);
    expect(mentionedUsernames('email me@example.com')).toEqual([]);
    expect(mentionedUsernames('@a @b @c @d @e @f')).toHaveLength(5);
  });

  it('formats wait times', () => {
    expect(formatRetry(20)).toBe('20s');
    expect(formatRetry(90)).toBe('1m 30s');
    expect(formatRetry(120)).toBe('2m');
  });
});
