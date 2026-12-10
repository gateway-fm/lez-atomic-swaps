# LEZ sidecar

This crate (package `lez-sidecar`, library `lez_sidecar`) is the process
boundary between the swap actors and a LEZ v0.4.1 chain. It is the only process
of a role that links LEZ: it builds the role's escrow transactions, signs them
with the role's key, submits them to the sequencer and reads the sequencer and
the indexer. The actors reach it over the bridge protocol
(`crates/lez-bridge-protocol`, client `crates/lez-bridge-client`).

## What it links

Only the LEZ crates `lee`, `lee_core` (host), `program_loader_core`,
`indexer_service_protocol` (without `convert`) and the `indexer_service_rpc`
client, plus the escrow crate `lez/escrow/program` for the escrow's messages,
state and derivations. It does not link the LEZ node, wallet, sequencer RPC or
programs crates, and with them no Bedrock zone SDK, libp2p, Hickory or
rapidsnark: no native library or `RAPIDSNARK_LIB_DIR` is needed. The sequencer
is reached through the crate's own JSON-RPC client
(`src/sequencer_client.rs`), which mirrors the v0.4.1 method names and wire
shapes. `check-dependency-policy.sh` enforces this graph and `deny.toml` lists
the advisories it still carries, each with why it is unreachable.

## The model

- One account per swap, the escrow account, holds the escrow program's state
  and the native balance that is the custody (ADR 0221). Transactions are
  hand-written on `lez_escrow::Message` (`src/transactions.rs`, ADR 0222).
- A role transaction has one signer, the role account, which pays the fee
  (`transactions::role_fee`). The claims and refund signed by an aggregate
  BIP-340 key name only the aggregate account at nonce 0 and pay from the fee
  budget funding gave it (ADR 0223); they are submitted only once the
  finalized state allows them (`transactions::aggregate_submission_is_safe`).
- Every signature is bound to the chain's zone, `SHA256("/LEZ/v0.4/GenesisZone"
  || channel id || genesis block hash)`. The sidecar derives the zone from its
  runtime descriptor and refuses a sequencer whose `getZoneId` differs.
- An included transaction whose action fails is reported as reverted: its fee
  is charged and its nonce spent, and its bytes are never sent again.
- A counterparty trusts an escrow only under a program account whose loader
  header carries the image id of `lez/escrow/methods/guest/deployment-manifest.toml`
  and is immutable (`OfficialNodeRpc::verify_pinned_escrow_program`).

## Signers

`src/message_signer.rs` documents both signers: a key file holding the 32-byte
account secret as 64 hex characters, and the LEZ wallet module reached over an
owner-only unix socket (one JSON request with the account id and the borsh
message, one JSON reply with `auth_data` and `next`; the wallet signs in its
own zone and the sidecar checks the entry in the zone it expects).

## Verification

From the repository root, `scripts/verify-lez-sidecar.sh` is the gate CI runs:
it reads the Rust toolchain from `rust-toolchain.toml` and the LEZ pins from the
escrow's deployment manifest, refuses a lockfile with another LEZ source or a
rapidsnark/libp2p stack, fetches once and then runs formatting, the tests,
Clippy and rustdoc offline, and finally `check-dependency-policy.sh`. It needs
the pinned Rust toolchain and `cargo-deny` 0.19.9.

`tests/standalone_sequencer.rs` drives the transaction builders and the
key-file signer against a real LEZ v0.4.1 standalone sequencer: deployment and
header check of the escrow, a hashlock swap, a witnessed claim paid from the
aggregate budget, a refund, a reverted claim classified by its receipt and a
transaction of another zone refused. It is ignored unless
`LEZ_SEQUENCER_SERVICE_BIN` (a `sequencer_service` built with the `standalone`
feature) and `LEZ_ESCROW_PROGRAM_BIN` (the escrow guest's `lez_escrow.bin`)
are set:

```bash
LEZ_SEQUENCER_SERVICE_BIN=... LEZ_ESCROW_PROGRAM_BIN=... \
  cargo test --manifest-path lez/sidecar/Cargo.toml --all-features \
  --test standalone_sequencer -- --ignored --nocapture
```
