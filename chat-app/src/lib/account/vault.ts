/**
 * Account vault and this browser's phrase copy. Ported from mysocial-frontend
 * `lib/wallet-vault/{crypto,device-key,passkey}.ts`; the formats must stay identical because both
 * apps (and iOS) read the same salt-service vault.
 *
 * The salt service only ever holds ciphertext: the phrase is sealed with a random vault key (WEK),
 * which is wrapped by the phrase itself (recovery) and, once secured, by a passkey PRF output.
 */

export const WEK_INFO = 'mysocial/wallet-wek/v1';
export const MNEMONIC_RECOVERY_INFO = 'mysocial/wallet-recovery/mnemonic/v1';
const VAULT_VERSION = 1;
const PRF_EVAL_LABEL = 'mysocial/wallet-prf-eval/v1';

export interface VaultPlaintext {
  kind: 'mnemonic';
  mnemonic: string;
  derivationPath: string;
}

export interface EncryptedVault {
  version: number;
  address: string;
  credentialId: string | null;
  prfSalt: string | null;
  prfWrappedWek: string | null;
  passkeyRpId: string | null;
  recoveryWrappedWek: string;
  recoveryKdfSalt: string;
  vault: string;
}

const encoder = new TextEncoder();
const decoder = new TextDecoder();

function bytesToBase64(bytes: Uint8Array): string {
  let binary = '';
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}

function base64ToBytes(value: string): Uint8Array {
  const binary = atob(value);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

function randomBytes(length: number): Uint8Array {
  return crypto.getRandomValues(new Uint8Array(length));
}

function asBuffer(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
}

function concat(left: Uint8Array, right: Uint8Array): Uint8Array {
  const out = new Uint8Array(left.length + right.length);
  out.set(left, 0);
  out.set(right, left.length);
  return out;
}

async function aesGcmEncrypt(keyBytes: Uint8Array, plaintext: Uint8Array): Promise<Uint8Array> {
  const iv = randomBytes(12);
  const key = await crypto.subtle.importKey('raw', asBuffer(keyBytes), 'AES-GCM', false, ['encrypt']);
  const cipher = new Uint8Array(
    await crypto.subtle.encrypt({ name: 'AES-GCM', iv: asBuffer(iv) }, key, asBuffer(plaintext)),
  );
  return concat(iv, cipher);
}

async function aesGcmDecrypt(keyBytes: Uint8Array, payload: Uint8Array): Promise<Uint8Array> {
  const key = await crypto.subtle.importKey('raw', asBuffer(keyBytes), 'AES-GCM', false, ['decrypt']);
  return new Uint8Array(
    await crypto.subtle.decrypt(
      { name: 'AES-GCM', iv: asBuffer(payload.slice(0, 12)) },
      key,
      asBuffer(payload.slice(12)),
    ),
  );
}

async function hkdfSha256(ikm: Uint8Array, info: string): Promise<Uint8Array> {
  const key = await crypto.subtle.importKey('raw', asBuffer(ikm), 'HKDF', false, ['deriveBits']);
  const bits = await crypto.subtle.deriveBits(
    { name: 'HKDF', hash: 'SHA-256', salt: asBuffer(new Uint8Array(32)), info: asBuffer(encoder.encode(info)) },
    key,
    256,
  );
  return new Uint8Array(bits);
}

async function wrapWek(wek: Uint8Array, ikm: Uint8Array, info: string): Promise<{ salt: string; wrapped: string }> {
  const salt = randomBytes(16);
  const wrapped = await aesGcmEncrypt(await hkdfSha256(concat(ikm, salt), info), wek);
  return { salt: bytesToBase64(salt), wrapped: bytesToBase64(wrapped) };
}

export async function unwrapWek(wrapped: string, salt: string, ikm: Uint8Array, info: string): Promise<Uint8Array> {
  const wrapKey = await hkdfSha256(concat(ikm, base64ToBytes(salt)), info);
  return aesGcmDecrypt(wrapKey, base64ToBytes(wrapped));
}

export function recoveryIkmForMnemonic(mnemonic: string): Uint8Array {
  return encoder.encode(mnemonic.trim());
}

export function vaultPossessionMessage(subject: string, address: string, vaultHash: string, nonce: string): string {
  return `mysocial/wallet-vault/v1\n${subject.trim()}\n${address.trim().toLowerCase()}\n${vaultHash.trim()}\n${nonce.trim()}`;
}

export async function sha256Hex(value: string): Promise<string> {
  const digest = await crypto.subtle.digest('SHA-256', encoder.encode(value));
  return Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, '0')).join('');
}

