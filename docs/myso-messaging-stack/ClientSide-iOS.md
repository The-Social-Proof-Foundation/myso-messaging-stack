# iOS Client-Side Integration

The iOS client connects **directly to the Relayer** for messaging — no separate product backend for messages, unread counts, or push relay.

DripDrop also keeps its **existing product WebSocket** (`WebSocketService`) to the DripDrop backend (portfolio, analytics, JWT `authenticate`). Messaging uses a **second** socket to the messaging relayer. Do not multiplex both protocols on one connection.

## Two-socket model

| Socket | Service | Auth | Purpose |
|--------|---------|------|---------|
| DripDrop backend | `WebSocketService` | Bearer JWT JSON `{type:authenticate,token}` | Product realtime (unchanged) |
| Messaging relayer user feed | `MessagingUserFeedService` | Wallet-signed query params | Unread / discovery wake signals (metadata only) |
| Messaging relayer group feed | `MessagingGroupFeedService` | Wallet-signed query + `group_id` | Open-thread encrypted frames (`message.created`, `message.deleted`, `message.edited`) |

Lifecycle: on login / `sceneDidBecomeActive`, connect both DripDrop WS and user feed. On logout / background, disconnect both with `stopReconnect: true`.

Config: `MESSAGING_RELAYER_URL` in xcconfig / Info.plist as **host only** (e.g. `10.0.0.10:3003`) — same pattern as `BACKEND_URL`. Do not put `http://` in xcconfig (`//` starts a comment). `Constants` prepends `http://` / `ws://`.

## Relayer endpoints

| Feature | Endpoint |
|---------|----------|
| Messages | `/messages` or `/v1/messages` (signed CRUD); **402** `PAYMENT_REQUIRED` when first outbound needs escrow |
| Paid DM gate | `GET /v1/messaging/dm-gate?recipient=…&group_id=…` (wallet auth, advisory) |
| User feed (wake) | `GET /v1/users/ws` (WebSocket, metadata only) |
| Group realtime | `GET /v1/ws` (WebSocket, full encrypted wire JSON) |
| Unread counts | `POST /v1/users/unread-counts` (body-signed batch) |
| Read state (private unread) | `GET/PUT /v1/users/read-state` |
| Receipts (peer delivery/read) | `GET/POST /v1/groups/:id/receipts` |
| Conversation prefs (mute / receipts / online visibility) | `GET/PUT /v1/groups/:id/prefs` |
| Push token | `POST/DELETE /v1/devices/push-tokens` |
| Presence | `POST /v1/devices/presence` |
| Blocks (DM) | Relayer enforces via social-server; Create Conversation picker shows **Blocked** (either direction) and disables select; SDK/relayer still hard-gate on send |

## User feed WebSocket (`/v1/users/ws`)

Wallet-scoped wake channel. Frames are **metadata only** — never ciphertext. Inbox mirrors web: on `group.activity`, immediately refresh unread (`POST /v1/users/unread-counts`) and tip-decrypt the newest message via REST (`GET /v1/messages`). There is no always-on socket that streams every group's ciphertext into the sidebar.

### Auth (query string)

Canonical personal-message string:

```
{timestamp}:{sender_address}
```

Query params (same bytes as wallet header auth):

| Param | Value |
|-------|--------|
| `sender_address` | MySo address |
| `timestamp` | Unix seconds |
| `signature` | Hex raw 64-byte Ed25519 signature |
| `public_key` | Hex flagged pubkey (`0x00 \|\| ed25519 pubkey`) |

Swift: `MessagingRelayerAuth.createUserFeedQuery` (mirrors TS `createUserWsAuthQuery`).

### Event types (wake → REST)

| `type` | Meaning | Client action |
|--------|---------|---------------|
| `group.activity` | New message order in a group | Optimistic unread + immediate unread REST + tip preview decrypt for `group_id` |
| `read_state.updated` | Encrypted read-state blob changed | `GET /v1/users/read-state` |
| `receipt.updated` | Peer advanced delivery/read watermarks | Update open-thread tick state (or ignore if thread closed — GET on open). Does **not** drive sidebar unread/preview. |

