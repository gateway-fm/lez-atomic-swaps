# LEZ escrow

The escrow program of the swaps, for LEZ v0.4.1 (`logos-blockchain/logos-execution-zone`,
tag `v0.4.1`), and the tool that deploys it.

| Directory | Crate | What it is |
|---|---|---|
| `program/` | `lez-escrow` | The handler, its messages and state, the account derivations and the fee constants clients use. Builds for the host and for the zkVM guest. |
| `methods/guest/` | `lez-escrow-guest` | The guest binary `lez_escrow`: `lee_core::actor_entrypoint!` over the handler. Its lockfile is the on-chain dependency graph. |
| `methods/` | `lez-escrow-methods` | Builds the guest in the digest-pinned RISC Zero builder image and embeds it. `tests/` runs the built guest under LEZ's own state machine. |
| `deployer/` | `lez-escrow-deployer` | Deploys the guest through the program loader as an immutable program and checks a deployed address against the pinned image id. |

Each crate is its own Cargo workspace with its own lockfile.

## The model

One escrow is one public account: the program-derived account of the deployed
program's address and the swap id. It carries the escrow program's state and,
as the native token's state on the same account, the custody. The design and
its alternatives are in ADR 0221 to 0223 (`docs/architecture/`).

`methods/guest/deployment-manifest.toml` pins the guest: the SHA-256 of the
program binary and its image id. A program address is the escrow only if its
header carries that image id and is immutable; the address itself differs per
chain and per deployer.

## Building and testing

The guest is built by `risc0-build` inside
`risczero/risc0-guest-builder:r0.1.94.1` (digest in `methods/build.rs`), so the
image id does not depend on the host. The host needs Docker, Rust 1.98.1 and a
RISC Zero toolchain installed with `rzup` (`rust` 1.94.1, `r0vm` 3.1.0).

```sh
(cd program && cargo test)            # the handler's rules
(cd methods && cargo test)            # the built guest under lee's state machine
(cd deployer && cargo test)           # the deployment plan and the header check
```

`methods/tests/escrow_engine.rs` prints the executor cycles of every message
with `-- --nocapture every_escrow_message`; `docs/lez-compute-units.md` records
them.

A build host without the builder image (arm64) embeds a guest built elsewhere:
`LEZ_ESCROW_PREBUILT_GUEST_ELF=/path/to/lez_escrow.bin`. The build refuses a
file whose image id is not the pinned one.

`scripts/verify-lez-escrow.sh` is the gate CI runs (the `lez-escrow` job of
`ci.yml`): formatting, tests, Clippy and rustdoc of the four crates with
`--locked`, the guest built in the builder image and checked against
`binary_sha256` and `image_id` of `methods/guest/deployment-manifest.toml`,
the locked LEZ sources, and each crate's `deny.toml`. It installs the RISC
Zero tools it needs into its own directory (`LEZ_ESCROW_TOOL_DIR`); the
script's header lists its other settings.

## Deploying

```sh
lez-escrow-deployer inspect
lez-escrow-deployer address --payer-secret-file payer.secret
lez-escrow-deployer deploy  --rpc-url http://127.0.0.1:3040 --payer-secret-file payer.secret
lez-escrow-deployer verify  --rpc-url http://127.0.0.1:3040 --program-account-id <base58>
```

A deployment is one transaction per 96 KiB segment of the guest's user ELF
(three) and one for the header, each paid by the payer account. The header and
segment accounts are derived from the payer's secret and the image id, so the
same payer always deploys the guest at the same address, and a run that
stopped half way continues where it stopped. The tool accepts only a sequencer
on a literal loopback address.

`deployer/tests/local_chain.rs` runs a deployment against a live sequencer when
`LEZ_ESCROW_TEST_RPC_URL` and `LEZ_ESCROW_TEST_PAYER_SECRET_FILE` are set.
