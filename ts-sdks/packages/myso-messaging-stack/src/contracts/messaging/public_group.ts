/**************************************************************
 * THIS FILE IS GENERATED AND SHOULD NOT BE MANUALLY MODIFIED *
 **************************************************************/
import {
	MoveTuple,
	MoveStruct,
	normalizeMoveArguments,
	type RawTransactionArgument,
} from '../utils/index.js';
import { bcs } from '@socialproof/myso/bcs';
import { type Transaction } from '@socialproof/myso/transactions';
import * as table from './deps/myso/table.js';
const $moduleName = '@local-pkg/messaging::public_group';
export const PublicGroupModerator = new MoveTuple({
	name: `${$moduleName}::PublicGroupModerator`,
	fields: [bcs.bool()],
});
export const PublicGroupConfigKey = new MoveTuple({
	name: `${$moduleName}::PublicGroupConfigKey`,
	fields: [bcs.bool()],
});
export const PublicGroupConfig = new MoveStruct({
	name: `${$moduleName}::PublicGroupConfig`,
	fields: {
		join_mode: bcs.u8(),
		slow_mode_secs: bcs.u32(),
		posting_mode: bcs.u8(),
		member_cap: bcs.u64(),
		bans: table.Table,
		/**
		 * Survives leave and rejoin, so a muted member can't regain `MessagingSender` by
		 * rejoining.
		 */
		muted: table.Table,
	},
});
export const CreatorAllowlistKey = new MoveTuple({
	name: `${$moduleName}::CreatorAllowlistKey`,
	fields: [bcs.bool()],
});
export const CreatorAllowlist = new MoveStruct({
	name: `${$moduleName}::CreatorAllowlist`,
	fields: {
		enabled: bcs.bool(),
		creators: table.Table,
	},
});
export const PublicGroupCreated = new MoveStruct({
	name: `${$moduleName}::PublicGroupCreated`,
	fields: {
		group_id: bcs.Address,
		creator: bcs.Address,
		name: bcs.string(),
		uuid: bcs.string(),
	},
});
export const PublicGroupJoined = new MoveStruct({
	name: `${$moduleName}::PublicGroupJoined`,
	fields: {
		group_id: bcs.Address,
		member: bcs.Address,
		member_count: bcs.u64(),
	},
});
export const PublicGroupLeft = new MoveStruct({
	name: `${$moduleName}::PublicGroupLeft`,
	fields: {
		group_id: bcs.Address,
		member: bcs.Address,
		member_count: bcs.u64(),
	},
});
export const PublicGroupMemberBanned = new MoveStruct({
	name: `${$moduleName}::PublicGroupMemberBanned`,
	fields: {
		group_id: bcs.Address,
		member: bcs.Address,
		until_ms: bcs.u64(),
		by: bcs.Address,
	},
});
export const PublicGroupMemberUnbanned = new MoveStruct({
	name: `${$moduleName}::PublicGroupMemberUnbanned`,
	fields: {
		group_id: bcs.Address,
		member: bcs.Address,
		by: bcs.Address,
	},
});
export const PublicGroupMemberMuted = new MoveStruct({
	name: `${$moduleName}::PublicGroupMemberMuted`,
	fields: {
		group_id: bcs.Address,
		member: bcs.Address,
		muted: bcs.bool(),
		by: bcs.Address,
	},
});
export const PublicGroupModeratorUpdated = new MoveStruct({
	name: `${$moduleName}::PublicGroupModeratorUpdated`,
	fields: {
		group_id: bcs.Address,
		member: bcs.Address,
		is_moderator: bcs.bool(),
		by: bcs.Address,
	},
});
export const PublicGroupConfigUpdated = new MoveStruct({
	name: `${$moduleName}::PublicGroupConfigUpdated`,
	fields: {
		group_id: bcs.Address,
		join_mode: bcs.u8(),
		slow_mode_secs: bcs.u32(),
		posting_mode: bcs.u8(),
		member_cap: bcs.u64(),
		by: bcs.Address,
	},
});
export const PublicGroupCreatorAllowlistUpdated = new MoveStruct({
	name: `${$moduleName}::PublicGroupCreatorAllowlistUpdated`,
	fields: {
		creator: bcs.Address,
		allowed: bcs.bool(),
	},
});
export const PublicGroupCreatorAllowlistToggled = new MoveStruct({
	name: `${$moduleName}::PublicGroupCreatorAllowlistToggled`,
	fields: {
		enabled: bcs.bool(),
	},
});
export interface CreatePublicGroupArguments {
	version: RawTransactionArgument<string>;
	namespace: RawTransactionArgument<string>;
	groupManager: RawTransactionArgument<string>;
	creatorMemoryAccount: RawTransactionArgument<string>;
	name: RawTransactionArgument<string>;
	uuid: RawTransactionArgument<string>;
}
export interface CreatePublicGroupOptions {
	package?: string;
	arguments:
		| CreatePublicGroupArguments
		| [
				version: RawTransactionArgument<string>,
				namespace: RawTransactionArgument<string>,
				groupManager: RawTransactionArgument<string>,
				creatorMemoryAccount: RawTransactionArgument<string>,
				name: RawTransactionArgument<string>,
				uuid: RawTransactionArgument<string>,
		  ];
}
export function createPublicGroup(options: CreatePublicGroupOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [
		null,
		null,
		null,
		null,
		'0x1::string::String',
		'0x1::string::String',
	] satisfies (string | null)[];
	const parameterNames = [
		'version',
		'namespace',
		'groupManager',
		'creatorMemoryAccount',
		'name',
		'uuid',
	];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'create_public_group',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface CreateAndSharePublicGroupArguments {
	version: RawTransactionArgument<string>;
	namespace: RawTransactionArgument<string>;
	groupManager: RawTransactionArgument<string>;
	creatorMemoryAccount: RawTransactionArgument<string>;
	name: RawTransactionArgument<string>;
	uuid: RawTransactionArgument<string>;
}
export interface CreateAndSharePublicGroupOptions {
	package?: string;
	arguments:
		| CreateAndSharePublicGroupArguments
		| [
				version: RawTransactionArgument<string>,
				namespace: RawTransactionArgument<string>,
				groupManager: RawTransactionArgument<string>,
				creatorMemoryAccount: RawTransactionArgument<string>,
				name: RawTransactionArgument<string>,
				uuid: RawTransactionArgument<string>,
		  ];
}
export function createAndSharePublicGroup(options: CreateAndSharePublicGroupOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [
		null,
		null,
		null,
		null,
		'0x1::string::String',
		'0x1::string::String',
	] satisfies (string | null)[];
	const parameterNames = [
		'version',
		'namespace',
		'groupManager',
		'creatorMemoryAccount',
		'name',
		'uuid',
	];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'create_and_share_public_group',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface JoinPublicGroupArguments {
	version: RawTransactionArgument<string>;
	groupLeaver: RawTransactionArgument<string>;
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
}
export interface JoinPublicGroupOptions {
	package?: string;
	arguments:
		| JoinPublicGroupArguments
		| [
				version: RawTransactionArgument<string>,
				groupLeaver: RawTransactionArgument<string>,
				groupManager: RawTransactionArgument<string>,
				group: RawTransactionArgument<string>,
		  ];
}
export function joinPublicGroup(options: JoinPublicGroupOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, null, null, '0x2::clock::Clock'] satisfies (string | null)[];
	const parameterNames = ['version', 'groupLeaver', 'groupManager', 'group'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'join_public_group',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface LeavePublicGroupArguments {
	version: RawTransactionArgument<string>;
	groupLeaver: RawTransactionArgument<string>;
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
}
export interface LeavePublicGroupOptions {
	package?: string;
	arguments:
		| LeavePublicGroupArguments
		| [
				version: RawTransactionArgument<string>,
				groupLeaver: RawTransactionArgument<string>,
				groupManager: RawTransactionArgument<string>,
				group: RawTransactionArgument<string>,
		  ];
}
export function leavePublicGroup(options: LeavePublicGroupOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, null, null] satisfies (string | null)[];
	const parameterNames = ['version', 'groupLeaver', 'groupManager', 'group'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'leave_public_group',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface BanMemberArguments {
	version: RawTransactionArgument<string>;
	groupLeaver: RawTransactionArgument<string>;
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
	member: RawTransactionArgument<string>;
	untilMs: RawTransactionArgument<number | bigint>;
}
export interface BanMemberOptions {
	package?: string;
	arguments:
		| BanMemberArguments
		| [
				version: RawTransactionArgument<string>,
				groupLeaver: RawTransactionArgument<string>,
				groupManager: RawTransactionArgument<string>,
				group: RawTransactionArgument<string>,
				member: RawTransactionArgument<string>,
				untilMs: RawTransactionArgument<number | bigint>,
		  ];
}
export function banMember(options: BanMemberOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, null, null, 'address', 'u64', '0x2::clock::Clock'] satisfies (
		| string
		| null
	)[];
	const parameterNames = ['version', 'groupLeaver', 'groupManager', 'group', 'member', 'untilMs'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'ban_member',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface UnbanMemberArguments {
	version: RawTransactionArgument<string>;
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
	member: RawTransactionArgument<string>;
}
export interface UnbanMemberOptions {
	package?: string;
	arguments:
		| UnbanMemberArguments
		| [
				version: RawTransactionArgument<string>,
				groupManager: RawTransactionArgument<string>,
				group: RawTransactionArgument<string>,
				member: RawTransactionArgument<string>,
		  ];
}
export function unbanMember(options: UnbanMemberOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, null, 'address'] satisfies (string | null)[];
	const parameterNames = ['version', 'groupManager', 'group', 'member'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'unban_member',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface SetMemberMutedArguments {
	version: RawTransactionArgument<string>;
	groupLeaver: RawTransactionArgument<string>;
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
	member: RawTransactionArgument<string>;
	muted: RawTransactionArgument<boolean>;
}
export interface SetMemberMutedOptions {
	package?: string;
	arguments:
		| SetMemberMutedArguments
		| [
				version: RawTransactionArgument<string>,
				groupLeaver: RawTransactionArgument<string>,
				groupManager: RawTransactionArgument<string>,
				group: RawTransactionArgument<string>,
				member: RawTransactionArgument<string>,
				muted: RawTransactionArgument<boolean>,
		  ];
}
export function setMemberMuted(options: SetMemberMutedOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, null, null, 'address', 'bool'] satisfies (string | null)[];
	const parameterNames = ['version', 'groupLeaver', 'groupManager', 'group', 'member', 'muted'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'set_member_muted',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface SetModeratorArguments {
	version: RawTransactionArgument<string>;
	groupLeaver: RawTransactionArgument<string>;
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
	member: RawTransactionArgument<string>;
	isModerator: RawTransactionArgument<boolean>;
}
export interface SetModeratorOptions {
	package?: string;
	arguments:
		| SetModeratorArguments
		| [
				version: RawTransactionArgument<string>,
				groupLeaver: RawTransactionArgument<string>,
				groupManager: RawTransactionArgument<string>,
				group: RawTransactionArgument<string>,
				member: RawTransactionArgument<string>,
				isModerator: RawTransactionArgument<boolean>,
		  ];
}
export function setModerator(options: SetModeratorOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, null, null, 'address', 'bool'] satisfies (string | null)[];
	const parameterNames = [
		'version',
		'groupLeaver',
		'groupManager',
		'group',
		'member',
		'isModerator',
	];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'set_moderator',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface SetJoinModeArguments {
	version: RawTransactionArgument<string>;
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
	joinMode: RawTransactionArgument<number>;
}
export interface SetJoinModeOptions {
	package?: string;
	arguments:
		| SetJoinModeArguments
		| [
				version: RawTransactionArgument<string>,
				groupManager: RawTransactionArgument<string>,
				group: RawTransactionArgument<string>,
				joinMode: RawTransactionArgument<number>,
		  ];
}
export function setJoinMode(options: SetJoinModeOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, null, 'u8'] satisfies (string | null)[];
	const parameterNames = ['version', 'groupManager', 'group', 'joinMode'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'set_join_mode',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface SetSlowModeArguments {
	version: RawTransactionArgument<string>;
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
	slowModeSecs: RawTransactionArgument<number>;
}
export interface SetSlowModeOptions {
	package?: string;
	arguments:
		| SetSlowModeArguments
		| [
				version: RawTransactionArgument<string>,
				groupManager: RawTransactionArgument<string>,
				group: RawTransactionArgument<string>,
				slowModeSecs: RawTransactionArgument<number>,
		  ];
}
export function setSlowMode(options: SetSlowModeOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, null, 'u32'] satisfies (string | null)[];
	const parameterNames = ['version', 'groupManager', 'group', 'slowModeSecs'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'set_slow_mode',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface SetPostingModeArguments {
	version: RawTransactionArgument<string>;
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
	postingMode: RawTransactionArgument<number>;
}
export interface SetPostingModeOptions {
	package?: string;
	arguments:
		| SetPostingModeArguments
		| [
				version: RawTransactionArgument<string>,
				groupManager: RawTransactionArgument<string>,
				group: RawTransactionArgument<string>,
				postingMode: RawTransactionArgument<number>,
		  ];
}
export function setPostingMode(options: SetPostingModeOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, null, 'u8'] satisfies (string | null)[];
	const parameterNames = ['version', 'groupManager', 'group', 'postingMode'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'set_posting_mode',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface SetMemberCapArguments {
	version: RawTransactionArgument<string>;
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
	memberCap: RawTransactionArgument<number | bigint>;
}
export interface SetMemberCapOptions {
	package?: string;
	arguments:
		| SetMemberCapArguments
		| [
				version: RawTransactionArgument<string>,
				groupManager: RawTransactionArgument<string>,
				group: RawTransactionArgument<string>,
				memberCap: RawTransactionArgument<number | bigint>,
		  ];
}
export function setMemberCap(options: SetMemberCapOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, null, 'u64'] satisfies (string | null)[];
	const parameterNames = ['version', 'groupManager', 'group', 'memberCap'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'set_member_cap',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface AllowPublicGroupCreatorArguments {
	Admin: RawTransactionArgument<string>;
	namespace: RawTransactionArgument<string>;
	creator: RawTransactionArgument<string>;
}
export interface AllowPublicGroupCreatorOptions {
	package?: string;
	arguments:
		| AllowPublicGroupCreatorArguments
		| [
				Admin: RawTransactionArgument<string>,
				namespace: RawTransactionArgument<string>,
				creator: RawTransactionArgument<string>,
		  ];
}
export function allowPublicGroupCreator(options: AllowPublicGroupCreatorOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, 'address'] satisfies (string | null)[];
	const parameterNames = ['Admin', 'namespace', 'creator'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'allow_public_group_creator',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface DisallowPublicGroupCreatorArguments {
	Admin: RawTransactionArgument<string>;
	namespace: RawTransactionArgument<string>;
	creator: RawTransactionArgument<string>;
}
export interface DisallowPublicGroupCreatorOptions {
	package?: string;
	arguments:
		| DisallowPublicGroupCreatorArguments
		| [
				Admin: RawTransactionArgument<string>,
				namespace: RawTransactionArgument<string>,
				creator: RawTransactionArgument<string>,
		  ];
}
export function disallowPublicGroupCreator(options: DisallowPublicGroupCreatorOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, 'address'] satisfies (string | null)[];
	const parameterNames = ['Admin', 'namespace', 'creator'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'disallow_public_group_creator',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface SetPublicGroupAllowlistEnabledArguments {
	Admin: RawTransactionArgument<string>;
	namespace: RawTransactionArgument<string>;
	enabled: RawTransactionArgument<boolean>;
}
export interface SetPublicGroupAllowlistEnabledOptions {
	package?: string;
	arguments:
		| SetPublicGroupAllowlistEnabledArguments
		| [
				Admin: RawTransactionArgument<string>,
				namespace: RawTransactionArgument<string>,
				enabled: RawTransactionArgument<boolean>,
		  ];
}
export function setPublicGroupAllowlistEnabled(options: SetPublicGroupAllowlistEnabledOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, 'bool'] satisfies (string | null)[];
	const parameterNames = ['Admin', 'namespace', 'enabled'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'set_public_group_allowlist_enabled',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface IsPublicArguments {
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
}
export interface IsPublicOptions {
	package?: string;
	arguments:
		| IsPublicArguments
		| [groupManager: RawTransactionArgument<string>, group: RawTransactionArgument<string>];
}
export function isPublic(options: IsPublicOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null] satisfies (string | null)[];
	const parameterNames = ['groupManager', 'group'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'is_public',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface JoinModeArguments {
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
}
export interface JoinModeOptions {
	package?: string;
	arguments:
		| JoinModeArguments
		| [groupManager: RawTransactionArgument<string>, group: RawTransactionArgument<string>];
}
export function joinMode(options: JoinModeOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null] satisfies (string | null)[];
	const parameterNames = ['groupManager', 'group'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'join_mode',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface SlowModeSecsArguments {
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
}
export interface SlowModeSecsOptions {
	package?: string;
	arguments:
		| SlowModeSecsArguments
		| [groupManager: RawTransactionArgument<string>, group: RawTransactionArgument<string>];
}
export function slowModeSecs(options: SlowModeSecsOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null] satisfies (string | null)[];
	const parameterNames = ['groupManager', 'group'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'slow_mode_secs',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface PostingModeArguments {
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
}
export interface PostingModeOptions {
	package?: string;
	arguments:
		| PostingModeArguments
		| [groupManager: RawTransactionArgument<string>, group: RawTransactionArgument<string>];
}
export function postingMode(options: PostingModeOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null] satisfies (string | null)[];
	const parameterNames = ['groupManager', 'group'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'posting_mode',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface MemberCapArguments {
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
}
export interface MemberCapOptions {
	package?: string;
	arguments:
		| MemberCapArguments
		| [groupManager: RawTransactionArgument<string>, group: RawTransactionArgument<string>];
}
export function memberCap(options: MemberCapOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null] satisfies (string | null)[];
	const parameterNames = ['groupManager', 'group'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'member_cap',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface IsBannedArguments {
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
	member: RawTransactionArgument<string>;
}
export interface IsBannedOptions {
	package?: string;
	arguments:
		| IsBannedArguments
		| [
				groupManager: RawTransactionArgument<string>,
				group: RawTransactionArgument<string>,
				member: RawTransactionArgument<string>,
		  ];
}
export function isBanned(options: IsBannedOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, 'address', '0x2::clock::Clock'] satisfies (string | null)[];
	const parameterNames = ['groupManager', 'group', 'member'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'is_banned',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface IsMutedArguments {
	groupManager: RawTransactionArgument<string>;
	group: RawTransactionArgument<string>;
	member: RawTransactionArgument<string>;
}
export interface IsMutedOptions {
	package?: string;
	arguments:
		| IsMutedArguments
		| [
				groupManager: RawTransactionArgument<string>,
				group: RawTransactionArgument<string>,
				member: RawTransactionArgument<string>,
		  ];
}
export function isMuted(options: IsMutedOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, null, 'address'] satisfies (string | null)[];
	const parameterNames = ['groupManager', 'group', 'member'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'is_muted',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface MemberCountArguments {
	group: RawTransactionArgument<string>;
}
export interface MemberCountOptions {
	package?: string;
	arguments: MemberCountArguments | [group: RawTransactionArgument<string>];
}
/**
 * People in the group, excluding the `GroupLeaver` and `GroupManager` actor
 * addresses.
 */
export function memberCount(options: MemberCountOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null] satisfies (string | null)[];
	const parameterNames = ['group'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'member_count',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface IsModeratorArguments {
	group: RawTransactionArgument<string>;
	member: RawTransactionArgument<string>;
}
export interface IsModeratorOptions {
	package?: string;
	arguments:
		| IsModeratorArguments
		| [group: RawTransactionArgument<string>, member: RawTransactionArgument<string>];
}
export function isModerator(options: IsModeratorOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, 'address'] satisfies (string | null)[];
	const parameterNames = ['group', 'member'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'is_moderator',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface IsAllowedCreatorArguments {
	namespace: RawTransactionArgument<string>;
	creator: RawTransactionArgument<string>;
}
export interface IsAllowedCreatorOptions {
	package?: string;
	arguments:
		| IsAllowedCreatorArguments
		| [namespace: RawTransactionArgument<string>, creator: RawTransactionArgument<string>];
}
export function isAllowedCreator(options: IsAllowedCreatorOptions) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	const argumentsTypes = [null, 'address'] satisfies (string | null)[];
	const parameterNames = ['namespace', 'creator'];
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'is_allowed_creator',
			arguments: normalizeMoveArguments(options.arguments, argumentsTypes, parameterNames),
		});
}
export interface JoinModeOpenOptions {
	package?: string;
	arguments?: [];
}
export function joinModeOpen(options: JoinModeOpenOptions = {}) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'join_mode_open',
		});
}
export interface JoinModeApprovalOptions {
	package?: string;
	arguments?: [];
}
export function joinModeApproval(options: JoinModeApprovalOptions = {}) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'join_mode_approval',
		});
}
export interface JoinModeClosedOptions {
	package?: string;
	arguments?: [];
}
export function joinModeClosed(options: JoinModeClosedOptions = {}) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'join_mode_closed',
		});
}
export interface PostingAllMembersOptions {
	package?: string;
	arguments?: [];
}
export function postingAllMembers(options: PostingAllMembersOptions = {}) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'posting_all_members',
		});
}
export interface PostingAdminsOnlyOptions {
	package?: string;
	arguments?: [];
}
export function postingAdminsOnly(options: PostingAdminsOnlyOptions = {}) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'posting_admins_only',
		});
}
export interface PermanentBanOptions {
	package?: string;
	arguments?: [];
}
export function permanentBan(options: PermanentBanOptions = {}) {
	const packageAddress = options.package ?? '@local-pkg/messaging';
	return (tx: Transaction) =>
		tx.moveCall({
			package: packageAddress,
			module: 'public_group',
			function: 'permanent_ban',
		});
}
