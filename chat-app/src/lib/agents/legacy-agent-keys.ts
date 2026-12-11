import { decodeMySoPrivateKey } from '@socialproof/myso/cryptography';
import type { Keypair } from '@socialproof/myso/cryptography';
import {
  MLDSA65Keypair,
  MLDSA65PublicKey,
} from '@socialproof/myso/keypairs/mldsa65';
import { fromHex, normalizeMySoAddress } from '@socialproof/myso/utils';

const DERIVATION_DOMAIN = 'mysocial-agent-v1';

/** Organization-less agents (e.g. a child whose parent row has no org) hash a zero id. */
const ZERO_ORGANIZATION_ID = `0x${'0'.repeat(64)}`;

export interface AgentKeyPath {
  /** `AgenticOrganization` object id the agent belongs to (root agents) or inherits (children). */
  organizationId: string | null;
  /** Per-owner agent slot; the next free slot is the owner's total registered agent count. */
  index: number;
}

export interface DerivedAgentKey {
  keypair: MLDSA65Keypair;
  /** 32-byte ML-DSA-65 seed; this is the `key` the memory server client signs with. */
  seed: Uint8Array;
  publicKey: Uint8Array;
  /** On-chain `derived_address` for `memory::register_sub_agent*`. */
  address: string;
  path: AgentKeyPath;
}

function humanSecretKeyBytes(humanKeypair: Keypair): Uint8Array {
  return decodeMySoPrivateKey(humanKeypair.getSecretKey()).secretKey;
}

function organizationIdBytes(organizationId: string | null): Uint8Array {
  return fromHex(normalizeMySoAddress(organizationId ?? ZERO_ORGANIZATION_ID));
}

function u32BigEndian(value: number): Uint8Array {
  if (!Number.isInteger(value) || value < 0 || value > 0xffffffff) {
    throw new Error(`Agent key index must be a u32, got ${value}`);
  }
  const out = new Uint8Array(4);
  new DataView(out.buffer).setUint32(0, value, false);
  return out;
}

function concatBytes(parts: Uint8Array[]): Uint8Array {
  const total = parts.reduce((sum, p) => sum + p.length, 0);
  const out = new Uint8Array(total);
  let offset = 0;
  for (const part of parts) {
    out.set(part, offset);
    offset += part.length;
  }
  return out;
}

/**
 * Legacy derivation retained only for explicit migration tooling and historical vectors.
 * Never use this for new agents: deriving an agent seed from the login means the service can
 * reconstruct the agent key, breaking the invariant that no signing seed is derivable from a
 * credential.
 *
 * New agents use a random seed encrypted under a random per-account recovery root. The
 * `zklogin-root-v1` custody tier deliberately derives the *root wrap secret* from the login key
 * (so the salt service can reconstruct that wrap), but the root and every agent seed stay random,
 * so no agent key is ever derivable. See `docs/agent-custody-tiers-plan.md`.
 */
export async function deriveAgentKeypair(
  humanKeypair: Keypair,
  path: AgentKeyPath,
): Promise<DerivedAgentKey> {
  const material = concatBytes([
    new TextEncoder().encode(DERIVATION_DOMAIN),
    humanSecretKeyBytes(humanKeypair),
    organizationIdBytes(path.organizationId),
    u32BigEndian(path.index),
  ]);
  const digest = await crypto.subtle.digest('SHA-256', material);
  const seed = new Uint8Array(digest);
  const keypair = MLDSA65Keypair.fromSecretKey(seed);
  const publicKey = keypair.getPublicKey().toRawBytes();
  return {
    keypair,
    seed,
    publicKey,
    address: agentDerivedAddress(publicKey),
    path,
  };
}

/** MySo address of an ML-DSA-65 public key (`blake2b256(0x07 || pk)`), used as `derived_address`. */
export function agentDerivedAddress(publicKey: Uint8Array): string {
  if (publicKey.length !== 1952) {
    throw new Error(`Invalid ML-DSA-65 public key length: ${publicKey.length}`);
  }
  return new MLDSA65PublicKey(publicKey).toMySoAddress();
}

/**
 * Finds the derivation slot that produced `derivedAddress` by scanning indices
 * `0..maxIndex` under `organizationId`. Agent rows from the social server carry the
 * address but not the slot, so this is how a returning session recovers each agent key.
 */
export async function findAgentKeypair(
  humanKeypair: Keypair,
  derivedAddress: string,
  organizationId: string | null,
  maxIndex: number,
): Promise<DerivedAgentKey | null> {
  const want = normalizeMySoAddress(derivedAddress);
  for (let index = 0; index <= maxIndex; index++) {
    const candidate = await deriveAgentKeypair(humanKeypair, {
      organizationId,
      index,
    });
    if (candidate.address === want) {
      return candidate;
    }
  }
  return null;
}