/** A vault holding `mnemonic`, wrapped by the phrase only. */
export async function sealMnemonicVault(address: string, mnemonic: string, derivationPath: string): Promise<EncryptedVault> {
  const wek = randomBytes(32);
  const plaintext: VaultPlaintext = { kind: 'mnemonic', mnemonic, derivationPath };
  const vaultBytes = await aesGcmEncrypt(wek, encoder.encode(JSON.stringify(plaintext)));
  const recovery = await wrapWek(wek, recoveryIkmForMnemonic(mnemonic), MNEMONIC_RECOVERY_INFO);
  wek.fill(0);
  return {
    version: VAULT_VERSION,
    address,
    credentialId: null,
    prfSalt: null,
    prfWrappedWek: null,
    passkeyRpId: null,
    recoveryWrappedWek: recovery.wrapped,
    recoveryKdfSalt: recovery.salt,
    vault: bytesToBase64(vaultBytes),
  };
}

export async function openVault(record: EncryptedVault, wek: Uint8Array): Promise<VaultPlaintext> {
  const parsed = JSON.parse(decoder.decode(await aesGcmDecrypt(wek, base64ToBytes(record.vault)))) as VaultPlaintext;
  if (parsed.kind !== 'mnemonic' || !parsed.mnemonic || !parsed.derivationPath) {
    throw new Error('Unknown vault contents');
  }
  return parsed;
}

export function vaultFromServer(body: Record<string, unknown>): EncryptedVault | null {
  const str = (key: string) => (typeof body[key] === 'string' ? (body[key] as string) : null);
  const address = str('address');
  const vault = str('vault');
  const recoveryWrappedWek = str('recoveryWrappedWek');
  const recoveryKdfSalt = str('recoveryKdfSalt');
  const version = typeof body.version === 'number' ? body.version : 0;
  if (!address || !vault || !recoveryWrappedWek || !recoveryKdfSalt || version < 1) return null;
  return {
    version,
    address,
    credentialId: str('credentialId'),
    prfSalt: str('prfSalt'),
    prfWrappedWek: str('prfWrappedWek'),
    passkeyRpId: str('passkeyRpId'),
    recoveryWrappedWek,
    recoveryKdfSalt,
    vault,
  };
}

// --- Passkey PRF ---

/** `mysocial.network` on every *.mysocial.network host, so the web app's passkey works here. */
export function passkeyRpId(): string {
  const host = window.location.hostname.toLowerCase();
  if (host === 'localhost' || host === '127.0.0.1') return 'localhost';
  if (host === 'mysocial.network' || host.endsWith('.mysocial.network')) return 'mysocial.network';
  return host;
}

/** The passkey's PRF output for the vault label, or `null` when cancelled or unsupported. */
export async function evaluatePasskeyPrf(credentialId: string): Promise<Uint8Array | null> {
  if (typeof PublicKeyCredential === 'undefined') return null;
  const first = new Uint8Array(await crypto.subtle.digest('SHA-256', encoder.encode(PRF_EVAL_LABEL)));
  try {
    const assertion = (await navigator.credentials.get({
      publicKey: {
        challenge: asBuffer(randomBytes(32)),
        timeout: 60_000,
        rpId: passkeyRpId(),
        userVerification: 'required',
        allowCredentials: [{ type: 'public-key', id: asBuffer(base64ToBytes(credentialId)) }],
        extensions: { prf: { eval: { first: asBuffer(first) } } } as AuthenticationExtensionsClientInputs,
      },
    })) as PublicKeyCredential | null;
    const results = assertion?.getClientExtensionResults() as { prf?: { results?: { first?: ArrayBuffer } } } | undefined;
    const output = results?.prf?.results?.first;
    return output && output.byteLength > 0 ? new Uint8Array(output) : null;
  } catch {
    return null;
  }
}

/** Add a passkey wrap to an existing vault without changing the encrypted contents. */
export async function withPasskeyWrap(
  record: EncryptedVault,
  wek: Uint8Array,
  prfOutput: Uint8Array,
  credentialId: string,
): Promise<EncryptedVault> {
  const prf = await wrapWek(wek, prfOutput, WEK_INFO);
  return { ...record, credentialId, prfSalt: prf.salt, prfWrappedWek: prf.wrapped, passkeyRpId: passkeyRpId() };
}

/** Same name and user id as the web app and iOS, so a later save replaces this account's passkey. */
async function passkeyUser(address: string): Promise<{ id: Uint8Array; name: string }> {
  const trimmed = address.trim();
  const short = trimmed.length > 18 ? `${trimmed.slice(0, 8)}…${trimmed.slice(-6)}` : trimmed;
  const digest = await crypto.subtle.digest('SHA-256', encoder.encode(trimmed.toLowerCase()));
  return { id: new Uint8Array(digest), name: `MySocial · ${short}` };
}

/**
 * Create a platform passkey for the vault and read its PRF output. `null` when cancelled,
 * unsupported, or off `mysocial.network` (iOS only asserts that RP).
 */
