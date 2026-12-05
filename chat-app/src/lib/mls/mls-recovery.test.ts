import { describe, expect, it, vi } from 'vitest';
import { deriveBackupKey } from '@socialproof/myso-messaging-stack';

vi.mock('../account/account-session', () => ({ chatAccountPhraseSecret: () => null }));

import { hasParkedDevice, parkDevice, resumeParkedDevice, type MlsRecovery } from './mls-recovery';
import type { IndexedDbMlsStore } from './mls-store';

function fakeRelayer() {
  const segments = new Map<string, { seq: number; body: Uint8Array }[]>();
  let seq = 0;
  return {
    async putBackupSegment(_signer: unknown, keyId: string, body: Uint8Array) {
      const list = segments.get(keyId) ?? [];
      list.push({ seq: ++seq, body });
      segments.set(keyId, list);
      return seq;
    },
    async listBackupSegments(_signer: unknown, keyId: string, after: number, limit: number) {
      return (segments.get(keyId) ?? []).filter((s) => s.seq > after).slice(0, limit);
    },
    async deleteBackup(_signer: unknown, keyId: string) {
      segments.delete(keyId);
    },
  };
}

function fakeStore(entries: [string, unknown][] = []) {
  let state = [...entries];
  return {
    async exportState() {
      return state;
    },
    async importState(next: [string, unknown][]) {
      state = [...state, ...next];
    },
    async clear() {
      state = [];
    },
    get state() {
      return state;
    },
  };
}

async function recovery(): Promise<MlsRecovery> {
  const wallet = '0xabc';
  return {
    wallet,
    signer: {} as MlsRecovery['signer'],
    relayer: fakeRelayer() as unknown as MlsRecovery['relayer'],
    backupSeed: new Uint8Array(32),
    park: await deriveBackupKey(new Uint8Array(32).fill(7), wallet),
  };
}

describe('parked MLS device', () => {
  it('parks the device state and resumes it once on another browser', async () => {
    const r = await recovery();
    const device = { deviceId: 'web-parked', snapshot: new Uint8Array([1, 2, 3]) };
    const source = fakeStore([
      ['device', device],
      ['cursor:0x1', 5],
      ['meta:backup-key', 'k'],
    ]);
    await parkDevice(r, source as unknown as IndexedDbMlsStore);
    expect(await hasParkedDevice(r)).toBe(true);

    const target = fakeStore([['meta:stale', 'x']]);
    expect(await resumeParkedDevice(r, target as unknown as IndexedDbMlsStore)).toBe('web-parked');
    expect(target.state).toEqual([
      ['device', device],
      ['cursor:0x1', 5],
      ['meta:backup-key', 'k'],
    ]);
    expect(await hasParkedDevice(r)).toBe(false);
    expect(await resumeParkedDevice(r, fakeStore() as unknown as IndexedDbMlsStore)).toBeNull();
  });

  it('ignores a parked seat sealed under another account key', async () => {
    const r = await recovery();
    await parkDevice(r, fakeStore([['device', { deviceId: 'web-a', snapshot: new Uint8Array([9]) }]]) as unknown as IndexedDbMlsStore);
    const other = { ...r, park: await deriveBackupKey(new Uint8Array(32).fill(8), r.wallet) };
    other.park = { ...other.park, keyId: r.park.keyId };
    expect(await resumeParkedDevice(other, fakeStore() as unknown as IndexedDbMlsStore)).toBeNull();
  });
});
