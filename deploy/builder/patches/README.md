# Patches for upstream

What this repository adds to upstream Logos/LEZ sources, one directory per
upstream module, each patch ready to offer upstream as it is. The sources stay
clean git submodules at their exact upstream commits (`third_party/`, never
edited); `from-scratch.sh` applies these to a scratch copy before the module's
own flake builds its `.lgx` (`build_logos_module`). A patch named `0001-lez-*`
applies to logos-execution-zone, the others to the module itself.

Pins (`deploy/scripts/from-scratch.sh`): logos-execution-zone v0.4.1 at
`347821138182`, logos-execution-zone-module `0fd841766ad6` (lez_core 0.8.0).
blockchain_module 0.4.0 is the released lgx, unpatched, pinned by its sha256.

## lez-v0.4.1 (the sequencer and the indexer, github.com/logos-blockchain/logos-execution-zone)

`from-scratch.sh` applies these to its own LEZ checkout (`lez-source`, at
`347821138182`) before `build:lez-services` builds `sequencer_service` and
`indexer_service`; the build reruns when the set changes
(`source-patches.stamp`). The indexer runs as upstream's `indexer_service`,
not as a Logos module: no lez-indexer-module release targets LEZ v0.4.x, so the
v0.2.4 indexer module's patches are gone.

- `0001-lez-v0.4.1-sequencer-bound-wal.patch` —
  `lez/sequencer/actors/storage`, the sequencer's store:
  `max_total_wal_size` = 256 MiB. Measured unpatched on a fresh devnet chain
  (1 s blocks, no swaps): the store's write-ahead log grew ~170 MB a minute
  and reached 4.3 GB after 21 minutes before RocksDB's own bound flushed it
  (back to 0.3 GB), a 4.3 GB sawtooth for a store whose tables hold a few
  megabytes. The v0.2.4 sequencer had the same cause (one family takes the
  whole state every block, the small families keep every log alive) with a
  higher bound (13 GB). Nothing else changes. Patched, on a fresh chain with
  the heartbeat: the store stayed between 35 and 270 MB over 30 minutes.
