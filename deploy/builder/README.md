# Ephemeral builder (native arm64 and amd64)

`Dockerfile` builds `lez-builder:local` (`<LEZ_IMAGE_PREFIX>-builder:local`
for a stack with images of its own). `scripts/from-scratch.sh` runs it only
as `docker run --rm`, one step at a time, to produce the artifacts the stack
cannot pull from a registry: the pinned LEZ v0.4.1 services (sequencer and
indexer), the Bedrock genesis tool (logos-blockchain-tools-genesis from
logos-blockchain 0.4.0; the node itself is the released blockchain_module),
the digest-pinned escrow artifact (guest and lez-escrow-deployer, through
`scripts/verify-lez-escrow.sh`), the LEZ sidecar, the identity tool
(`genesis-identity/`) and the wallet identities.

The image carries three Rust toolchains (1.96.0 for this repository's crates,
1.98.1 for LEZ v0.4.1 and what depends on it, 1.100.0 for the Bedrock
genesis tool) and
the pinned prover toolchain under `/opt/lez-tools`: `rzup`, `cargo-risczero`
and `r0vm` at the risc0 tag, RISC Zero's guest Rust toolchain
(`/opt/lez-tools/risc0`, `RISC0_HOME`) and the Logos rapidsnark libraries, the
same pins `from-scratch.sh` names. On linux/amd64 the RISC Zero tools are RISC
Zero's own release binaries (`rzup install`); on linux/arm64, where it
publishes none, they are built from source in the image build. Nothing in that
layer depends on this repository, so it is built once per pin change by
`.github/workflows/builder-image.yml` on a native runner for each of
linux/arm64 and linux/amd64, published as one multi-platform image
`ghcr.io/gateway-fm/lez-atomic-swaps/lez-builder`, and consumed by the digest
in `image.lock`: `from-scratch.sh` pulls that reference (Docker takes the
host's architecture) and tags it with the local name, then seeds
`provision/data/tools-arm` and `rapidsnark-arm` from it, while every version
and digest check still runs. With no lock, no registry access, or
`LEZ_BUILDER_IMAGE=local`, the image is built here from the same Dockerfile.
`from-scratch.sh` checks that the image it is about to use carries the
toolchains it pins and refuses one that does not: an image pulled by a digest
recorded before a pin moved is dropped and the image is built here. Changing a
pin means editing the Dockerfile and the scripts together, letting the
workflow publish, and committing the new digest to `image.lock` in the same
pull request.

Nothing persists in it. Registries and build targets live in named Docker
volumes (`lez-build-*`), outputs land in the provision directory, and the only
step that ever sees the host Docker socket is the reproducible Risc0 guest
build, for the duration of that one run. It takes part in no swap.

## Source patches

`patches/<pin>/*.patch` are what this repository adds to pinned upstream
Logos/LEZ sources; the build applies them to its checkout or to a scratch copy
of a `third_party/` submodule before the upstream build runs. They are kept
ready to offer upstream: `patches/README.md` says what each one does.

## genesis-identity

`genesis-identity/` is `lez-genesis-identity`, the one tool that mints the
devnet's account identities (`--mint`) and prints a LEZ v0.4.1 account's id
and initial key state from its secret (README there); `gen-config.sh` funds
the devnet's accounts by those keys.
