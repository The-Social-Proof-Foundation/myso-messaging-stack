# Public group chats (10K+ members): implementation plan

Status: planned, not started. Covers the Move contracts, relayer, TS SDK + chat-app, and DripDrop iOS.

## Decisions

| # | Question | Decision |
|---|----------|----------|
| 1 | Can signed-out users read public groups? | **Yes.** History, live messages, discovery and `/g/<handle>` pages are public. Joining and posting need a wallet. |
| 2 | Who can create public groups? | **Anyone (human account) can create, like Telegram.** An on-chain creator allowlist exists as an emergency switch: off by default, one admin call turns it on. |
| 3 | Store message history on chain? | **No for v1.** The relayer stores plain text; every message carries the sender's signature and clients verify it. On-chain batch anchoring can come later. |
| 4 | Who can join? | **Anyone.** Public groups are open join; admins can still ban. No join approval in v1. |
| 5 | Payments (tips, paid posts, transfers) in public groups? | **No.** The relayer rejects payment message kinds in public groups. |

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

## Phase 1: Contracts (`myso-framework/packages/messaging`)

System package: no struct layout changes. New state goes in dynamic fields, behaviour in new functions.

### 1.1 Public config
New module `public_group.move`. `PublicGroupConfig` lives as a dynamic field on the group, written through `GroupManager` (it has `ObjectAdmin`).

```move
public struct PublicGroupConfig has store {
    join_mode: u8,          // 0 open, 2 closed (1 = approval reserved, not in v1)
    slow_mode_secs: u32,    // enforced by the relayer
    posting: u8,            // 0 all members, 1 admins only (announcements)
    member_cap: u64,        // 0 = unlimited
    member_count: u64,
}
```

- `create_public_group(...)`: no encryption key, no initial members, human creator (`assert_human_group_creator`), creator on the allowlist only if the allowlist is enabled. Writes the config and metadata `conversation_kind = public`; optionally sets a handle.
- `make_public` / `make_private` (needs `PermissionsAdmin`). An E2EE group with history can't be made public.

### 1.2 Creator allowlist
- `Table<address, bool>` as a dynamic field on `MessagingNamespace`, plus an `allowlist_enabled` flag.
- Off by default (no allowlist stored = open creation).
- Admin entry points: `allow_public_group_creator`, `disallow_public_group_creator`, `set_public_group_allowlist_enabled(true)` to restrict creation in an emergency.

### 1.3 Join and leave
- `join_public_group`: anyone can join. Checks the group is public, `join_mode = open`, under cap, not paused, caller not banned. Grants `MessagingReader` + `MessagingSender` via `group_leaver::join<T>` (new package fn calling `object_grant_permission`). Increments `member_count`, emits `PublicGroupJoined`.
- `join_mode = closed` lets admins pause new joins (e.g. during a raid).
- `leave_public_group`: wraps `messaging::leave` and decrements `member_count`.

### 1.4 Moderation
- `PublicGroupModerator` permission: delete others' messages, ban/mute; can't change admins.
- `ban_member(member, until_ms)` / `unban_member`: removes the member, stores the ban in a `Table<address, u64>`.
- `set_slow_mode`, `set_posting_mode`, `set_member_cap`, `set_join_mode` (admin), each emitting an event.
- Pins and rules via existing metadata keys (`pinned_message_id`, `rules`) under `MetadataAdmin`.

### 1.5 Tests (`messaging/tests/public_group_tests.move`)
Create (allowlisted / not), join / leave / rejoin, banned can't join, expired ban can, cap, private not joinable, closed join mode refuses joins, non-admin can't ban or change settings, E2EE group can't go public, `member_count` stays right, allowlist toggle.

Owner runs the framework snapshot and `cargo xclippy`.

## Phase 2: Relayer (`myso-messaging-stack/relayer`)

### 2.1 Tracking
- `event_parser.rs` / `membership_sync.rs`: parse created, joined, left, banned, unbanned, config updated.
- Tables: `public_groups` (id, handle, name, avatar, member_count, settings, last_message_at, message rate, hidden flag), `public_group_bans`. Mirrors; the chain is authoritative.

### 2.2 Access (`auth/middleware.rs`, `ws_auth.rs`)
- Public groups: **read** (history, WS subscribe) open to everyone, signed-out readers on a strict per-IP rate limit. **Post** needs `MessagingSender`, no ban, posting mode allows it, slow mode passes.
- `AuthContext.is_public` so handlers can branch.

