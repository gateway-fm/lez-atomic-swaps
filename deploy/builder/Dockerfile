# lez-builder — the ephemeral build image. Nothing runs from it for long: every
# use is one `docker run --rm` that builds one artifact into the provision
# directory (LEZ services, the escrow artifact, the sidecar, identities) or
# runs the one-time market bootstrap against the stack. It holds no state,
# no identity and no Docker socket unless the single step that needs one (the
# reproducible Risc0 guest build) mounts it for that run.
#
# It also carries the pinned prover toolchain (rzup, cargo-risczero, r0vm and
# RISC Zero's guest Rust toolchain at the versions LEZ v0.4.1 builds with, the
# Logos rapidsnark libraries) so no run builds it: RISC Zero ships no arm64
# Linux binaries, and building them from source takes hours. Nothing in that
# layer depends on this repository, so the image is
# published once per pin change (`.github/workflows/builder-image.yml`) and
# `scripts/from-scratch.sh` pulls it by the digest in `image.lock`, or builds
# it here when the registry is unreachable or `LEZ_BUILDER_IMAGE=local`.
#
# The base is pinned by digest: the layer cache of builder-image.yml is keyed
# on it, so a republished `ubuntu:24.04` tag would rebuild every layer. Bump
# the digest by hand (`docker buildx imagetools inspect ubuntu:24.04`).
FROM ubuntu:24.04@sha256:562111b88caa79c71391c0c4d3c2114a7d5c35915c20561fd893cb1e07929e6b