Inbox tip chrome: preview order watermark advances only when the tip has **real** subtitle plaintext (not the “Encrypted message” placeholder). Unread maps use **lowercased** `group_id` keys. `MessagingGroupStore` activity/read lookups are case-insensitive so user-feed ids match the local store.
| `group.discovered` | Conversation appeared (created/invited/joined) | Refresh group list |
| `group.hidden` | Conversation should leave sidebar | Remove locally |

### System membership messages (shared timeline)

Join/leave/remove are **first-class messages** on `GET /messages` and `message.created` (same `order` stream as text). Wire fields:

| Field | Meaning |
|-------|---------|
| `kind` | `"text"` (default), `"system"`, `"post"`, `"request_payment"`, `"poll"`, `"token_transfer"` |
| `system` | `{ type, member, actor? }` — typed; never raw JSON metadata (system only) |
| `metadata` | Relayer-owned cleartext payment state — `token_transfer` / `request_payment` only (see below) |

Client creates use `text` | `post` | `request_payment` | `poll` | `token_transfer`. Signed canonical string is:

```
{group_id}:{kind}:{encrypted_text}:{nonce}:{key_version}
```

Optional `idempotency_key` on create — duplicate keys return the existing `message_id`.

**`kind: post` (share-to-chat):** ciphertext UTF-8 is human-readable (not JSON):

```
Shared a post
https://dripdrop.social/p/{chainPostId}
```

Inbox preview: `"Shared a post"`. iOS renders a post card; tap opens `SharedPostDeepLinkView` (refreshes detail; unavailable/deleted if fetch fails). Older clients that treat ciphertext as text still see the title + link.

**`poll`:** accepted by relayer + decoded on clients; no product UI yet — show neutral `"Message"` preview.

### 1:1 DM payments (`token_transfer`, `request_payment`)

Available **only in one-to-one DMs**: the relayer rejects both kinds in groups with more than two members and from agent senders, and derives the counterpart (`to` / `payer`) from membership — clients never choose it.

The message body is **encrypted JSON** (`TokenTransferPayload` / `PaymentRequestPayload`: `{ v: 1, amount (base units, string), asset { kind: native|spt, id, symbol, name?, decimals, iconUrl? }, to | description?, note? }`). Only `metadata` is cleartext, and the relayer owns its `status`:

| Kind | `metadata` | Status values |
|------|-----------|---------------|
| `token_transfer` | `{ asset_kind, digest, status, to, request_message_id?, reason?, sender_wallet? }` | `pending` → `success` \| `failed` |
| `request_payment` | `{ asset_kind, payer, status, fulfilling_message_id?, fulfilled_digest? }` | `open` → `paid` \| `rejected` \| `cancelled` \| `expired`; a failed linked transfer reopens `paid` → `open` |

**Send:** submit the on-chain transfer first (existing wallet send), then `POST /v1/messages` with `kind: token_transfer`, `idempotency_key = transfer:<sender lowercase>:<digest>`, and `metadata: { asset_kind, digest, request_message_id? }`. The per-message signature binds the digest and key: `{group}:token_transfer:{digest}:{idem}:{enc}:{nonce}:{key_version}` (digest/key case-sensitive). The relayer verifies the digest on-chain (`GetTransaction`: sender, success, and for SPT a matching `TokenTransferredEvent`), then flips `metadata.status` and emits `message.edited` (no `is_edited`). A transfer that executed but whose message failed to post is retried (iOS `PendingChatTransferStore`) — posting is idempotent per `(sender, digest)`.

**Request:** `kind: request_payment`, `idempotency_key = request:<uuid>`, `metadata: { asset_kind }`. The payer **Confirms** by sending a `token_transfer` carrying `request_message_id` (the relayer links it: `open → paid`), or **Rejects** via `POST /v1/messages/respond { group_id, message_id, action: "reject" }`; the requester can `cancel`. Both kinds are immutable (no edit); `token_transfer` cannot be deleted, a request cannot be deleted once `paid`.

