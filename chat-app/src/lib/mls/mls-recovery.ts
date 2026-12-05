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
import { decode, encode, type IndexedDbMlsStore } from './mls-store';

const RECOVERY_SALT = 'mysocial/messaging-phrase-recovery/v1';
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
  const derive = async (purpose: string) =>
    new Uint8Array(
      await crypto.subtle.deriveBits(
        {
          name: 'HKDF',
          hash: 'SHA-256',
          salt: new TextEncoder().encode(RECOVERY_SALT),
          info: new TextEncoder().encode(`${purpose}:${wallet}`),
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
    backupSeed: await derive('backup'),
    park: await deriveBackupKey(await derive('park'), wallet),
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

export async function parkDevice(recovery: MlsRecovery, store: IndexedDbMlsStore): Promise<void> {
  const payload = encode(await store.exportState());
  await recovery.relayer.deleteBackup(recovery.signer, recovery.park.keyId).catch(() => {});
  for (let i = 0; i < payload.length; i += BACKUP_SEGMENT_PLAINTEXT_BYTES) {
    const chunk = payload.slice(i, i + BACKUP_SEGMENT_PLAINTEXT_BYTES);
    await recovery.relayer.putBackupSegment(
      recovery.signer,
      recovery.park.keyId,
      await sealBackupSegment(recovery.park, recovery.wallet, chunk),
    );
  }
}

export async function resumeParkedDevice(recovery: MlsRecovery, store: IndexedDbMlsStore): Promise<string | null> {
  const segments = await parkedSegments(recovery);
  if (segments.length === 0) return null;
  const parts: Uint8Array[] = [];
  for (const segment of segments) {
    const part = await openBackupSegment(recovery.park, recovery.wallet, segment);
    if (!part) return null;
    parts.push(part);
  }
  const payload = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let offset = 0;
  for (const part of parts) {
    payload.set(part, offset);
    offset += part.length;
  }
  const entries = decode<[string, unknown][]>(payload);
  const device = entries.find(([id]) => id === 'device')?.[1] as { deviceId?: string } | undefined;
  if (!device?.deviceId) return null;
  await recovery.relayer.deleteBackup(recovery.signer, recovery.park.keyId);
  await store.clear();
  await store.importState(entries);
  return device.deviceId;
}
