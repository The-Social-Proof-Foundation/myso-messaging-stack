# Public group chats (10K+ members): implementation plan

Status (2026-12-08): **Phase 1 (contracts) done** (121 messaging Move tests passing). **Phase 2 (relayer) done** behind `PUBLIC_GROUPS_ENABLED`, except the multi-machine 10K load test; see [2.0](#20-built-2026-12-08). Owner still runs the framework snapshot and `cargo xclippy`. Phase 3 (TS SDK + chat-app) built; the chat-app needs the SDK published (0.4.0 on npm lacks it). Phase 4 (iOS) built, not yet compiled (owner builds). Phase 5 not started. Covers the Move contracts, relayer, TS SDK + chat-app, and DripDrop iOS.

Updated for ML-DSA-65 (FIPS 204): social accounts are now a 1-of-2 multisig of {zkLogin, ML-DSA-65 phrase key}, sub-agents register ML-DSA-65 keys, and a future `require_pq_authorization` protocol flag will make post-quantum signatures mandatory. See [Signatures (ML-DSA-65)](#signatures-ml-dsa-65).

## Decisions

| # | Question | Decision |
|---|----------|----------|
| 1 | Can signed-out users read public groups? | **Yes.** History, live messages, discovery and `/g/<handle>` pages are public. Joining and posting need a wallet. |
| 2 | Who can create public groups? | **Anyone (human account) can create, like Telegram.** An on-chain creator allowlist exists as an emergency switch: off by default, one admin call turns it on. |
| 3 | Store message history on chain? | **No for v1.** The relayer stores plain text and the sender's signature for every message. On-chain batch anchoring can come later. |
| 4 | Who can join? | **Anyone.** Public groups are open join; admins can still ban. No join approval in v1. |
| 5 | Payments (tips, paid posts, transfers) in public groups? | **No.** The relayer rejects payment message kinds in public groups. |
| 6 | Who verifies message signatures? | **The relayer, on every message at ingest.** Signatures never go out in live delivery or history pages; clients fetch and verify one on request (message info, quote, report, export). An ML-DSA-65 signature is 3,309 bytes, so sending one with every message would add about 1.65 GB/s at 10K members and 50 msg/s. Confirmed by the owner 2026-12-08. See [Signatures (ML-DSA-65)](#signatures-ml-dsa-65). |
| 7 | Can a public group be converted to or from a private one? | **No.** It's public or private from creation. Every private group is E2EE with an `EncryptionHistory`, so a private group could never meet the "no encrypted history" rule, and making a public group private wouldn't hide plain text already published. |

Builds, the framework snapshot and `cargo xclippy` are run by the owner, not by agents.

## Approach

A **public group** is an existing `PermissionedGroup<Messaging>` with a public config attached.

- **On chain:** group, membership, admins, moderators, bans, settings, creator allowlist.
- **Relayer:** messages as signed plain text (`content_encoding: "plain"`), no MLS / encryption keys.
- **Off for public groups:** read receipts, typing, per-member presence, `group.activity` per message, push for every message. These are what grow as members² and break at 10K.

Only the contracts need a protocol release and snapshot.

## What already exists

- Membership is a dynamic-field table (`permissions_table.move`), so 10K+ members on chain is fine.
- `GroupLeaver` holds `PermissionsAdmin` on every group from `messaging::create_group`; it can also grant permissions, giving self-serve join without a new admin object.
- Group handles exist (`group_handle_registry.move`) for `@handle` links.
- The relayer already verifies ML-DSA-65 request and per-message signatures (`auth/schemes.rs`, flag `0x07`; `auth/multisig.rs` accepts ML-DSA-65, Ed25519 and zkLogin members) and checks signature length per scheme (`verify_message_signature`).
- The relayer fans out once per group (per-group channel + Postgres `NOTIFY` across instances), not per member.
- Per-member costs that must be switched off for public groups:
  - presence (`presence_sync.rs` sends every status change to every group),
  - `list_group_receipts` (loads every member's receipt),
  - typing to all members,
  - `group.activity` per message to every inbox,
  - chat-app sidebar loading the whole member list.
- Reads need membership today (`auth/middleware.rs`: GET → `MessagingReader`). Public groups must allow reads without it.

## Scale

No fixed cap. One relayer instance handles roughly 10K–50K people online at once in a group; several instances sharing delivery through Redis pub/sub reach 100K–1M+ members. The limit is people online × messages per second, not member count. Viral joins all write to one shared group object and can hit per-object congestion; reading without joining, client retry with backoff, and (later) sharded membership objects mitigate it.

---

## Phase 1: Contracts (`myso-framework/packages/messaging`) — done

System package: no struct layout changes. New state goes in dynamic fields, behaviour in new functions. Implemented in `sources/public_group.move`, `tests/public_group_tests.move`. For discovery indexing, `group_handle_registry` now emits `GroupHandleSet` / `GroupHandleCleared` and `messaging` emits `GroupNameUpdated` / `GroupDataUpdated` (`value` none on removal; `avatar_url` and `rules` are mirrored).

### 1.1 Public config
New module `public_group.move`. `PublicGroupConfig` lives as a dynamic field on the group, written through `GroupManager` (it has `ObjectAdmin`).

```move
public struct PublicGroupConfig has store {
    join_mode: u8,                // 0 open, 2 closed (1 = approval reserved, not in v1)
    slow_mode_secs: u32,          // enforced by the relayer, max 86,400
    posting_mode: u8,             // 0 all members, 1 admins only (announcements)
    member_cap: u64,              // 0 = unlimited
    bans: Table<address, u64>,    // until_ms; 0 = permanent
    muted: Table<address, bool>,  // survives leave and rejoin
}
```

- `create_public_group(...)` / `create_and_share_public_group`: no encryption key, no initial members, human creator (`assert_human_group_creator`), creator on the allowlist only if the allowlist is enabled. Writes the config and metadata `conversation_kind = public`, emits `PublicGroupCreated`.
- Handle: the SDK calls `messaging::set_group_handle` in the same transaction (the creator holds `GroupHandleAdmin`).
- `member_count(group)` counts people: `permissioned_group::member_count()` minus the `GroupLeaver` and `GroupManager` actor addresses. The member cap and the `member_count` in join/leave events use it. No stored counter, so removals by any path can't make it drift.
- No `make_public` / `make_private` (decision 7).

### 1.2 Creator allowlist
- `Table<address, bool>` as a dynamic field on `MessagingNamespace`, plus an `allowlist_enabled` flag.
- Off by default (no allowlist stored = open creation).
- Admin entry points: `allow_public_group_creator`, `disallow_public_group_creator`, `set_public_group_allowlist_enabled(true)` to restrict creation in an emergency.

### 1.3 Join and leave
- `join_public_group`: anyone can join. Checks the group is public, `join_mode = open`, under cap, not paused, caller not banned (an expired ban is cleared). Grants `MessagingReader`, plus `MessagingSender` unless the caller is muted, via `group_leaver::grant<T, P>` (package fn calling `object_grant_permission`). Emits `PublicGroupJoined`.
- `join_mode = closed` lets admins pause new joins (e.g. during a raid).
- `leave_public_group`: wraps `messaging::leave`, emits `PublicGroupLeft`.

### 1.4 Moderation
- `PublicGroupModerator` permission (granted with `MessagingDeleter`) via `set_moderator` (admin only): delete others' messages, ban/mute; can't act on admins or other moderators.
- `ban_member(member, until_ms)` / `unban_member`: removes the member, stores the ban in `bans`.
- `set_member_muted(member, muted)`: records the mute in `muted` and revokes / restores `MessagingSender`. Works on non-members too, and applies when they join.
- `set_slow_mode`, `set_posting_mode`, `set_member_cap`, `set_join_mode` (admin), each emitting an event.
- Pins and rules via existing metadata keys (`pinned_message_id`, `rules`) under `MetadataAdmin`.

### 1.5 Tests (`messaging/tests/public_group_tests.move`)
Done (30 tests): create (allowlisted / not), join / leave / rejoin, banned can't join, expired ban can, unban, cap counts people only, private not joinable, closed join mode refuses joins, non-admin can't ban, mute or change settings, moderator limits, `member_count` across join / leave / ban, mute survives leave and rejoin, mute of a non-member applies on join, allowlist toggle.

Owner runs the framework snapshot and `cargo xclippy`.

## Phase 2: Relayer (`myso-messaging-stack/relayer`)

### 2.0 Built (2026-12-08)
Separate pipeline, so the encrypted private-message path is unchanged. The relayer suite (371 tests) passes with no warnings; the Postgres tests (`public_groups_postgres_test`, migrations, storage) and Redis tests pass against throwaway local servers.

- **Storage** (`migrations/036`–`038`, `storage/public_groups.rs`): `public_groups`, `public_messages` (per-group `seq`, unique `(group, sender, nonce)` for idempotent retries, `hidden_at`, `attachments`), `public_message_signatures`, `signer_keys`, `public_reports`, `public_attachments`. In-memory and Postgres stores; 20 concurrent posts get distinct `seq`s.
- **Chain mirror** (`services/event_parser.rs`, `services/public_groups.rs`, `membership_sync.rs`): created / joined / left / banned / moderator / config events, handle and metadata events (`avatar_url`, `rules`, `link_allowlist`), and `PermissionsAdmin` grants. No join/leave system messages or invite notify for public groups; a self-join publishes `group.discovered` with reason `joined`. The events rebuild path replays public-group checkpoints first.
- **Auth**: `auth_middleware` split into `authenticate` + permission check; `signed_request_middleware` verifies the signer only.
- **Routes** (only when `PUBLIC_GROUPS_ENABLED=true`):

  | Route | Auth | Notes |
  |---|---|---|
  | `GET /v1/public-groups?query=&sort=trending\|members\|new&cursor=&limit=` | none | discovery (reported groups drop out), CDN-cacheable 5 s |
  | `GET /v1/public-groups/{id}`, `/v1/public-groups/by-handle/{handle}` | none | |
  | `GET /v1/public-groups/{id}/messages?before_order=\|after_order=&limit≤50` | none | `has_more`; deleted or hidden messages keep their slot with content withheld |
  | `GET /v1/public-groups/{id}/members?cursor=&role=staff` | none | 100 per page |
  | `GET /v1/public-groups/{id}/online-count` | none | all instances with `REDIS_URL`, else this instance |
  | `GET /v1/public-groups/{id}/ws?after_order=` | none | `public_message.created` / `.deleted` / `.restored`; `resync` + close when a reader lags; 3 per IP |
  | `GET /v1/public-messages/{id}/signature` | none | canonical string, base64 key and signature, multisig key + member index |
  | `GET /v1/public-attachments/{id}` | none | served while its message is visible (or 1 h before posting); immutable cache, `nosniff` |
  | `POST /v1/public-messages` | signed | `MessagingSender`, ML-DSA-65 only (`PQ_SIGNATURE_REQUIRED`), `ANNOUNCEMENTS_ONLY`, slow mode and limits (429 + `Retry-After`), new-account rules |
  | `POST /v1/public-messages/delete` | signed | author, staff or `MessagingDeleter` |
  | `POST /v1/public-messages/report` | signed | members; `{message_id?, reason, note?}` |
  | `POST /v1/public-attachments` | signed | `{mime_type, data}`; JPEG / PNG / GIF / WebP ≤ 10 MB, MP4 / MOV ≤ 50 MB; bytes must match the type |
  | `GET /internal/public-reports`, `POST /internal/public-reports/resolve` | service secret | review queue; `dismiss` restores, `remove` deletes the message / keeps the group hidden |

- **Push:** every message by default (`all`, the same default as encrypted chats); members who set the group to `mentions` only get messages that mention them or reply to them; `none` mutes; staff posts in announcements-only groups go to every member. `mentions` is a `notification_mode` for public groups only. Payload `message_kind = "public"` with the plain-text wire.
- **Busy groups bundle automatically** (`services/public_push.rs`): the relayer averages each group's intended pushes over 10 s. A group over 1,000 pushes/s, or any group over 100/s while all public groups together are over 5,000/s, switches to bundled: members who want every message get one "N new messages" push (`message_kind = "public_digest"`) every 30 s, while mentions, replies and announcements still push per message. After the rate stays under 250/s (and the global rate under 2,000/s) for 60 s, the group goes back to a push per message and anything still bundled goes out at once; a group that goes quiet leaves bundling on its own the same way. With `REDIS_URL` the rates, state and digests are shared by every relayer instance (atomic Lua scripts, keys `pg:push:*`), so a group's rate covers all its messages and each digest goes out once; without Redis it's per instance. Redis errors fall back to direct pushes.
- **Badges follow the same setting:** `all` counts every unread message, `mentions` counts unread messages that mention or reply to you (`GET /v1/public-groups/:id/addressed/:address?after_order=`, capped at 100), `none` counts nothing. This applies to row badges, the Messages tab badge and the app icon.
- **Reports:** a message reported by 3 members is hidden until reviewed; a group with ≥ 10 open reports or reporters > 1% of members leaves discovery (its link and feed still work).
- **New-account rules** (`services/account_age.rs`, profile `created_at` from the social server, `ACCOUNT_AGE_RULES_ENABLED`): under 7 days no links outside the group's `link_allowlist`; under 24 h one post per 30 s. No profile = brand new; a failed lookup fails open.
- **Guards on private endpoints:** `POST`/`PUT /messages` refuse public groups; typing is never broadcast; presence and receipt lists refuse public groups; own receipts are stored but not fanned out; wallet presence skips public groups.
- **Limits** (`services/public_limits.rs`): the tables below, in memory or shared through Redis (`REDIS_URL`); Redis errors fail open.
- **Realtime:** each public group's readers are split over 16 broadcast shards, each fed by its own task, and every frame is serialized once. Inbox `group.activity` at most once per 5 s per group. Postgres `NOTIFY` (ids only) carries messages, hides and restores across instances.

**Load test** (`examples/public_group_load.rs`, relayer + readers + 150 ML-DSA posters on one 14-core Mac):

| Readers | msg/s | Frames/s | Delivered | p99 |
|---|---|---|---|---|
| 5,000 | 50 | 250K | 100% | 46 ms |
| 7,500 | 50 | 375K | 100% | 75 ms |
| 10,000 | 25 | 250K | 100% | 47 ms |
| 10,000 | 50 | 500K | ~34% | 2.1 s |

The cliff follows total frames per second, not reader count, and `sys` time dominates: the readers share the machine's loopback and kernel with the relayer. **10K × 50 msg/s still needs a run with readers on separate machines** before calling the target met.

Not built (decided): a Redis message bus (`REALTIME_BUS=redis`). Postgres `NOTIFY` carries ids only, so it holds up until a group sustains hundreds of messages per second; revisit with the multi-machine load test.

### 2.1 Tracking
- `event_parser.rs` / `membership_sync.rs`: parse created, joined, left, banned, unbanned, config updated.
- Tables: `public_groups` (id, handle, name, avatar, member_count, settings, last_message_at, message rate, hidden flag), `public_group_bans`. Mirrors; the chain is authoritative.

### 2.2 Access (`auth/middleware.rs`, `ws_auth.rs`)
- Public groups: **read** (history, WS subscribe) open to everyone, signed-out readers on a strict per-IP rate limit. **Post** needs `MessagingSender`, no ban, posting mode allows it, slow mode passes.
- `AuthContext.is_public` so handlers can branch.

### 2.3 Plain-text messages (`handlers/messages`)
- `content_encoding: "plain"`, required for public groups and rejected for private ones: `text` (≤ 4,000 chars), plain attachment references, existing kinds (`text`, `post`, `poll`, `event`).
- `message_signature` mandatory, as `signature_version = 3` (plain): see [Signatures (ML-DSA-65)](#signatures-ml-dsa-65) for the canonical payload, keys and sizes.
- Skipped: MLS commit checks, sealed envelopes, notification envelopes, payment kinds, key versions.
- `message_gate.rs`: per-wallet rate limit per group, slow mode, duplicate / flood detection, link / spam / keyword filters with a per-group allowlist.

### 2.4 Per-member traffic off (public groups, or private groups over ~500 members)

| Feature | Public groups |
|---|---|
| Read receipts / `list_group_receipts` | Off; own read watermark only |
| Typing | Off above ~50 online, otherwise throttled |
| Presence | Aggregate "N online", recomputed every 30 s |
| `group.activity` to inboxes | Combined, ≤ 1 per group per 5–10 s, only to members with the group in their inbox |
| Unread counts | Latest order − watermark (verify `unread_counts.rs` works this way) |
| Push | Default every message; admin announcements to all. Groups pushing too fast switch to a 30 s "N new messages" digest until they calm down |

### 2.5 Delivery (`services/realtime`)
- Larger buffers for public groups; drop slow WebSocket readers (they catch up from history) instead of blocking the group.
- Live messages go out without `signature` or the sender's public key (decision 6): text, sender address, `key_id`, ids and timestamps only.
- Postgres `NOTIFY` to start; Redis pub/sub option (`REALTIME_BUS=redis`) when rates reach hundreds of messages per second. Payloads carry IDs only.
- In-memory cache of the latest page per public group.

### 2.6 Discovery and members
- `GET /public-groups?query=&sort=trending|members|new&cursor=`, `/public-groups/{id}`, `/public-groups/by-handle/{handle}`
- `GET /groups/{id}/members?cursor=&role=admin` (paginated), `/groups/{id}/online-count`
- Hide flagged groups.

### 2.7 Moderation
- `DELETE /messages/{id}` for admins and moderators in public groups.
- Reports via `handlers/reports.rs` with `scope = public_group`, plus an admin review queue.
- Optionally stop serving a banned user immediately, before the ban transaction is final.

### 2.8 Tests
- Signed-out can read but not post; member can post; banned refused; slow mode → 429 with `retry_after`; rate limit; encrypted fields rejected in public groups and plain text in private; no receipts / presence / typing in public groups.
- Signatures: ML-DSA-65 senders (phrase key, sub-agent) accepted; zkLogin-ephemeral and other non-ML-DSA-65 senders refused; wrong length, a non-v3 payload or tampered text rejected; `GET …/signature` returns what was signed.
- Load test: 10K WebSocket subscribers in one group, 50 msg/s, ML-DSA-65 senders. Target p99 delivery under 500 ms on one instance.

## Phase 3: TS SDK and chat-app (`myso-messaging-stack`)

### 3.0 Built (2026-12-08)

**SDK** (`ts-sdks/packages/myso-messaging-stack`, `src/public-groups.ts`; codegen added `contracts/messaging/public_group.ts`):
- `client.messaging.publicGroups.call` / `.tx`: create (with handle and group data, shared in the same transaction), join, leave, ban, unban, mute, moderator, join mode, slow mode, posting mode, member cap, group data.
- `PublicGroupsRelayer` (also `client.messaging.publicGroups.relayer`): discovery, group by id / handle, history, members, one wallet's standing, online count, joined groups, signature fetch, attachment URL; signed send, delete, report, upload; `subscribe()` live feed (created / withheld / restored / resync).
- `canonicalV3`, `signPublicMessage` (ML-DSA-65 only; social accounts sign with the phrase member; anything else throws `PqSignatureRequiredError`), `verifyPublicMessage` (canonical match, ML-DSA-65 signature through `@socialproof/myso`, key bound to the sender or its multisig), `canSignPublicMessages`.
- `NotificationMode` gains `mentions`.
- Tests: 9 unit tests (canonical string pinned to the same vector as the relayer's `canonical_cross_language_vector`), and 7 against the real relayer (`test/integration/mls-relayer/public-groups.test.ts`, run with `pnpm test:mls-relayer` after `cargo build --example mls_e2e_server`).

**Relayer additions for clients:** `GET /v1/public-groups/{id}/members/{address}` (one wallet's standing), `GET /v1/users/public-groups` (wallet-signed: joined groups); `/v1/member-conversations` no longer lists public groups.

**chat-app:**
- `/explore`: search, sort (active / largest / new), "Your groups", create dialog (name, @handle checked against the registry rules and taken handles, rules within the 256-byte metadata limit).
- `/g/:ref` (handle or id): works signed out; header with members · online and share link; history with "Load earlier"; live feed with resync catch-up; message menu (reply, verify signature, report, delete, and mute / ban for staff); composer with `@username` mentions, up to 4 image / video attachments, slow-mode countdown, and messages for every 429 code; join bar, closed-group and announcements-only states; "restore your phrase key" when the signer can't sign ML-DSA-65; settings for notifications (every message / mentions and replies / off) and, for staff, slow mode, announcements only, open to new members, member cap and rules.
- "Explore" link in the header.
- Type-checks against the local SDK build; 5 helper tests pass against it. Against npm 0.4.0 the chat-app won't build until the SDK is published and the dependency bumped. Not yet exercised in a browser.

Also built: joined public groups merged into the sidebar's chat list, ordered by last activity with the encrypted chats ("Public group · N members", unread = latest order − this device's read position); a member dialog (staff first, paged; admins appoint / remove moderators, staff mute / ban members). The relayer now tracks moderators apart from admins (`migrations/039`, `moderators` on groups, `admin` / `moderator` in the standing endpoint), and only admins see group settings.

Still to do in Phase 3: a browser pass once the SDK is published.

### 3.1 TS SDK (`ts-sdks/packages/myso-messaging-stack`)
- Tx builders: `createPublicGroupTx` (with `set_group_handle` in the same transaction), `joinPublicGroupTx`, `leavePublicGroupTx`, `banMemberTx`, `setMutedTx`, `setModeratorTx`, `setSlowModeTx`, `setPostingModeTx`, `setJoinModeTx`, `setMemberCapTx`. Regenerate codegen.
- Relayer client: `listPublicGroups`, `getPublicGroup(ByHandle)`, `listMembers`, `sendPlainMessage` (signs), `onlineCount`.
- `verifyPlainMessage(msg)`: fetches the signature and key, rebuilds the v3 canonical payload, verifies ML-DSA-65 through `@socialproof/myso`. Built as `verifyPublicMessage` / `PublicGroupsRelayer.verify`; runs on request only.
- `sendPlainMessage` signs with the ML-DSA-65 phrase key; without it, the app prompts phrase-key recovery instead of posting.

### 3.2 chat-app
- **Discovery:** "Explore groups" page; routes `/g/:handle`, `/g/:id`; works signed out.
- **Thread:** plain-text path in `useMessages` and the thread components; read-only with a "Join" bar for non-members; "N members · M online"; slow-mode countdown; announcement-only lock; no typing / receipts / presence.
- **Join / leave:** gas pool (`resolve-gas-payment.ts`, `gas-pool.ts`), optimistic "joining…" state.
- **Members:** paginated / virtual list replacing `useSidebarGroupMembers` full load.
- **Admin panel:** settings, moderators, bans, report queue, pins.
- **Message menu:** report; delete / ban for moderators.
- **Create:** "Public group" option with handle picker.
- **Inbox:** joined public groups with watermark unread; per-group notifications All (default) / Mentions / None.
- Hook tests (paging, slow mode, read-only, signature checks).

## Phase 4: DripDrop iOS (`ios/ProjectYZ`)

### 4.0 Built (2026-12-08)

Not compiled or run yet: the owner builds the app. The pure-Foundation models were compiled and checked on macOS; everything else was checked against the APIs it calls.

- **Services** (`Services/Messaging/`):
  - `MessagingPublicGroupModels.swift`: wire types (handles the relayer's nanosecond timestamps).
  - `MessagingPublicGroupService.swift`: discovery, group by id / handle, history, standing, online count, members, joined groups, signature fetch, attachment URLs; v3 canonical payload and ML-DSA-65 signing with the account's phrase member (no phrase key → `pqSignatureRequired`); send, upload, delete, report; verification reusing `MessagingRelayerAuth`'s ML-DSA and multisig sender checks; per-device read positions.
  - `MessagingPublicGroupChain.swift`: create (handle and rules, shared in one transaction), join, leave, ban, mute, moderator, join mode, slow mode (u32 as raw BCS), posting mode, member cap, rules; gas through `MessagingCreateGroupService.execute`.
  - `MessagingPublicGroupFeed.swift`: live frames over `URLSessionWebSocketTask`, pings inside the 15-minute idle window, resync on drop.
  - `MessagingPublicInboxService.swift`: joined groups for the Messages inbox; refreshed on inbox appear, pull to refresh and join / leave; `group.activity` for a joined public group bumps its order and time here instead of the encrypted inbox path. Unread in groups whose notifications aren't off is added to the Messages tab badge and app icon (`MessagingInboxService.setPublicUnread`); a group first seen on a device starts caught up. Public pushes bump the icon badge in the notification extension.
  - `MessagingDerive.groupHandleRegistryId()`; `NotificationMode.mentions`.
- **Views** (`Views/Authenticated/Message/`):
  - `ChatInboxView`: joined public groups are merged into the Messages list, ordered by last activity alongside encrypted chats ("Public group · N members", "· Muted" when notifications are off, unread badge, swipe to leave, mute / unmute or clear, included in search).
  - `PublicGroupsView`: discovery only (search, sort, create).
  - `PublicGroupView` + `PublicGroupThreadModel`: header (members · online, rules), paged history, live feed with catch-up, join / leave, composer (mentions, up to 4 photos / videos, slow-mode countdown, 429 messages), states for signed-out, closed, muted, announcements-only and no phrase key; message menu (reply, verify, copy, report, delete, mute / ban for staff); share link.
  - `PublicGroupSheets`: create, settings (notifications every message / mentions and replies / off; admins: slow mode, announcements only, open to new members, member limit, rules), members (staff first; admins appoint moderators, staff mute / ban).
- **Navigation:** `AppRoute.publicGroups` / `.publicGroup(ref:)`; globe button in the Messages inbox; `dripdrop://g/<ref>` and `https://dripdrop.social/g/<ref>` (AASA `/g/*` added in `ios/` and `dripdrop-frontend/public/.well-known/`).
- **Push:** the notification extension shows a public message's plain text; tapping opens the group (`PushPayloadClassifier.publicGroupId`).
- **Tests:** `DripDropTests/Services/Messaging/MessagingPublicGroupTests.swift` pins the same canonical vector as the relayer and SDK, plus mentions, handles, decoding and error text.

Deviations from 4.1–4.2: public groups get their own SwiftUI screens rather than a public mode inside `ChatThreadViewController` (16K lines, encrypted pipeline). Joined groups are in the encrypted inbox list as planned, and count toward the tab and icon badges unless muted.

Still to do: build and run (owner), the DripDrop web `/g/<handle>` fallback page for people without the app, and a pass on the thread's look against the encrypted chat UI.

### 4.1 Services (`Services/Messaging`)
- `MessagingPublicGroupService.swift`: discovery, lookup by handle, join / leave via `GasSponsorshipService`, admin actions (ban, slow mode, posting / join mode, cap, moderators).
- `MessagingCreateGroupService`: `createPublicGroup(name:handle:avatar:rules:)`.
- `MessagingMessageStore`: plain-text path skipping `MessagingMlsService`, `MessagingEncryptionService`, sealed previews and `MessagingPlaintextCache`; ring buffer of latest messages per group.
- Sending: sign the v3 canonical payload with the ML-DSA-65 phrase key (prompt phrase-key recovery if the device only has a zkLogin session), `content_encoding = plain`, handle 429 with a countdown.
- "Verify" in message info: fetch the signature and verify on device; no per-message verification in the thread.
- `MessagingGroupStore` / `MessagingInboxService` / `MessagingGroupDiscovery`: joined public groups only, watermark unread.
- `MessagingDeepLinkRouter`: `dripdrop://g/<handle>`, `https://dripdrop.social/g/<handle>`.
- Per-group push setting via `MessagingConversationPrefsCache` (default All).

### 4.2 UI (`Views/Authenticated/Message`)
- Discover "Public groups" in `ChatInboxView` or Explore: search, trending, group cards (avatar, name, @handle, members, recent messages, Join).
- `ChatThreadViewController` public mode: read-only preview + Join bar, "N members · M online", slow-mode countdown, announcement lock, no typing / receipts / presence, long-press report / delete / ban / mute.
- `ChatGroupDetailsView`: rules, handle and share, notifications, leave, paginated members.
- `GroupMemberAdminSheet`: ban / unban, promote moderator, slow mode, posting / join mode, cap.
- `CreateConversationSheet`: "Public group" toggle with handle picker.
- Performance: pre-sized cells, paged history, ~500 messages kept in memory per thread, batched updates for busy groups.

### 4.3 Tests
Swift Testing for slow-mode timing, mention-only push routing, signature checks, deep-link parsing. Owner runs builds.

## Signatures (ML-DSA-65)

Every public-group message is signed with ML-DSA-65. There is no classical fallback.

### Which key signs
| Sender | Signs with |
|---|---|
| Social account | ML-DSA-65 phrase key (the multisig member at index 1) |
| Sub-agent | Its registered ML-DSA-65 key (`memory::register_sub_agent` checks it derives the agent's address) |
| Plain wallet | Its ML-DSA-65 key |

- The relayer rejects a public-group message whose request was authenticated by a zkLogin ephemeral key or any other non-ML-DSA-65 key. A signed-in user without their phrase key can read and join, and the app asks them to recover the phrase key before posting.
- Join, leave and moderation transactions follow the protocol's own signature rules; nothing extra here. The gas pool's sponsor key must be ML-DSA-65 before `require_pq_authorization` turns on, or sponsored joins fail.

### Canonical payload (`signature_version = 3`)
```
myso-public-msg:v3:{group_id}:{kind}:{blake2b256(text) hex}:{shared_post_address}:{reply_to}:{mentions}:{attachments}:{nonce}:{created_at_ms}
```
- Signed as a MySo personal message, like every relayer signature. Absent fields are empty strings; `mentions` are lowercase full addresses, sorted, deduplicated and comma-joined; `attachments` are `id;mime_type;size;hash` (hash = hex blake2b-256 of the bytes) in message order, comma-joined, at most 4; `kind` is `text`, `post` or `poll`; `nonce` is 32–64 hex.
- The text is hashed, so a 4,000-character message and a 10-character one sign the same-size payload.
- The domain prefix keeps a public-group signature from verifying as a private-message signature, and the reverse.
- The relayer rejects `created_at_ms` more than 5 minutes from its clock.
- Public groups accept only v3; private groups never accept v3.

### Size and delivery
An ML-DSA-65 public key is 1,952 B and a signature 3,309 B. Sending each signature with each message to 10K online members at 50 msg/s would add about 1.65 GB/s of fanout from one instance, so signatures never go out with messages:
- **Ingest:** clients send `message_signature` base64-encoded (4.4 KB, not 6.6 KB as hex). The relayer verifies before storing; well under a millisecond per message natively.
- **Storage:** `public_message_signatures (message_id, key_id, signature)`, kept apart from the message rows so history queries don't read it. Keys are stored once in `signer_keys (key_id = blake2b256(0x07 ∥ public key), public_key)`. Signatures are kept for the life of the message.
- **Delivery:** history pages and WebSocket messages carry `key_id`, never the signature or key.
- **On request:** `GET /v1/public-messages/{id}/signature` returns the canonical string, public key and signature (plus the multisig key and member index for social accounts) for client verification. Strict rate limit for signed-out callers.
- **Exports and reports** include signatures, so a report can be checked independently of the relayer.

Traffic per instance at the load-test target (10K online, 50 msg/s):

| | Per second |
|---|---|
| Signatures uploaded (ingest) | about 220 KB |
| Message fanout (text only) | about 0.25 GB |
| Signatures in fanout | 0 |

## Phase 5: Rollout

1. Contracts merged (done); owner regenerates snapshot and runs `cargo xclippy`; deploy to testnet.
2. Relayer behind `PUBLIC_GROUPS_ENABLED`; run the 10K-subscriber load test.
3. Publish SDK; ship chat-app.
4. iOS TestFlight behind a feature flag.
5. Open creation, 10–20 test groups.
6. Open creation (admin call) once auto-moderation and the report queue are staffed.

## Effort (rough)

| Part | Estimate |
|---|---|
| Contracts + tests (incl. allowlist) | Done |
| Relayer | Done; multi-machine load test left |
| Relayer Redis delivery option | 2–3 days |
| TS SDK + chat-app | 1.5 weeks |
| iOS | 2 weeks |
| Load testing + hardening | 3–5 days |

About 5–7 weeks for one person, or 3–4 weeks with relayer and clients in parallel once the contract API is fixed.

## Rate limits and abuse thresholds (v1 defaults)

Starting values, configurable in the relayer. Tune them from launch data.

### Signed-out readers (per IP)

| Limit | Value |
|---|---|
| History requests | 60 / min, burst 20 |
| History page size | max 50 messages |
| Discovery / search | 30 / min |
| WebSocket connections | 3 at once |
| Groups subscribed per connection | 10 |
| Idle WebSocket | closed after 15 min without activity |
| Reconnects | 10 / min |
| Repeated 429s | more than 20 in 10 min → blocked 15 min |

- Discovery results and each group's latest page are cached at the CDN for 5 s, so a busy group page doesn't hit the relayer per visitor.
- IP and ASN blocklist for repeat offenders.

### Signed-in members (per wallet)

| Limit | Value |
|---|---|
| Messages per group | 5 per 10 s, plus the group's slow mode |
| Messages across all groups | 30 / min |
| Same text repeated | 3 times in 60 s → rejected |
| Mentions per message | 5 |
| Links | accounts under 7 days old can't post links (group link allowlist excepted) |
| New accounts (under 24 h) | 1 message per 30 s |
| Spam rejections | 3 in 5 min → muted 10 min in that group |
| Groups joined | 20 per hour |

### Reports

- A message reported by 3 different members is hidden until reviewed.
- A group with 10 or more open reports, or reports from more than 1% of its members, is hidden from discovery until reviewed.
- Every report goes to the review queue (`handlers/reports.rs`, `scope = public_group`).

## Operations

- **Report queue:** staffed by Brandon (owner), from launch through open creation: reviews reports and takes action.

## Open

- None.