iOS: `PaymentMessageModels.swift`, `ChatPaymentService.swift`, `PaymentBubbleCardView` + `SendFlowSheet(chatPayment:)`. The card *is* the bubble (no gradient chrome); tap a transfer → `TransactionHistoryDetailView`.

v1 `system.type`: `member_joined` | `member_left` | `member_removed` | `escrow_paid` | `escrow_claimed`. Unknown types → generic “Group updated” (or hide); do not crash.

iOS:

- `RelayerMessageWire.kind` / `.system` (`MessagingRelayerModels.swift`)
- Skip decrypt when `kind == .system` (`MessagingEncryptionService`)
- Centered `SystemMessageCell` in `ChatThreadViewController` (localized via `MessagingSystemMessageCopy`)
- Immutable: no long-press / reactions / edit / delete
- Membership change → `Notification.Name.messagingGroupMembersDidChange` → details sheet reloads members

Ignore unknown / workflow types until those milestones ship.

**Private unread vs public receipts:** encrypted read-state drives **your** badges only. Peer-visible ticks use plaintext receipts (`MessagingRelayerHTTPClient.fetchGroupReceipts` / `postGroupReceipts`). On `markRead`, always advance encrypted read-state; POST `read_upto` only when `receipt_mode == full` (default). After **any** successful tip/message ingest (inbox tip warm or open thread), ACK `delivered_upto` unless mode is `none`. Read ACK stays open-thread only. Own-message meta: single green ✓ = delivered, offset ✓✓ = read (not signature verified).

**Chat settings (Details):** `ChatGroupDetailsView` → **Preferences** (Notifications + Read receipts + Show online in this chat) for every member. `GET/PUT /v1/groups/:id/prefs` via `MessagingRelayerHTTPClient` (`hide_online_presence`, default false). When hide is on, the relayer forces Offline (and omits `last_seen`) for that wallet in the group snapshot / `presence.updated` fan-out. Process-lifetime cache: `MessagingConversationPrefsCache` — set on thread open, Details load, and successful PUT; empty after process restart (always refetch). Encrypted blob `muted` is not push mute.

### Group feed auth (`/v1/ws`)

Canonical: `{timestamp}:{sender_address}:{group_id}` plus optional `after_order`. See `MessagingRelayerAuth.createGroupFeedQuery` / TS `createWsAuthQuery`.

## Unread badges

1. `GET /v1/users/read-state` → decrypt blob → `readUpto` per group
2. `POST /v1/users/unread-counts` with `{ items: [{ group_id, after_order }] }` → exact batch counts (preferred over paging message heads)
3. On thread open → merge blob → `PUT /v1/users/read-state` (optional `expected_version` for CAS)
4. Foreground: user-feed `group.activity` / `read_state.updated` wakes recompute (no ciphertext on the socket)
5. **Own sends must not self-badge:** after any successful outbound (open-thread text, share-post from feed, etc.), register `MessagingInboxService.noteOwnOutbound(groupId:)` (clear on failure). On the matching `group.activity`, consume the credit and `markRead` to `latest_order` instead of optimistic unread bump. Open-thread paths also advance `localReadUpto` via tip preview / `markLocalRead`. Do not rely on the thread being open — share-from-feed must use the same hook.

iOS: `MessagingRelayerHTTPClient.fetchUnreadCounts` / `getUserReadState` / `putUserReadState` / `fetchMessages`.

## Push wake flow

1. Register APNs token: `POST /v1/devices/push-tokens` with `{ platform: "ios", token, environment: "sandbox"|"production" }`
2. Heartbeat while foreground: `POST /v1/devices/presence` with `{ active: true }` (also refreshed by open WebSocket connections)
3. Relayer sends metadata-only APNs when recipient is not recently active (`PRESENCE_TTL_SECS`)
4. On push: background-fetch messages + read-state → update local badge

## Foreground realtime (group WebSocket)

When a thread is open, prefer group WebSocket over HTTP polling:

