# Metadata privacy plan: hiding who talks to whom

Content is end-to-end encrypted twice (MyData DEK + MLS). Metadata is not: the relayer, the chain, the
key servers, Apple's push service and the network can each see part of who talks to whom and when.
This plan removes those leaks in phases, each shippable on its own, for the TS SDK, the relayer, the
chat-app and the iOS client.

## 1. What each party sees today

| Party | Sees | Where |
|---|---|---|
| Relayer | Sender wallet of every row (`sender_wallet_addr`, wallet-signed request headers, per-message signature + public key) | `POST /v1/messages`, `messages` table |
| Relayer | Which wallet reads which chat, and when | wallet auth on `GET /v1/messages`, group WS `/v1/ws`, user feed WS |
| Relayer | Typing, presence, delivery/read receipts per wallet per chat | `typing`, `presence`, `receipts` endpoints |
| Relayer | Who a reaction notifies (`notify_wallets`) | event rows |
| Relayer | Exact send time, row size class, row kind (`message`/`event`/`commit`) | every row |
| Relayer | MLS device ids, KeyPackages, Welcomes per wallet/device, commit timing | `/v1/mls/*` |
| Relayer | Client IP addresses | every request |
| Chain (public) | Group membership (`MessagingReader` permissions), group creation, device registry, KEM keys | Move objects |
| MyData key servers | Which wallet fetched which group's key, and when | key requests |
| APNs / FCM | That a device got a push, and when | push delivery |
| Network observers | Connection timing and volume to the relayer | TLS metadata |

## 2. Goals and non-goals

Goals, in priority order:
1. The relayer cannot tell which member sent a message in a group chat (sealed sender).
2. The relayer cannot tell which member reads a chat, or when (anonymous reads).
3. Typing, receipts and presence are visible only to chat members (encrypted signals).
4. The relayer cannot link a mailbox to an on-chain group (opaque mailboxes).
5. The relayer does not learn client IPs (oblivious transport).
6. Push gives the relayer and Apple no sender information (sender-blind push).
7. Key servers do not learn who reads which chat (MLS-native content keys).
8. Group membership is not public on-chain for private chats (private membership).

Non-goals for now: hiding that a wallet uses the service at all; hiding payment and post-share rows
(their substance is public on-chain already); 1:1 DMs (see 3.1).

## 3. Phases

### Phase 1: sealed sender for MLS group chats (implemented)

**Scope:** `e2ee=mls1` groups with 3+ on-chain members. 1:1 DMs keep the identified path: the relayer
knows both members from the chain, so hiding which of two sent a row hides little, and the DM block
check and paid-DM gate need the sender.

**Epoch relay key.** Every member of MLS epoch *n* derives the same seed with the RFC 9420 exporter:
`seed = MLS-Exporter("myso relay auth v1", "", 32)`, and from it an Ed25519 key pair. Removed members
never learn later epochs' seeds; members joining later never learn earlier ones.

**Registering the key.** After each sync that leaves a device in a new epoch, and before its first
sealed send in that epoch, it registers the public key: `POST /v1/groups/:group_id/mls/epoch-key
{group_id, epoch, public_key}` with normal wallet auth. The relayer accepts it only from an on-chain member and only for the group's current MLS epoch.
Every honest member registers the same key, so the key never identifies one member. A malicious member
can register an extra key; that grants nothing it doesn't already have (it is a member).

**Sending.** `POST /v1/messages/sealed` (no wallet auth) carries `group_id`, the MLS application
message (its cleartext header names the epoch), `nonce`, `key_version`, `kind` (`message` or `event`),
optional `notify_wallets`, `skip_push` and preview envelopes. Headers: `X-Epoch-Key`, `X-Epoch-Signature`, `X-Timestamp`; the signature is the epoch key's
Ed25519 signature over `sealed:v1:{timestamp}:{group_id}:{sha256(body)}`. The relayer checks:
- the key is registered for the group's current epoch, or the one before (in-flight grace);
- the body's MLS header names this group and that epoch;
- the timestamp is within 5 minutes; and
- the group has 3+ on-chain members.

It stores the row with an empty sender, no signature and no public key, and dedupes on a hash of the
MLS message.

**Who sent it, for members only.** The MLS plaintext changes from `0x4d 0x01 || nonce || kv || ct` to
`0x4d 0x02 || u32_be(len) || header || nonce || kv || ct`. `header` is JSON `{"s": wallet, "k": kind}`.
MLS signs every application message with the sender's leaf key, and that leaf carries the device
certificate the wallet signed. Receivers mark the row verified only when the certificate's wallet
equals `s` and `k` equals the row kind. A member cannot impersonate another member. The DEK layer's AAD
still binds the sender address, so `s` must also match for the content to decrypt.

