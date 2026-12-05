import {
  BACKUP_SEGMENT_PLAINTEXT_BYTES,
  HttpMlsRelayer,
  deriveBackupKey,
  openBackupSegment,
  sealBackupSegment,
  type MessageBackupKey,
  type MlsSession,
} from '@socialproof/myso-messaging-stack';
import type { Signer } from '@socialproof/myso/cryptography';

import { chatAccountPhraseSecret } from '../account/account-session';
import type { IndexedDbMlsStore } from './mls-store';

const PARK_SALT = 'mysocial/messaging-park/v1';
const PAGE = 100;

export type MlsRecovery = {
  wallet: string;
  signer: Signer;
  relayer: HttpMlsRelayer;
  backupSeed: Uint8Array;
  park: MessageBackupKey;
};

export async function mlsRecovery(
  client: { messaging: { transport: unknown } },
  signer: Signer,
  wallet: string,
): Promise<MlsRecovery | null> {
  const secret = chatAccountPhraseSecret();
  if (!secret) return null;
  const ikm = await crypto.subtle.importKey('raw', secret as Uint8Array<ArrayBuffer>, 'HKDF', false, ['deriveBits']);
  const parkSeed = new Uint8Array(
    await crypto.subtle.deriveBits(
      {
        name: 'HKDF',
        hash: 'SHA-256',
        salt: new TextEncoder().encode(PARK_SALT),
        info: new TextEncoder().encode(wallet.toLowerCase()),
      },
      ikm,
      256,
    ),
  );
  const relayer = new HttpMlsRelayer({
    relayerUrl: import.meta.env.VITE_RELAYER_URL || 'http://localhost:3003',
    transport: client.messaging.transport as ConstructorParameters<typeof HttpMlsRelayer>[0]['transport'],
  });
  return {
    wallet,
    signer,
    relayer,
    backupSeed: secret,
    park: await deriveBackupKey(parkSeed, wallet),
  };
}

export async function enablePhraseBackup(session: MlsSession, recovery: MlsRecovery): Promise<void> {
  const want = await deriveBackupKey(recovery.backupSeed, recovery.wallet);
  const current = await session.backupKey();
  if (current?.keyId === want.keyId) return;
  await session.enableBackup(recovery.backupSeed);
}

async function parkedSegments(recovery: MlsRecovery): Promise<Uint8Array[]> {
  const out: Uint8Array[] = [];
  let after = 0;
  for (;;) {
    const page = await recovery.relayer.listBackupSegments(recovery.signer, recovery.park.keyId, after, PAGE);
    out.push(...page.map((s) => s.body));
    if (page.length < PAGE) return out;
    after = page[page.length - 1]!.seq;
  }
}

export async function hasParkedDevice(recovery: MlsRecovery): Promise<boolean> {
  const page = await recovery.relayer.listBackupSegments(recovery.signer, recovery.park.keyId, 0, 1);
  return page.length > 0;
}

type ParkedSeat = { v: 1; deviceId: string; snapshot: string; cursors: Record<string, number> };

const toHex = (b: Uint8Array) => Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
const fromHex = (h: string) => Uint8Array.from(h.match(/../g) ?? [], (x) => parseInt(x, 16));

export async function parkDevice(recovery: MlsRecovery, store: IndexedDbMlsStore): Promise<void> {
  const device = await store.loadDevice();
  if (!device) throw new Error('No MLS device to park.');
  const cursors: Record<string, number> = {};
  for (const [id, value] of await store.exportState()) {
    if (id.startsWith('cursor:') && typeof value === 'number') cursors[id.slice('cursor:'.length)] = value;
  }
  const seat: ParkedSeat = { v: 1, deviceId: device.deviceId, snapshot: toHex(device.snapshot), cursors };
  const payload = new TextEncoder().encode(JSON.stringify(seat));
  try {
    for (let i = 0; i < payload.length; i += BACKUP_SEGMENT_PLAINTEXT_BYTES) {
      const chunk = payload.slice(i, i + BACKUP_SEGMENT_PLAINTEXT_BYTES);
      await recovery.relayer.putBackupSegment(
        recovery.signer,
        recovery.park.keyId,
        await sealBackupSegment(recovery.park, recovery.wallet, chunk),
      );
    }
  } catch (err) {
    await recovery.relayer.deleteBackup(recovery.signer, recovery.park.keyId).catch(() => {});
    throw err;
  }
}

export async function resumeParkedDevice(recovery: MlsRecovery, store: IndexedDbMlsStore): Promise<string | null> {
  const segments = await parkedSegments(recovery);
  if (segments.length === 0) return null;
  const discard = async () => {
    await recovery.relayer.deleteBackup(recovery.signer, recovery.park.keyId).catch(() => {});
    return null;
  };
  const parts: Uint8Array[] = [];
  for (const segment of segments) {
    const part = await openBackupSegment(recovery.park, recovery.wallet, segment);
    if (!part) return discard();
    parts.push(part);
  }
  const payload = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let offset = 0;
  for (const part of parts) {
    payload.set(part, offset);
    offset += part.length;
  }
  let seat: ParkedSeat;
  try {
    seat = JSON.parse(new TextDecoder().decode(payload)) as ParkedSeat;
  } catch {
    return discard();
  }
  if (seat.v !== 1 || !seat.deviceId || !seat.snapshot) return discard();
  await recovery.relayer.deleteBackup(recovery.signer, recovery.park.keyId);
  await store.clear();
  await store.saveDevice({ deviceId: seat.deviceId, snapshot: fromHex(seat.snapshot) });
  for (const [groupId, order] of Object.entries(seat.cursors ?? {})) await store.setCursor(groupId, order);
  return seat.deviceId;
}