1. Open `wss://{relayer}/v1/ws?group_id=...&sender_address=...&timestamp=...&signature=...&public_key=...`
2. Parse `{ "type": "message.created", "message": { ... } }` frames — decrypt locally; **do not HTTP-refetch** after each event for that open thread; ACK `POST …/receipts` `delivered_upto`
3. Also handle `message.deleted` the same way as create: apply the wire tombstone (`is_deleted`) by `message_id` with no per-event HTTP refetch (does not advance `after_order` / tip activity)
4. Also handle `message.edited`: replace by `message_id`, decrypt the new ciphertext, set `is_edited` / `(edited)` badge — no tip/`after_order` advance (order unchanged)
5. Also handle `receipt.updated`, `typing.*`, `presence.updated`, `reaction.updated`
6. Optional `after_order` query param for resumability
7. Fall back to HTTP polling if WebSocket is blocked or fails (TypeScript SDK: `HybridRelayerTransport`)

Long-press Edit/Delete on own messages must respect on-chain `MessagingEditor` / `MessagingDeleter` (web `usePermissions` parity): show only when `isMine && canEdit` / `isMine && canDelete`.

User feed stays connected for sidebar/unread (and background `receipt.updated`) while group feed is open.

### APNs payload contract

The relayer sends a **silent background push** — no alert, sound, or message plaintext. Parse `group_id` from the notification payload to know which thread changed.

**JSON body:**

```json
{
  "aps": { "content-available": 1 },
  "group_id": "<group_id>"
}
```

**APNs request headers:**

| Header | Value |
|--------|-------|
| `apns-topic` | Your app bundle ID (`APNS_BUNDLE_ID`) |
| `apns-push-type` | `background` |
| `apns-priority` | `5` |

**iOS handling:**

1. Receive push in `application(_:didReceiveRemoteNotification:fetchCompletionHandler:)` or via Notification Service extension
2. Read `group_id` from the root-level custom field (not inside `aps`)
3. Background-fetch new messages for that group from the relayer
4. `GET /v1/users/read-state` → decrypt → recompute badge counts
5. Call `POST /v1/devices/presence` when the app is foreground/active to suppress further pushes while connected (WebSocket or polling)

**Token registration validation:**

- `platform` must be `"ios"`
- `environment` must match the relayer's `APNS_ENVIRONMENT`
- `token` must be a hex device token (32–200 characters)

Stale tokens are pruned server-side when Apple returns HTTP 410.

## Relayer env (production)

```
PUSH_ENABLED=true
PRESENCE_TTL_SECS=45
APNS_KEY_ID=...
APNS_TEAM_ID=...
APNS_BUNDLE_ID=...
APNS_AUTH_KEY_PATH=...
APNS_ENVIRONMENT=sandbox|production
STORAGE_TYPE=postgres
DATABASE_URL=postgres://...
SOCIAL_SERVER_URL=https://...
```

## Swift client (current foundation)

| Type | Role |
|------|------|
| `WebSocketConnection` | Shared transport (ping, reconnect) |
| `MessagingRelayerAuth` | Personal-message sign + WS query + wallet/group/body REST auth |
| `MessagingUserFeedService` | `/v1/users/ws` + typed events |
| `MessagingSyncHub` | User-feed wakes → inbox callbacks |
| `MessagingRelayerHTTPClient` | Signed REST via `Network.requestMessagingRelayer` |
| `MessagingInboxService` | Singleton: discovery, unread, store (survives tab unmount) |
| `MessagingGroupStore` | UserDefaults conversation cache |
| `MessagingMessageStore` | SQLite ciphertext store (WAL + File Protection) + vault helpers; plaintext only in RAM LRU |
| `MessagingPlaintextCache` | Process-wide LRU of decrypted bodies (~20 groups × ~150 msgs) |
| `MessagingVault` | Keychain AES vault key; wraps DEKs + seals inbox chrome |
| `MessagingGroupDiscovery` | GraphQL `MemberAdded` / `MemberRemoved` net membership |
| `MessagingGroupMetadata` | On-chain Metadata name/uuid via MySoKit dynamic fields |
| `MessagingProfileResolver` | Wallet → GraphQL `ProfileFull` (username, displayName, photo, SPT address, reservation %); indexer fallback; `@username` via search then ProfileFull |
| `MessagingAvatarView` | Shared list/bubble avatar + SPT ring |
| `ChatTabView` / list / thread / detail | UIKit Messages tab: list → thread (nav `info.circle` → detail); encrypt send; typing; image bubbles; linkified URLs + `@` mentions |
| `MessagingMentionTokenizer` / `SuggestService` | Client-only `@username` / pasted `@0x` wallet mentions; glass suggestions above composer |
| `MyDataCrypto` (SPM) | Native Swift MyData + messaging envelope encrypt/decrypt (blst BLS) |
| `Services/MyData/*` | SessionKey, key-server HTTP, approve PTB, `MyDataClient` |
| `MessagingEncryptionService` | DEK cache + EncryptionHistory + AES-GCM/AAD encrypt & decrypt + attachment meta/images |
| `MessagingFileStorageClient` | Lazy `GET` File Storage aggregator quilt-patch download |

