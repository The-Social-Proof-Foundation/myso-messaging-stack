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

function fakeStore(device: { deviceId: string; snapshot: Uint8Array } | null = null, cursors: Record<string, number> = {}) {
  const state = { device, cursors: { ...cursors }, meta: { stale: 'x' } as Record<string, string> };
  return {
    state,
    async loadDevice() {
      return state.device;
    },
    async saveDevice(next: { deviceId: string; snapshot: Uint8Array }) {
      state.device = next;
    },
    async setCursor(groupId: string, order: number) {
      state.cursors[groupId] = order;
    },
    async exportState(): Promise<[string, unknown][]> {
      return [
        ...(state.device ? [['device', state.device] as [string, unknown]] : []),
        ...Object.entries(state.cursors).map(([g, n]) => [`cursor:${g}`, n] as [string, unknown]),
        ['meta:backup-key', 'k'],
      ];
    },
    async clear() {
      state.device = null;
      state.cursors = {};
      state.meta = {};
    },
  };
}

const asStore = (s: unknown) => s as IndexedDbMlsStore;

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
  it('parks the device and resumes it once on another browser', async () => {
    const r = await recovery();
    const device = { deviceId: 'ios-parked', snapshot: new Uint8Array([1, 2, 3]) };
    await parkDevice(r, asStore(fakeStore(device, { '0x1': 5, 'self:0xabc': 2 })));
    expect(await hasParkedDevice(r)).toBe(true);

    const target = fakeStore();
    expect(await resumeParkedDevice(r, asStore(target))).toBe('ios-parked');
    expect(target.state.device).toEqual(device);
    expect(target.state.cursors).toEqual({ '0x1': 5, 'self:0xabc': 2 });
    expect(target.state.meta).toEqual({});
    expect(await hasParkedDevice(r)).toBe(false);
    expect(await resumeParkedDevice(r, asStore(fakeStore()))).toBeNull();
  });

  it('discards a parked seat it cannot open', async () => {
    const r = await recovery();
    await parkDevice(r, asStore(fakeStore({ deviceId: 'web-a', snapshot: new Uint8Array([9]) })));
    const wrong = await deriveBackupKey(new Uint8Array(32).fill(8), r.wallet);
    const other = { ...r, park: { ...wrong, keyId: r.park.keyId } };
    expect(await resumeParkedDevice(other, asStore(fakeStore()))).toBeNull();
    expect(await hasParkedDevice(r)).toBe(false);
  });
});
