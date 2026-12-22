// Copyright (c) The Social Proof Foundation, LLC.
// SPDX-License-Identifier: Apache-2.0

import { bcs } from '@socialproof/myso/bcs';
import type { ClientWithCoreApi } from '@socialproof/myso/client';
import { deriveObjectID, normalizeMySoAddress } from '@socialproof/myso/utils';

export const ADDRESS_ALIAS_STATE_OBJECT_ID = '0x000000000000000000000000000000000000000000000000000000000000000a';

const AddressAliasesBcs = bcs.struct('AddressAliases', {
	id: bcs.Address,
	aliases: bcs.struct('VecSet', { contents: bcs.vector(bcs.Address) }),
});

export function addressAliasesObjectId(address: string): string {
	return deriveObjectID(
		ADDRESS_ALIAS_STATE_OBJECT_ID,
		'0x2::address_alias::AliasKey',
		bcs.Address.serialize(address).toBytes(),
	);
}

function isNotFound(error: unknown): boolean {
	const message = error instanceof Error ? error.message : String(error);
	return /not found|notExists|does not exist/i.test(message);
}

export async function readAddressAliases(client: ClientWithCoreApi, address: string): Promise<string[] | null> {
	try {
		const { object } = await client.core.getObject({
			objectId: addressAliasesObjectId(normalizeMySoAddress(address)),
			include: { content: true },
		});
		if (object instanceof Error) return null;
		return AddressAliasesBcs.parse(object.content).aliases.contents.map((alias) => normalizeMySoAddress(alias));
	} catch (error) {
		if (isNotFound(error)) return null;
		throw error;
	}
}

export async function isAddressAlias(client: ClientWithCoreApi, owner: string, alias: string): Promise<boolean> {
	const aliases = await readAddressAliases(client, owner);
	return Boolean(aliases?.includes(normalizeMySoAddress(alias)));
}