### MyData decrypt (on-device)

Canonical protocol: TypeScript `@socialproof/mydata`. Crypto lives in `myso-swift-kit` product `MyDataCrypto` (`Sources/MyDataCrypto`, portable blst + protocol port). DripDrop links the local package at `../myso-swift-kit`. **Milestone 0 gate:** TS-generated `EncryptedObject` → Swift DEK byte-for-byte (`swift test --filter MyDataCryptoTests` in `myso-swift-kit`).

xcconfig / Info.plist:

| Key | Purpose |
|-----|---------|
| `MYDATA_KEY_SERVER_OBJECT_IDS` | Comma-separated KeyServer object IDs |
| `MYDATA_THRESHOLD` | Threshold (localnet often `1`) |
| `MYDATA_KEY_SERVER_URLS` | Optional URL overrides (`http:/$()/127.0.0.1:2024` in xcconfig) |
| `MESSAGING_NAMESPACE_ID` | `deriveObjectID` parent for EncryptionHistory |
| `MESSAGING_VERSION_OBJECT_ID` | `mydata_approve_reader` Version object |
| `MESSAGING_CONFIG_ID` | Shared `MessagingConfig` (paid escrow TTL / min reply chars) |
| `MESSAGING_ORIGINAL_PACKAGE_ID` / `MESSAGING_LATEST_PACKAGE_ID` | SessionKey namespace / approve package |
| `FILE_STORAGE_AGGREGATOR_URL` | Host for attachment download (`/v1/blobs/by-quilt-patch-id/{id}`) |

After localnet regenesis, refresh Dev xcconfig (`ProjectYZDevelopment.xcconfig`):

1. Key server — match chat-app `VITE_MYDATA_KEY_SERVER_OBJECT_IDS` / `myso start --with-mydata` output (`key_server::KeyServer`).
2. Namespace / Version — GraphQL: filter `0xe110::messaging::MessagingNamespace` and `0xe110::version::Version`.
3. Rebuild the Dev scheme (plist values are baked at build time).

Decrypt `missingObject(0x…)` usually means a stale `MESSAGING_NAMESPACE_ID` (wrong EncryptionHistory derivation), not the key-server URL. Pre-regenesis messages in the relayer cannot be decrypted on a new chain — create new groups after reset.

Security: plaintext lives only in RAM (`MessagingPlaintextCache`); DEKs are RAM-cached and Keychain-wrapped with the vault key after first MyData unwrap; session keys stay on device. Cleared on logout via `MessagingEncryptionService.clear` + `MessagingMessageStore.clear(wallet:)`. Relayer never sees plaintext. **No SQLCipher** — messages are already E2E ciphertext; SQLite adds indexes/WAL under iOS File Protection + sandbox.

### SQLite ciphertext store + RAM plaintext (Signal-like load path)