### 2.3 Plain-text messages (`handlers/messages`)
- `content_encoding: "plain"`, required for public groups and rejected for private ones: `text` (≤ 4,000 chars), plain attachment references, existing kinds (`text`, `post`, `poll`, `event`).
- `message_signature` mandatory over `group_id ∥ text hash ∥ nonce ∥ timestamp`.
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
| Push | Default mentions and replies; admin announcements to all, batched via the push outbox |

### 2.5 Delivery (`services/realtime`)
- Larger buffers for public groups; drop slow WebSocket readers (they catch up from history) instead of blocking the group.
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
- Load test: 10K WebSocket subscribers in one group, 50 msg/s. Target p99 delivery under 500 ms on one instance.

## Phase 3: TS SDK and chat-app (`myso-messaging-stack`)

### 3.1 TS SDK (`ts-sdks/packages/myso-messaging-stack`)
- Tx builders: `createPublicGroupTx`, `joinPublicGroupTx`, `leavePublicGroupTx`, `banMemberTx`, `setSlowModeTx`, `setPostingModeTx`, `setJoinModeTx`, `makePublicTx`. Regenerate codegen.
- Relayer client: `listPublicGroups`, `getPublicGroup(ByHandle)`, `listMembers`, `sendPlainMessage` (signs), `onlineCount`.
- `verifyPlainMessage(msg)`.

### 3.2 chat-app
- **Discovery:** "Explore groups" page; routes `/g/:handle`, `/g/:id`; works signed out.
- **Thread:** plain-text path in `useMessages` and the thread components; read-only with a "Join" bar for non-members; "N members · M online"; slow-mode countdown; announcement-only lock; no typing / receipts / presence.
- **Join / leave:** gas pool (`resolve-gas-payment.ts`, `gas-pool.ts`), optimistic "joining…" state.
- **Members:** paginated / virtual list replacing `useSidebarGroupMembers` full load.
- **Admin panel:** settings, moderators, bans, report queue, pins.
- **Message menu:** report; delete / ban for moderators.
- **Create:** "Public group" option with handle picker.
- **Inbox:** joined public groups with watermark unread; per-group notifications All / Mentions (default) / None.
- Hook tests (paging, slow mode, read-only, signature checks).

## Phase 4: DripDrop iOS (`ios/ProjectYZ`)

### 4.1 Services (`Services/Messaging`)
- `MessagingPublicGroupService.swift`: discovery, lookup by handle, join / leave via `GasSponsorshipService`, admin actions (ban, slow mode, posting / join mode, cap, moderators).
- `MessagingCreateGroupService`: `createPublicGroup(name:handle:avatar:rules:)`.
- `MessagingMessageStore`: plain-text path skipping `MessagingMlsService`, `MessagingEncryptionService`, sealed previews and `MessagingPlaintextCache`; ring buffer of latest messages per group.
- Sending: sign with the session key, `content_encoding = plain`, handle 429 with a countdown.
- `MessagingGroupStore` / `MessagingInboxService` / `MessagingGroupDiscovery`: joined public groups only, watermark unread.
- `MessagingDeepLinkRouter`: `dripdrop://g/<handle>`, `https://dripdrop.social/g/<handle>`.
- Per-group push setting via `MessagingConversationPrefsCache` (default Mentions).

### 4.2 UI (`Views/Authenticated/Message`)
- Discover "Public groups" in `ChatInboxView` or Explore: search, trending, group cards (avatar, name, @handle, members, recent messages, Join).
- `ChatThreadViewController` public mode: read-only preview + Join bar, "N members · M online", slow-mode countdown, announcement lock, no typing / receipts / presence, long-press report / delete / ban / mute.
- `ChatGroupDetailsView`: rules, handle and share, notifications, leave, paginated members.
- `GroupMemberAdminSheet`: ban / unban, promote moderator, slow mode, posting / join mode, cap.
- `CreateConversationSheet`: "Public group" toggle with handle picker.
- Performance: pre-sized cells, paged history, ~500 messages kept in memory per thread, batched updates for busy groups.

### 4.3 Tests
Swift Testing for slow-mode timing, mention-only push routing, signature checks, deep-link parsing. Owner runs builds.

## Phase 5: Rollout

1. Contracts merged; owner regenerates snapshot; deploy to testnet.
2. Relayer behind `PUBLIC_GROUPS_ENABLED`; run the 10K-subscriber load test.
3. Publish SDK; ship chat-app.
4. iOS TestFlight behind a feature flag.
5. Open creation, 10–20 test groups.
6. Open creation (admin call) once auto-moderation and the report queue are staffed.

## Effort (rough)

| Part | Estimate |
|---|---|
| Contracts + tests (incl. allowlist) | 1 week |
| Relayer | 2 weeks |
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
