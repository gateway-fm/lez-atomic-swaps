# ADR 0226 — The role's wallet signs a transaction message, not a hash

Status: Accepted, 2026-12-01. Issue #197.

```mermaid
sequenceDiagram
    participant S as Sidecar
    participant N as lez_swap_node (owner-only socket)
    participant W as lez_core wallet (patched)
    S->>N: account id + borsh message bytes
    N->>W: sign_public_transaction_message
    W-->>W: decode, check sole signer, derive keys at the nonce, hash in the chain's zone
    W-->>N: auth_data + next
    N-->>S: witness entry
    S-->>S: authenticate the entry against the planned message
```

## Context

The sidecar plans the exact bytes of every LEZ transaction of its role and
must not hold the role's secret. On LEZ v0.2 it sent the transaction's
32-byte hash to the role's wallet (the Logos `lez_core` module, through
`lez_swap_node`'s owner-only socket) and got a signature back. The call
signed any hash: nothing told the wallet what it stood for (issue #197).

LEZ v0.4.1 changes what a signature is. An account's key is derived from its
secret per nonce and rotates with every transaction. A witness entry carries
the authentication data and the key the account rotates to, and the value
signed covers the message and that next key. A signer that is handed only a
hash cannot produce the entry: it has to know the nonce, and it chooses the
next key.

`lez_core` at the revision that builds against LEZ v0.4.1 has no call that
signs a transaction it did not build. Upstream's open message-signing
proposal (logos-execution-zone-module#73) refuses transaction hashes by
construction.

## Decision

1. **The request is the message.** The sidecar sends the borsh bytes of the
   `lee::public_transaction::Message` it planned. The reply is the role
   account's witness entry: `auth_data` and `next`.
2. **The wallet derives everything else.** The patched FFI call
   (`wallet_ffi_sign_public_transaction_message`,
   `deploy/builder/patches/logos-execution-zone-module/0001-lez-wallet-ffi-sign-public-transaction-message.patch`) decodes the
   bytes, refuses anything that is not exactly a public message, requires the
   held account to be the message's **only** signer, takes the nonce from the
   message, derives the key at that nonce and the key at the next, recomputes
   the signed value in the zone of the chain the wallet is connected to (LEZ
   v0.4.1 binds every signature to a zone: the hash of the channel id and the
   genesis block hash) and signs it. It signs no value its caller computed and
   takes no zone from its caller.
3. **One signer per role transaction.** Every transaction a sidecar plans for
   its role has the role account as its only signer and its fee payer. The
   aggregate-signed transactions are not the wallet's
   ([ADR 0223](0223-aggregate-signed-escrow-transactions-pay-their-own-fee.md)).
4. **The sidecar still checks what comes back.** It authenticates the entry
   against the message it planned and the account's current key before it
   uses it.
5. **The key file is the account secret**: 32 bytes as 64 hex digits. The
   sidecar's own key-file signer derives the same keys from it.
6. **The patched module says what it is.** Its display name and description
   name Gateway's build and the two added calls; its version is
   `0.8.0-sign.1` (built on `lez_core` 0.8.0, the release that targets LEZ v0.4.1). The package name stays `lez_core`, which the desks and
   `lez_swap_node` load by name.

The socket protocol: one request per connection on the owner-only Unix
socket, one JSON line each way.

```text
-> {"account_id": "<64 hex>", "message": "<hex of the message's borsh bytes>"}
<- {"auth_data": "<hex, 96 bytes, or 129 at nonce 0>", "next": "<66 hex>"}
<- {"error": "<text>"}
```

## What this does and does not close of issue #197

- Closed: the wallet no longer signs an arbitrary 32-byte value. What it
  signs is a well-formed LEZ public transaction of the one account, and it
  computes the hash itself.
- Open: the wallet does not know which transactions the role means to make.
  Any process of the same user that reaches the socket can have it sign a
  transaction of the role's account, a transfer of its balance included.
  There is no typed preview, approval, rate limit or audit record. The
  socket's file mode is the only barrier, as before, and the same user can
  read the role's key file.
- Open: the patch is still carried. It goes when `lez_core` has a call that
  takes a transaction message and returns the witness entry.

## Alternatives rejected

- *Keep signing a hash, with the nonce beside it.* The wallet would still
  choose the next key, so the caller would need a second call to learn it
  before it could compute the hash, and the wallet would still sign a value
  it cannot interpret.
- *Let `lez_core` build and send the escrow transactions.* The sidecar
  journals the exact bytes before it sends them and recovers from them; a
  wallet that builds its own bytes takes that away.
- *Check in `lez_swap_node` that the message calls the escrow program.* A
  call to the escrow program can fund an escrow the caller made for itself,
  so the check would not stop a same-user process. Knowing that a message
  belongs to one of the role's swaps takes the Node's own state.

## Verification

- `lez/core_ffi/src/wallet/signing.rs` in the patch: entries at nonce 0 and 1
  are accepted by LEZ's state machine; bytes that are not exactly a message,
  another signer and a second signer are refused; an entry signed in one zone
  authorises nothing in another.
- The module patch's `sign_public_transaction_message_*` tests.