Wire ciphertext + metadata persist in SQLite under Application Support (`MessagingMessages/{wallet}/messages.sqlite`): `PRAGMA journal_mode=WAL`, file protection `completeUntilFirstUserAuthentication`. **No plaintext column.** After decrypt, bodies go to `MessagingPlaintextCache` (LRU ~20 groups × ~150 msgs). DEKs: RAM → Keychain-wrapped (`messagingWrappedDEK`, sealed with `messagingVaultKey`) → MyData last resort. Reaction absolute-state rows (`reactions` table: order/emoji/count/reactors) are public metadata and cached for instant chip paint. Inbox chrome (preview text) is vault-sealed on disk — not UserDefaults cleartext (web parity: `chat-app/src/lib/sealed-preview-store.ts`, non-extractable IndexedDB key, wiped on logout). Legacy `.json.sealed` plaintext blobs migrate into SQLite once then delete. Caps ~150 messages/group. Attachment **bytes** stay session/RAM. Logout wipes DB dir + vault key + RAM caches.

Open thread: hydrate SQLite tip page + cached reactions → local AES for missing plaintext (Keychain DEK, before tip REST) → paint → `fetchMessages` + `listReactions` in parallel → decrypt only still-missing ids → write ciphertext + reaction rows + RAM cache. Gap-fill / catch-up never block first message or chip paint. Inbox warm is incremental (skip groups already at tip order).

### Create Conversation (draft until first send)

Messages list **+** opens a SwiftUI sheet (`CreateConversationSheet`): following suggestions (`ProfileFollowing`), MySo `/search` for username/name, and `0x`+64-hex wallet lookup via `ProfileFull` with **cardless** selectable rows when no profile exists. Blocked peers stay visible with a red **Blocked** label and are not selectable — Suggested uses GraphQL `blockedByViewer` / `blockedBySubject`; search/wallet hits use `GET /blocklist/check/either/{self}/{peer}` (same either-direction semantics as the relayer). Next inserts a local draft group (`groupId` prefix `local-`) via `MessagingInboxService.insertLocalDraft` with an official name of peer labels + self (web `buildAutoGroupName`), persists `pendingMemberWallets` in sealed inbox chrome, republishes the inbox row at the top, and pushes `ChatThreadViewController` with composer focused. List/thread titles strip self (≤5 peers); empty draft subtitle is `drafted chat` / `drafted group chat`. Discovery/`replaceActive` preserves `local-*` drafts.

**First message** (not sheet submit) runs sequentially:

1. **1:1 draft** — `GET /v1/messaging/dm-gate?recipient=…` (wallet auth). Empty thread shows **New chat** + cost (`Opening this chat costs {X} MYSO` / `Free to message` / `Group chat` for 2+ peers).
2. If `PAYMENT_REQUIRED` — SwiftUI **Payment Required** sheet → `MessagingPaidDmService.openPaidDm` (same-PTB `create_wallet_group` → `send_paid_message_digest` → `public_share_object` ×3) → wait membership + escrow index → peer grants → `promoteLocalDraft` → encrypt + `POST /v1/messages`.
3. If free / following / group (2+) — unpaid `messaging::create_and_share_wallet_group` → membership → grants → promote → encrypt + send (unchanged).
4. Cancel confirm removes the optimistic bubble and keeps the `local-*` draft.
5. **Existing 1:1** that returns **402** on send — same confirm sheet → `payDmEscrow` → retry `POST /messages`.
6. **Reply-and-claim** — when `peer_paid && first_outbound`, a banner prompts reply; after a successful send with ≥ `min_reply_chars`, iOS runs `reply_to_paid_message_claim_settled`. Thread Details → **Refund expired escrow** only when social indexer `GET /wallets/{self}/paid-messages` shows an `escrowed` row for this group where the caller is payer and `createdAtMs + paymentExpirationMs` has elapsed (TTL from `GET /messaging/configuration`, default 30d). Fail closed if the indexer is unset/unreachable. Settings → **Paid messaging** loads policy from `GET /wallets/{wallet}/messaging-policy` (or on-chain `requiresPaymentFrom` when `SOCIAL_INDEXER_URL` is unset) and saves via on-chain `set_paid_messaging_policy`. Inbox shows a **PAID** badge when an unread peer-paid request is waiting.

Create failure keeps the `local-*` row and marks the optimistic bubble failed (Retry re-runs create→send).