- `0002-lez-v0.4.1-indexer-breakpoint-interval.patch` — `lez/storage`: a
  state snapshot every 10 blocks instead of every 100 (`BREAKPOINT_INTERVAL`,
  used only by the indexer's store). Measured unpatched on the same idle
  chain: `getAccountAtBlock` replays every block since the last snapshot at
  ~0.1 s a block, 10.5 s for a block 99 past one and 0.13 s for one right
  after it; the swap actors make these reads within ~30 s attempts, and every
  transaction in the window adds to the replay. Snapshot ids are block /
  interval, so an index written with the other interval must be rebuilt (a
  fresh chain, or `scripts/repair-indexer.sh`). Upstream: make it
  configurable. Their `indexer_core` and storage tests are written for 100.
  Patched, with the heartbeat: 0.3 to 0.6 s 90 to 99 blocks past a 100-block
  boundary, 0.07 to 0.19 s right after one.
- `0003-lez-v0.4.1-indexer-bound-wal.patch` — `lez/storage`, the indexer's
  store: `max_total_wal_size` = 256 MiB. Without the 10-block snapshots the
  indexer's store grew ~0.9 MB a minute (28 MB in 25 minutes); with them only
  `cf_breakpoint` fills memtables, the other families keep every log alive,
  and the write-ahead log grew 10.5 MB a minute (318 MB after 30 minutes, the
  store 503 MB) with no flush in sight, as the v0.2.4 indexer's did.

## logos-execution-zone-module (github.com/logos-blockchain/logos-execution-zone-module)

Why (issue #197): the swap sidecar plans the exact bytes of every LEZ
transaction and must not hold the role's key; the wallet has no call that
signs for a held account without building and submitting the transaction
itself, and lez_core does not wrap the wallet FFI's own key import. On LEZ
v0.4.1 a public account's key rotates with every nonce, a witness entry
carries the key the account rotates to, and the signed value is bound to the
chain's zone, so the call signs a whole transaction message, never a value the
caller computed.

- `0001-lez-wallet-ffi-sign-public-transaction-message.patch` — upstream
  logos-execution-zone v0.4.1 (`347821138182`), `lez/core_ffi` (with `borsh`
  as its dependency and the regenerated `core_ffi.h`):
  `wallet_ffi_sign_public_transaction_message` takes the borsh bytes of a
  public transaction message, requires the held account to be its only
  signer, derives the key at the message's nonce and the next key, recomputes
  the signed value in the zone of the chain the wallet is connected to (its
  configured `zone_id`, else the sequencer's `getZoneId`) and returns the
  witness entry's `auth_data` and next key state.
- `0002-module-import-and-sign-public-account.patch` — lez_core at
  `0fd841766ad6` (0.8.0): `import_public_account(secret hex)` over the FFI's
  existing import and `sign_public_transaction_message(account_id_hex,
  message_hex)` over the call above, answering `{"auth_data", "next"}` or
  `{"error"}`; version `0.8.0-sign.1`, and a display name and description
  that say it is Gateway's patched build. Nothing else: the wallet is opened
  with lez_core's own `open`/`create_new`, and the signer socket the Node's
  sidecars talk to is served by our own module (or the tools image's
  `lez-wallet-signer`), which asks lez_core for each signature.

## logos-chat-module (github.com/logos-co/logos-chat-module)

Why: chat_module creates the Delivery node itself, from a preset name only
(`start_delivery_bootstrap`: `{mode: Core, preset, messagingOverrides:
{logLevel}}`), so its user can join only a public fleet (`logos.test`,
`logos.dev`). On that fleet a take's Chat rounds were lost or arrived minutes
late (deploy/README.md, "Two transports"); two parties' Basecamps need a
Delivery network of their own: a private cluster id, a listen address, the
other party's node as entry node.

- `0001-chat-module-delivery-config.patch` — `ChatConfig.delivery_config`:
  delivery_module's whole `createNode` JSON, used as it is in place of the
  preset's; absent or empty, nothing changes. The desks' Logos Chat bridge
  passes `LEZ_LOGOS_DELIVERY_CONFIG` (compose.logos.yaml). `from-scratch.sh
  --only nix` fetches the pinned commit (apps/basecamp/flake.lock) into a
  scratch copy, applies this and builds the module's own `lgx-portable`.
  Upstream should instead let the host own Delivery's lifecycle, as their own
  TODO in `start_delivery_bootstrap` says: chat_module would use a node the
  host configured and started.

Our own module (`modules/lez-swap-node`: launches and supervises a role's Node
inside Basecamp and serves that role's signer socket) is not an upstream patch.

| patch | lines | applies to | upstream state |
|---|---|---|---|
| lez-v0.4.1/0001 sequencer-bound-wal | 29 | logos-execution-zone `347821138182` (v0.4.1) | not yet offered |
| lez-v0.4.1/0002 indexer-breakpoint-interval | 13 | logos-execution-zone `347821138182` (v0.4.1) | not offered (upstream: make the interval configurable) |
| lez-v0.4.1/0003 indexer-bound-wal | 28 | logos-execution-zone `347821138182` (v0.4.1) | not yet offered |
| logos-execution-zone-module/0001 wallet-ffi-sign-public-transaction-message | 428 | logos-execution-zone `347821138182` (v0.4.1) | not yet offered (#197; related: logos-execution-zone-module#73, message signing) |
| logos-execution-zone-module/0002 | 246 | logos-execution-zone-module `0fd841766ad6` (lez_core 0.8.0) | not yet offered (#197) |
| logos-chat-module/0001 delivery-config | 66 | logos-chat-module `dfe8ccf3eff3` | not yet offered (upstream: the host owns Delivery's lifecycle); draft issue with the `logos.test` measurements: [logos-chat-delivery-report.md](../../../docs/upstream/logos-chat-delivery-report.md) |