**Not sealed:** agent messages (attribution is checked against the sender), posts, payments,
attachments on the legacy path, commits and history chunks.

**Push.** Sealed rows push to every on-chain member (the relayer doesn't know whom to skip). The sender's
devices are skipped by the existing "recently active" suppression. iOS adds preview envelopes for all
member devices including its own, so their set never reveals the sender.

**Fallback.** If the sealed endpoint refuses (small group, key not yet registered, old relayer), the
client sends on the identified path. That is the same exposure as before, never worse.

**Remaining leaks after Phase 1:** reads are still wallet-authenticated (Phase 2); event targets
(`notify_wallets`) still name the reacted-to author (Phase 3); timing, including the wallet-signed
notification-key fetch just before a sealed send, and IPs (Phases 4–5); unread counts can't exclude
the sender's own sealed rows.

### Phase 2: anonymous reads

- `GET /v1/messages` and the group WS accept epoch-key auth (`X-Epoch-Signature` over
  `read:v1:{timestamp}:{group_id}`) instead of wallet auth for MLS groups.
- Presence stops being a side effect of the group WS: a member who wants to show "online" posts it
  separately (opt-in, wallet-auth), or Phase 3 carries it encrypted.
- The user feed WS (sidebar, one socket listing all a wallet's chats) is replaced for MLS groups by
  per-epoch-key "tip" polling batched across groups (`POST /v1/mailboxes/tips {keys: [...]}` signed per
  key), so the relayer sees anonymous members polling, not one wallet's chat list.
- Unread counts move client-side (the relayer can no longer attribute reads).

### Phase 3: encrypted signals

- Typing, delivery/read receipts and presence become MLS application messages of a new ephemeral class
  (`kind=signal`), sent sealed, held by the relayer for 60 s and never stored.
- Peer receipts are computed by members from decrypted signals; the relayer's receipt tables are kept
  only for identified DMs.
- Event push targets: instead of `notify_wallets`, the sender adds preview envelopes for the target's
  devices only *and* for a random cover set of other members' devices; the relayer pushes every device
  that has an envelope. The cover set hides the target.

### Phase 4: opaque mailboxes and timing

- Rows are addressed to `mailbox = hex(MLS-Exporter("myso mailbox v1", "", 16))` per epoch instead of the
  on-chain `group_id`. Commits link mailbox *n* to *n+1* for members (inside the ciphertext), so the
  relayer cannot map a mailbox to an on-chain group. GroupInfo for external joins is fetched by a
  separate, member-only `join_token`.
- Uniform row sizes per class (already padded for content; extend to signals) and batched, jittered
  receipts. Optional cover traffic for high-risk users.

### Phase 5: oblivious transport

- All HTTP to the relayer can go through an Oblivious HTTP (RFC 9458) relay run by a separate operator
  (e.g. Cloudflare Privacy Gateway). The relayer sees requests, not IPs. Live delivery moves from per-
  chat WebSockets to OHTTP long-polls for users who turn this on.

### Phase 6: sender-blind push

- Push payloads carry only an opaque mailbox wake-up; the iOS Notification Service Extension fetches
  and decrypts. The relayer pushes uniformly per mailbox, with no sender, no group id and no kind.

### Phase 7: MLS-native content keys

- New `e2ee=mls2` groups derive the content DEK from the MLS exporter instead of MyData, so no key-server
  request ever names a reader. MyData stays for v1/v2/mls1 groups and for long-term history keys.

### Phase 8: private membership

- Private groups keep a membership commitment on-chain (a Merkle root of reader leaves) instead of
  public `MessagingReader` permissions. Members prove membership to the relayer with a zero-knowledge
  proof (or simply with the epoch key, which already proves MLS membership). Joining and leaving update
  the root. This changes the Move package, the permissions model and MyData policies: it needs a
  separate design review.

### Abuse controls without identities

- Rate limits per epoch key and per client IP (via the OHTTP relay's per-client quota in Phase 5).
- Anonymous tokens (Privacy Pass style) issued daily per authenticated wallet and spent on sealed sends,
  if per-group limits prove too coarse.
- Reports use message franking: the sender commits to the plaintext inside the ciphertext; a recipient
  who reports reveals the plaintext and the commitment, which moderators can check, without the relayer
  ever learning senders of unreported messages.

## 4. Rollout

- Every phase is additive with a fallback to the identified path, so old and new clients interoperate.
- Order: Phase 1 → 2 → 3 → 6 → 4 → 5 → 7 → 8.
- Each phase ships SDK + relayer + chat-app + iOS together. Clients detect support by trying the new
  endpoint and falling back when the relayer doesn't have it.