Genesis config for paid PTBs: `MESSAGING_CONFIG_ID` (shared `MessagingConfig`) plus derived `PaidMessagingRegistry` / `MessageLog` IDs. After regenesis, refresh Dev xcconfig (`MessagingConfig` via GraphQL type filter) alongside namespace/version.

#### Paid DM QA matrix

| Scenario | Expected |
|----------|----------|
| 1:1 stranger + policy | Empty cost line → Confirm & Pay → `openPaidDm` → message lands |
| 1:1 when **they follow** me | Free create, no payment sheet |
| 1:1 no policy | Free create, no payment sheet |
| Group 2+ peers | Free `createAndShare`, empty state “Group chat”, no sheet |
| Cancel confirm | Draft preserved, optimistic bubble removed, no chain create |
| Insufficient MYSO | Confirm sheet shows balance error; draft kept |
| 402 on existing unpaid DM | Confirm → `payDmEscrow` → retry send |
| Peer paid, unread | Inbox **PAID** badge; thread claim banner; reply ≥ min chars claims |
| I paid, &lt; 30d / still open | Details hides **Refund expired escrow** |
| I paid, ≥ TTL, still `escrowed` | Details shows refund; `refund_paid_escrow` with indexer `seq` |
| Peer claimed / I refunded | Details hides refund (`status` ≠ `escrowed`) |

Protocol source of truth: [`PaidMessaging.md`](./PaidMessaging.md). Follow exemption is **recipient follows sender** (not the reverse).

### Chat tab lifecycle

1. **Login / scene active** — user feed connects; `MessagingInboxService.start` (idempotent) hydrates sealed chrome, GraphQL discovery, metadata, `GET /v1/users/read-state` (decrypt → `localReadUpto`), then `POST /v1/users/unread-counts`. Incremental tip warm only for missing/stale previews; after a peer tip ingest, POST `delivered_upto` (debounced; skip when `receipt_mode == none`). If GraphQL returns `FEATURE_UNAVAILABLE` for event indexes (common on public testnet), discovery is skipped and the list relies on cache + `group.discovered` user-feed wakes.
2. **Foreground wakes** — `group.activity` on the user feed updates sort order immediately, bumps unread optimistically (lowercased unread keys), then coalesced unread REST + targeted tip preview when chrome lacks real plaintext. Delivered ACK may fire from tip ingest even if decrypt is still retrying; subtitle warm does not treat empty/placeholder chrome as done. Group feed (`MessagingGroupFeedService`) is used only while a thread is open.
3. **Chat tab appears** — bind list UI; reconcile unread; 60s timer while mounted; incremental preview warm.
4. **Chat tab destroyed** (custom tab bar) — stop timer / group WS; **keep** inbox singleton + store.
5. **Open thread** — hydrate SQLite + reaction cache + plaintext LRU; local AES for missing bodies (Keychain DEK); parallel `fetchMessages` + `listReactions` + `fetchGroupReceipts` + `getConversationPrefs` (cache); decrypt only still-missing; lazy images; group WS; `markRead` → optimistic local watermark + encrypted `PUT /v1/users/read-state` (CAS) **and** `postGroupReceipts(read_upto)` only if `receipt_mode == full`; ACK delivered after ingest unless mode is `none`; own-message ticks from peer watermarks. Nav **Details** → Chat settings toggles. Opening cancels inbox tip refresh tasks.
6. **Send** — composer encrypts (DEK + AAD AES-GCM) → signs canonical content → `POST /v1/messages`; optimistic bubble then WS/fetch reconcile; write-through SQLite + RAM cache. Mentions are expanded to plaintext `@username` or full `@0x`+64 hex before encrypt (no relayer schema).
7. **Typing** — throttled `POST /v1/groups/{id}/typing`; WS `typing.start`/`stop` drives indicator above composer.
8. **Mentions** — typing `@` opens a glass suggestion panel above attach chips (following list, then debounced `/search` like Create Conversation). Tap inserts a bold `@username`. Pasting a full wallet inserts an abbreviated bold mention; send/draft store the full `@0x`+64. Bubbles bold `@` tokens (wallets abbreviated) and open `ProfileView` via `myso-mention://` links.
9. **List profiles** — `@handle` DM names resolve via indexer search → `ProfileFull`; list title/photo/SPT ring from `MessagingProfile`.
10. **Encrypted read-state CAS** — `MessagingReadStateCrypto` + `MessagingReadStateSync` (HKDF + AES-GCM, CAS merge / 409 retry); user-feed `read_state.updated` invalidates + rehydrates. **Attachment upload-from-composer** — still deferred.

