/**
 * Rotated recovery phrases, as in the MySocial web app and DripDrop (`lib/account/phrase-alias.ts`).
 *
 * After a phrase is replaced, the new phrase's ML-DSA-65 key is not the account's multisig member:
 * it is an on-chain address alias of the account (`0x2::address_alias`). It signs on its own for the
 * account (the relayer accepts it via `verify_request_sender_or_alias`) and proves itself to the salt
 * service with the account's `AddressAliases` object id.
 */

import type { Keypair } from '@socialproof/myso/cryptography';
import { deriveObjectID, fromHex, normalizeMySoAddress, toHex } from '@socialproof/myso/utils';

import { createBaseMySoRpcClient } from '../messaging-client-factory';
import { isPhraseMember, type StoredAccount } from './social-account';

const ALIAS_STATE_OBJECT_ID = '0xa';
const ALIAS_KEY_TYPE = '0x2::address_alias::AliasKey';
/** Same key as the web app, so a phrase confirmed there is recognized here (same origin only). */
const ROTATED_KEY_PREFIX = 'mysocial_rotated_phrase_key:';

/** The account's `AddressAliases` object, derived from the alias state with `AliasKey(address)`. */
export function aliasesObjectId(address: string): string {
  return deriveObjectID(ALIAS_STATE_OBJECT_ID, ALIAS_KEY_TYPE, fromHex(normalizeMySoAddress(address).slice(2)));
}

type AliasesContents = { aliases?: { fields?: { contents?: unknown }; contents?: unknown } };

/** The account's on-chain aliases; null until aliases are enabled for it. */
export async function accountAliases(address: string): Promise<string[] | null> {
  const object = await createBaseMySoRpcClient().getObject({
    id: aliasesObjectId(address),
    options: { showContent: true },
  });
  const content = object.data?.content;
  if (!content || content.dataType !== 'moveObject') return null;
  const fields = content.fields as AliasesContents;
  const contents = fields.aliases?.fields?.contents ?? fields.aliases?.contents;
  if (!Array.isArray(contents)) return null;
  return contents
    .filter((entry): entry is string => typeof entry === 'string')
    .map((entry) => normalizeMySoAddress(entry));
}

function storage(): Storage | null {
  try {
    return typeof localStorage === 'undefined' ? null : localStorage;
  } catch {
    return null;
  }
}

function publicKeyHex(keypair: Keypair): string {
  return toHex(keypair.getPublicKey().toRawBytes());
}

/** Whether `keypair` is this account's rotated phrase key, as confirmed on this browser. */
export function isRotatedKey(account: StoredAccount, keypair: Keypair): boolean {
  if (account.kind !== 'social' || isPhraseMember(account, keypair)) return false;
  return storage()?.getItem(ROTATED_KEY_PREFIX + account.address.toLowerCase()) === publicKeyHex(keypair);
}

/** The `AddressAliases` object to send with a salt-service signature, when the rotated key signs it. */
export function aliasesObjectIdIfRotated(account: StoredAccount, keypair: Keypair): string | undefined {
  return isRotatedKey(account, keypair) ? aliasesObjectId(account.address) : undefined;
}

/**
 * Check on chain that `keypair` is one of the account's aliases and remember it on this browser.
 * False when it isn't (or the chain can't be read).
 */
export async function confirmRotatedKey(account: StoredAccount, keypair: Keypair): Promise<boolean> {
  if (account.kind !== 'social') return false;
  if (isRotatedKey(account, keypair)) return true;
  const aliases = await accountAliases(account.address).catch(() => null);
  const keyAddress = normalizeMySoAddress(keypair.toMySoAddress());
  if (!aliases?.includes(keyAddress) || keyAddress === normalizeMySoAddress(account.address)) return false;
  storage()?.setItem(ROTATED_KEY_PREFIX + account.address.toLowerCase(), publicKeyHex(keypair));
  return true;
}

/** Whether `keypair` may sign for the account: its phrase member, or a confirmed rotated key. */
export async function keyBelongsToAccount(account: StoredAccount, keypair: Keypair): Promise<boolean> {
  return isPhraseMember(account, keypair) || confirmRotatedKey(account, keypair);
}