export async function enrollVaultPasskey(
  address: string,
): Promise<{ credentialId: string; prfOutput: Uint8Array } | null> {
  if (typeof PublicKeyCredential === 'undefined' || passkeyRpId() !== 'mysocial.network') return null;
  try {
    const user = await passkeyUser(address);
    const created = (await navigator.credentials.create({
      publicKey: {
        challenge: asBuffer(randomBytes(32)),
        rp: { name: 'MySocial', id: passkeyRpId() },
        user: { id: asBuffer(user.id), name: user.name, displayName: user.name },
        pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
        authenticatorSelection: {
          authenticatorAttachment: 'platform',
          residentKey: 'required',
          requireResidentKey: true,
          userVerification: 'required',
        },
        extensions: { prf: {} } as AuthenticationExtensionsClientInputs,
      },
    })) as PublicKeyCredential | null;
    if (!created) return null;
    const credentialId = bytesToBase64(new Uint8Array(created.rawId));
    const prfOutput = await evaluatePasskeyPrf(credentialId);
    return prfOutput ? { credentialId, prfOutput } : null;
  } catch {
    return null;
  }
}

export async function discoverVaultPasskey(): Promise<{ credentialId: string; prfOutput: Uint8Array } | null> {
  if (typeof PublicKeyCredential === 'undefined') return null;
  const first = new Uint8Array(await crypto.subtle.digest('SHA-256', encoder.encode(PRF_EVAL_LABEL)));
  try {
    const assertion = (await navigator.credentials.get({
      publicKey: {
        challenge: asBuffer(randomBytes(32)),
        timeout: 60_000,
        rpId: passkeyRpId(),
        userVerification: 'required',
        extensions: { prf: { eval: { first: asBuffer(first) } } } as AuthenticationExtensionsClientInputs,
      },
    })) as PublicKeyCredential | null;
    if (!assertion) return null;
    const results = assertion.getClientExtensionResults() as { prf?: { results?: { first?: ArrayBuffer } } };
    const output = results.prf?.results?.first;
    if (!output || output.byteLength === 0) return null;
    return { credentialId: bytesToBase64(new Uint8Array(assertion.rawId)), prfOutput: new Uint8Array(output) };
  } catch {
    return null;
  }
}

// --- This browser's phrase copy (AES key in IndexedDB, not extractable) ---

const DB_NAME = 'mysocial-device-key';
const STORE = 'keys';
const MNEMONIC_ENTRY = 'wrapped-mnemonic';

function openDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open(DB_NAME, 1);
    request.onupgradeneeded = () => {
      if (!request.result.objectStoreNames.contains(STORE)) request.result.createObjectStore(STORE);
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

async function idb<T>(mode: IDBTransactionMode, run: (store: IDBObjectStore) => IDBRequest | void): Promise<T | undefined> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE, mode);
    const request = run(tx.objectStore(STORE));
    tx.oncomplete = () => resolve(request ? (request.result as T) : undefined);
    tx.onerror = () => reject(tx.error);
  });
}

async function deviceKey(): Promise<CryptoKey> {
  const existing = await idb<CryptoKey>('readonly', (store) => store.get('device-key'));
  if (existing) return existing;
  const created = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt']);
  await idb('readwrite', (store) => {
    store.put(created, 'device-key');
  });
  return created;
}

export async function enrollDeviceMnemonic(mnemonic: string): Promise<void> {
  const key = await deviceKey();
  const iv = randomBytes(12);
  const cipher = new Uint8Array(
    await crypto.subtle.encrypt({ name: 'AES-GCM', iv: asBuffer(iv) }, key, asBuffer(encoder.encode(mnemonic.trim()))),
  );
  await idb('readwrite', (store) => {
    store.put({ iv: Array.from(iv), cipher: Array.from(cipher) }, MNEMONIC_ENTRY);
  });
}

export async function readDeviceMnemonic(): Promise<string | null> {
  const wrapped = await idb<{ iv: number[]; cipher: number[] }>('readonly', (store) => store.get(MNEMONIC_ENTRY));
  const key = await idb<CryptoKey>('readonly', (store) => store.get('device-key'));
  if (!wrapped || !key) return null;
  try {
    const plain = await crypto.subtle.decrypt(
      { name: 'AES-GCM', iv: new Uint8Array(wrapped.iv) },
      key,
      new Uint8Array(wrapped.cipher),
    );
    const phrase = decoder.decode(plain).trim();
    return phrase.split(/\s+/).length >= 12 ? phrase : null;
  } catch {
    return null;
  }
}

/** Sign-out: forget this browser's phrase copy. The server vault stays. */
export async function clearDeviceMnemonic(): Promise<void> {
  await idb('readwrite', (store) => {
    store.delete(MNEMONIC_ENTRY);
  });
}