Unread badges stay on the relayer path (not product backend). Merge with likes/comments badges only at the UI if needed.

Mirror the TypeScript SDK contracts in `auth-headers.ts` / `http-transport.ts` / `ws-transport.ts`. Ensure the messaging-relayer binary includes `/v1/users/ws` (stale release builds previously 401'd browser clients).


### Notification key certificates & attachment AAD

- **Registration** (`DeviceNotificationKeyService.ensureRegistered`): every `PUT /v1/devices/notification-keys` carries `key_certificate`, signed via `MessagingRelayerAuth.signDeviceKeyCertificate`. That is the same signer as request auth: wallet ed25519, or the full zkLogin signature with `public_key = 05`. The relayer verifies it and serves it back on `GET /v1/groups/:id/notification-keys`. Re-registration (foreground, at most every 30 min) re-signs, so zkLogin certs carry a live proof.
- **Sending** (`NotificationPreviewCrypto.buildEnvelopes`): only seals to keys where `DeviceNotificationKeyCertificate.isTrusted` passes. Verified `(wallet, device, key)` triples are pinned in UserDefaults, so a cert keeps working after its zkLogin epoch window closes. Unsigned keys (older builds) get no envelope and fall back to "New message". Recipients are also filtered to wallets holding `MessagingReader` on-chain (`MessagingPermissionsService.onChainReaders`: fullnode RPC, 60 s cache, fail closed), so the relayer can't add a wallet of its own as a fake recipient.
- **Deploy order:** relayer first (migration `023`), then clients. An older relayer drops the certificate, and new senders would then seal to nobody.
- **Attachments:** `encryptAttachment` / `encryptBlob` take `senderAddress` and seal with `MessagingAttachmentAAD` (`data` / `meta` / `poster`). `decryptOneAttachmentMeta` tries v1 first, then legacy, and records `aadSenderAddress`. File bytes and the poster then open only under the same binding.

### Content envelope v2 (M1)

Spec: [E2EE-Protocol-v2.md](./E2EE-Protocol-v2.md). `MessagingContentEnvelope.swift` (app + NSE) holds the codec, Padmé padding, per-file crypto (`MessagingFileCryptoV2`) and `MessagingTimelineFold`.

- **Flag:** `MessagingGroupMetadata.writesContentEnvelopeV2(groupId:)` reads on-chain `data["e2ee"]` (5-minute cache). New groups set it only when Info.plist `E2EE_V2_NEW_GROUPS` is `YES`.
- **Decrypt:** `MessagingContentEnvelope.plaintextString(from:)` keeps the `String` cache contract: v1 text, a v2 message's text, or a sentinel-prefixed event JSON. `MessageKind` gained `.message` / `.event` and decodes unknown kinds as `.text`. Older builds fail whole-page decodes on unknown kinds, so this build must ship before any group writes v2.
- **Thread:** `messages.didSet` moves `.event` rows to `v2EventRows`. They are decrypted, sender-verified and folded into `v2ReactionEntries` (merged into `reactions`), edits (re-applied on every `plaintexts` change) and deletes. Event rows persist with the thread snapshot.
- **Send:** `encryptMessage` wraps text in an envelope and returns `wireKind`. With attachments, files are sealed with per-file keys and uploaded first (`encryptAndPostMessageOnceV2`). Reactions, edits and deletes go through `sendV2Event`, which pushes only `notify_wallets` (a reaction's author).
- **Inbox:** event rows are never tips. v2 reaction activity (`message_kind == "event"`) is resolved by decrypting that one event row.