ENV DEBIAN_FRONTEND=noninteractive
# hadolint ignore=DL3008
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates curl git git-lfs gnupg jq ripgrep python3 unzip tar xz-utils bzip2 \
        pkg-config build-essential clang libssl-dev perl cmake ninja-build \
        util-linux procps socat sqlite3 xxd \
        python3-dev libpython3.12-dev \
    && rm -rf /var/lib/apt/lists/*

# docker CLI + buildx: only the escrow guest step uses them, against a socket
# mounted for that run; the daemon stays on the host.
# hadolint ignore=DL3008
RUN install -m 0755 -d /etc/apt/keyrings \
    && curl -fsSL https://download.docker.com/linux/ubuntu/gpg -o /etc/apt/keyrings/docker.asc \
    && chmod a+r /etc/apt/keyrings/docker.asc \
    && echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/ubuntu noble stable" \
        > /etc/apt/sources.list.d/docker.list \
    && apt-get update && apt-get install -y --no-install-recommends docker-ce-cli docker-buildx-plugin \
    && rm -rf /var/lib/apt/lists/*

# Toolchains are system-wide so the image runs as any uid; the caller mounts a
# cache volume as CARGO_HOME for registries and another as CARGO_TARGET_DIR.
# 1.96.0 builds this repository's own crates, 1.98.1 is LEZ v0.4.1's
# (its rust-toolchain.toml: the sequencer, the indexer and everything that
# depends on its crates), 1.100.0 is logos-blockchain 0.4.0's (the Bedrock
# node and its genesis tool).
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH="/opt/cargo/bin:${PATH}"
RUN curl -fsSL https://sh.rustup.rs -o /tmp/rustup.sh \
    && sh /tmp/rustup.sh -y --no-modify-path --default-toolchain 1.96.0 --profile minimal \
    && rustup toolchain install 1.98.1 1.100.0 --profile minimal \
    && rustup component add clippy rustfmt --toolchain 1.96.0 \
    && rm -f /tmp/rustup.sh \
    && chmod -R a+rwX /opt/rustup /opt/cargo

# ---- the pinned prover toolchain -------------------------------------------
# The same pins as scripts/from-scratch.sh (RISC0_TAG, RISC0_RUST_VERSION,
# RAPIDSNARK_URL and its digest): the versions LEZ v0.4.1 builds with
# (lez/docker/risc0-base.Dockerfile there). from-scratch.sh seeds
# provision/data/tools-arm and rapidsnark-arm from /opt/lez-tools, and every
# version is checked again where it is used.
# The image is built for linux/arm64 and linux/amd64 (builder-image.yml); the
# build platform picks the rapidsnark release and the GCC include directory.
ARG RISC0_TAG=v3.1.0
ARG RZUP_VERSION=0.6.0
ARG RISC0_RUST_VERSION=1.94.1
ARG RAPIDSNARK_RELEASE=https://github.com/logos-blockchain/logos-blockchain-rust-rapidsnark/releases/download/rapidsnark-pic-v0.0.8
ARG RAPIDSNARK_ARM64_LIB_SHA256=43553a6ae796621c63837829fb8b35c46cd8f0ffdb1d88f3761eb10ddbe59657
ARG RAPIDSNARK_AMD64_LIB_SHA256=d4133227f845ff5bfa3672eb5b9c018a6a086bfa164b176bdaf76949c7d1f423
ARG TARGETARCH
ENV LEZ_TOOLS=/opt/lez-tools \
    RAPIDSNARK_LIB_DIR=/opt/lez-tools/rapidsnark \
    BINDGEN_EXTRA_CLANG_ARGS=-I/opt/lez-tools/gcc-include \
    RISC0_HOME=/opt/lez-tools/risc0
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
RUN arch="${TARGETARCH:-$(dpkg --print-architecture)}" \
    && case "$arch" in \
         arm64) triple=aarch64-linux-gnu; asset=rapidsnark-linux-aarch64-pic-v0.0.8.zip; RAPIDSNARK_LIB_SHA256="$RAPIDSNARK_ARM64_LIB_SHA256" ;; \
         amd64) triple=x86_64-linux-gnu; asset=rapidsnark-linux-x86_64-pic-v0.0.8.zip; RAPIDSNARK_LIB_SHA256="$RAPIDSNARK_AMD64_LIB_SHA256" ;; \
         *) echo "no rapidsnark release for $arch" >&2; exit 1 ;; \
       esac \
    && [[ "$(dpkg --print-architecture)" == "$arch" ]] \
    && mkdir -p "$LEZ_TOOLS/rapidsnark" && ln -s "/usr/lib/gcc/$triple/13/include" "$LEZ_TOOLS/gcc-include" \
    && [[ -f "$LEZ_TOOLS/gcc-include/stddef.h" ]] \
    && tmp="$(mktemp -d)" \
    && curl -fsSL "$RAPIDSNARK_RELEASE/$asset" -o "$tmp/r.zip" && unzip -qo "$tmp/r.zip" -d "$tmp/r" \
    && find "$tmp/r" -name '*.a' -exec cp {} "$LEZ_TOOLS/rapidsnark/" \; \
    && echo "$RAPIDSNARK_LIB_SHA256  $LEZ_TOOLS/rapidsnark/librapidsnark.a" | sha256sum -c --strict --quiet \
    && rm -rf "$tmp"
# rzup from crates.io; r0vm, cargo-risczero and RISC Zero's guest Rust
# toolchain as RISC Zero's own release binaries where it publishes them
# (linux/amd64: `rzup install`), built from source where it does not
# (linux/arm64: r0vm from the risc0 tag, cargo-risczero from crates.io, the
# guest toolchain with `rzup build` from risc0/rust, as LEZ's own image does).
# The guest toolchain stays in RISC0_HOME, where cargo-risczero looks for it;
# r0vm and cargo-risczero are also in /opt/lez-tools/bin. The registries used
# for the installs are dropped. RZUP_GITHUB_TOKEN (a build secret, never an
# image layer) lifts GitHub's anonymous rate limit for `rzup install`.
# The risc0 tag keeps the circuits' zkrs.tar.xz in Git LFS, and their build
# scripts refuse the pointer files a plain clone leaves: the arm64 build
# pulls those archives (and nothing else from LFS) before compiling r0vm.
# `rzup build` compiles the guest toolchain's LLVM with CMake and Ninja, so
# both come with the first apt layer, before this step.
# The last check runs the one RISC Zero Rust toolchain rzup installed by its
# path, which a glob finds: rzup names the directory after the platform, and
# a toolchain `rzup build` made also after the commit it was built from
# (v1.94.1+<commit>-rust-<platform>, arm64), one `rzup install` fetched not
# (v1.94.1-rust-<platform>, amd64). Exactly one must match.
RUN --mount=type=secret,id=RZUP_GITHUB_TOKEN \
    cargo +1.98.1 install rzup --version "$RZUP_VERSION" --locked --root "$LEZ_TOOLS" \
    && if [[ -s /run/secrets/RZUP_GITHUB_TOKEN ]]; then GITHUB_TOKEN="$(cat /run/secrets/RZUP_GITHUB_TOKEN)"; export GITHUB_TOKEN; fi \
    && if [[ "$(dpkg --print-architecture)" == amd64 ]]; then \
         "$LEZ_TOOLS/bin/rzup" install rust "$RISC0_RUST_VERSION" \
         && "$LEZ_TOOLS/bin/rzup" install r0vm "${RISC0_TAG#v}" \
         && "$LEZ_TOOLS/bin/rzup" install cargo-risczero "${RISC0_TAG#v}" \
         && install -m 0755 "$RISC0_HOME"/extensions/v"${RISC0_TAG#v}"-cargo-risczero-*/{r0vm,cargo-risczero} "$LEZ_TOOLS/bin/"; \
       else \
         GIT_LFS_SKIP_SMUDGE=1 git clone --quiet --depth 1 --branch "$RISC0_TAG" https://github.com/risc0/risc0.git /tmp/risc0 \
         && git -C /tmp/risc0 lfs pull --include 'risc0/circuit/*/src/zkrs.tar.xz' \
         && ! git -C /tmp/risc0 lfs ls-files --include 'risc0/circuit/*/src/zkrs.tar.xz' | grep -q ' - ' \
         && cargo +1.98.1 install --path /tmp/risc0/risc0/r0vm --locked --root "$LEZ_TOOLS" \
         && cargo +1.98.1 install cargo-risczero --version "${RISC0_TAG#v}" --locked --bin cargo-risczero --root "$LEZ_TOOLS" \
         && git clone --quiet --depth 1 --branch "risc0-$RISC0_RUST_VERSION" https://github.com/risc0/rust.git /tmp/risc0-rust \
         && "$LEZ_TOOLS/bin/rzup" build --path /tmp/risc0-rust rust \
         && rm -rf /tmp/risc0 /tmp/risc0-rust; \
       fi \
    && rm -rf /opt/cargo/registry /opt/cargo/git "$LEZ_TOOLS/.crates.toml" "$LEZ_TOOLS/.crates2.json" "$RISC0_HOME/tmp" \
    && chmod -R a+rX "$LEZ_TOOLS" \
    && [[ "$("$LEZ_TOOLS/bin/rzup" --version)" == "rzup $RZUP_VERSION" ]] \
    && [[ "$("$LEZ_TOOLS/bin/r0vm" --version)" == "risc0-r0vm ${RISC0_TAG#v}" ]] \
    && [[ "$("$LEZ_TOOLS/bin/cargo-risczero" risczero --version)" == "cargo-risczero ${RISC0_TAG#v}" ]] \
    && shopt -s nullglob \
    && guest_rustc=("$RISC0_HOME"/toolchains/v"$RISC0_RUST_VERSION"{,+*}-rust-*/bin/rustc) \
    && [[ "${#guest_rustc[@]}" == 1 ]] \
    && "${guest_rustc[0]}" --version | grep -qF "$RISC0_RUST_VERSION"

# LEZ v0.4.1's wallet crate, which the sequencer service and everything that
# depends on the wallet build, links libpcsclite (keycard); its storage crate
# builds RocksDB with libclang. Last, so the toolchain layer above stays cached.
# hadolint ignore=DL3008
RUN apt-get update && apt-get install -y --no-install-recommends libpcsclite-dev libclang-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /workspace
