# @socialproof/myso-messaging-stack

## 0.5.1

### Patch Changes

- Fetch unread counts in batches of 100 groups, so wallets with more than 100 chats get counts

## 0.5.0

### Minor Changes

- d6c28c3: Add public group chats, the `mentions` notification mode, and ML-DSA-65 message signing

## 0.4.0

### Minor Changes

- ML-DSA-65 senders. Social accounts whose phrase member is ML-DSA-65 sign messages with it
  (3309-byte signatures, `07` keys); `verifyMultisigStoredKey` and `verifyMessageSender` check them,
  and `verifyMultisigKeyMember` (formerly `verifyMultisigEd25519Member`, kept as a deprecated alias)
  checks ML-DSA-65 phrase members. `kem_key::publish` no longer needs a signature
  (`publishTx(publicKey)`). Requires `@socialproof/myso` 0.1.1.
- MLS device authority keys are ML-DSA-65 (`MlsSession` generates them; `issueCertificateV2` and
  `MlsRegistrySubmitter.asAuthority` take any `Keypair`). Needs the matching `myso-mls` wasm, whose
  `mlsVerifyCertificateV2` checks ML-DSA-65 authority signatures, and the `mls_device_registry`
  framework upgrade (1952-byte keys).
- 6f90268: Relayer zkLogin auth. A zkLogin-scheme signature is sent whole with `public_key` `05`, so
  the relayer authenticates the zkLogin address itself. New `relayer.authSigner` option and
  `zkLoginRelayerSigner` helper: relayer requests, message AAD and transfer idempotency keys use the
  zkLogin address, while per-message signatures, MyData session keys and transactions keep the
  original signer.

## 0.3.0

### Minor Changes

- 020e1a5: Agent messaging: room history, room evidence, anchors, AgentMyDataReaderPolicy and
  transport updates

## 0.2.0

### Minor Changes

- minor fixes

## 0.0.2

### Patch Changes

- 6864cb9: fix: update repository and bugs URLs to myso-messaging-stack
