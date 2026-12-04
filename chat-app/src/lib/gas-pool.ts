/**
 * Gas pool client (mysocial-frontend parity).
 * The browser always calls same-origin /api/gas-pool/*. The gas pool needs a secret bearer token
 * and sends no CORS headers, so a server-side proxy forwards these calls and adds the token:
 * the Vite dev server (vite.config.ts) locally, Caddy (Caddyfile) in production.
 */

import type { ClientWithCoreApi } from '@socialproof/myso/client';

const MYSO_COIN_TYPE = '0x2::myso::MYSO';

/** Default affordability threshold — 0.001 MySo (9 decimals). */
export const GAS_AFFORDABILITY_MIST = 1_000_000;

export interface GasReservationResponse {
  result: {
    sponsor_address: string;
    reservation_id: number;
    gas_coins: Array<{
      objectId: string;
      version: number | string;
      digest: string;
    }>;
  };
  error: null | string;
}

export interface ExecuteTransactionResponse {
  result?: {
    digest?: string;
    effects?: {
      status?: { status?: string; error?: string };
      transactionDigest?: string;
    };
    events?: unknown[];
  };
  effects?: {
    status?: { status?: string; error?: string };
    transactionDigest?: string;
  };
  digest?: string;
  error?: null | string;
}

const GAS_POOL_ENDPOINTS = {
  reserve: '/api/gas-pool/reserve',
  execute: '/api/gas-pool/execute',
} as const;

/**
 * Sum MySo coin balances. On RPC failure returns false (prefer sponsored on public nets).
 */
export async function canAffordGas(
  client: ClientWithCoreApi,
  address: string,
  budget: number = GAS_AFFORDABILITY_MIST,
): Promise<boolean> {
  try {
    let total = 0n;
    let cursor: string | null | undefined = undefined;
    let hasNextPage = true;

    while (hasNextPage) {
      const page = await client.core.listCoins({
        owner: address,
        coinType: MYSO_COIN_TYPE,
        ...(cursor ? { cursor } : {}),
      });
      for (const coin of page.objects) {
        total += BigInt(coin.balance);
      }
      hasNextPage = page.hasNextPage;
      cursor = page.cursor ?? undefined;
      if (!hasNextPage) break;
    }

    return total >= BigInt(budget);
  } catch (error) {
    console.warn('[SmartGas] balance check failed — treating as cannot afford:', error);
    return false;
  }
}

/**
 * Reserve gas coins from the pool.
 * Budget is only for reservation size — do not setGasBudget on the tx.
 */
export async function reserveGas(
  gasBudget: number = 10_000_000,
  reserveDurationSecs: number = 420,
): Promise<GasReservationResponse> {
  const { reserve } = GAS_POOL_ENDPOINTS;
  const response = await fetch(reserve, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      gas_budget: gasBudget,
      reserve_duration_secs: reserveDurationSecs,
    }),
  });

  if (!response.ok) {
    const errorText = await response.text();
    throw new Error(
      `Gas reservation failed: ${response.status} ${response.statusText} - ${errorText}`,
    );
  }

  const data = (await response.json()) as GasReservationResponse;
  if (data.error) {
    throw new Error(`Gas reservation API error: ${data.error}`);
  }
  if (!data.result?.sponsor_address || !data.result.gas_coins?.length) {
    throw new Error('Invalid gas pool reserve response');
  }

  return data;
}

export async function executeSponsoredTransaction(
  reservationId: number,
  txBytes: string,
  userSig: string,
): Promise<ExecuteTransactionResponse> {
  const { execute } = GAS_POOL_ENDPOINTS;
  const response = await fetch(execute, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      reservation_id: reservationId,
      tx_bytes: txBytes,
      user_sig: userSig,
    }),
  });

  if (!response.ok) {
    const errorText = await response.text();
    throw new Error(
      `Sponsored transaction execution failed: ${response.status} ${response.statusText} - ${errorText}`,
    );
  }

  const data = (await response.json()) as ExecuteTransactionResponse;
  if (data.error) {
    throw new Error(`Sponsored transaction API error: ${data.error}`);
  }

  const effects = data.result?.effects || data.effects;
  const status = effects?.status?.status;
  if (status === 'failure') {
    const errorInfo = effects?.status?.error;
    throw new Error(
      errorInfo ? `Transaction failed: ${errorInfo}` : 'Sponsored transaction failed',
    );
  }

  return data;
}

export function extractSponsoredDigest(result: ExecuteTransactionResponse): string {
  return (
    result.result?.digest ||
    result.digest ||
    result.result?.effects?.transactionDigest ||
    result.effects?.transactionDigest ||
    ''
  );
}
