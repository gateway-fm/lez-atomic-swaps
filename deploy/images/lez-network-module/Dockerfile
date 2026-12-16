# The LEZ network's Bedrock node as a Logos module: the released
# blockchain_module 0.4.0 a Basecamp user installs
# (logos-modules-release blockchain_module-v0.4.0, node logos-blockchain 0.4.0,
# the release LEZ v0.4.1 is built against; staged by from-scratch.sh and
# checked against its sha256 here too) in a headless logoscore, the Logos
# runtime the tools image hosts lez_core in. run.sh has the module start the
# node with the node settings and the chain's deployment settings gen-config.sh
# renders (LEZ_NETWORK_NODE_CONFIG, LEZ_NETWORK_NODE_DEPLOYMENT): the devnet's
# only block producer, its HTTP API on :18080, its chain in the working
# directory's ./state.
# Not the LEZ Network desk in a Basecamp, as on LEZ v0.2: the module speaks
# Logos protocol 0.9.0 and the pinned Basecamp 0.2.0 protocol 0.2.0, which loads
# it and never gets an answer to start() (deploy/README.md, "network").
# logos-blockchain-tools-genesis, upstream's genesis ceremony built from the
# node's release tag (from-scratch.sh build:bedrock-tools), rides along:
# gen-config.sh runs it from this image to make each new chain's deployment
# settings.

FROM debian:trixie-slim@sha256:f6b08b09a05725f9431502d3b5714f5c4576e82c1a84fa1debe0c24a7e0c3ec4 AS fetch
ARG TARGETARCH
ARG LOGOSCORE_VERSION=0.2.3
ARG LOGOSCORE_SHA256_AMD64=2e6eb1b7c971ceb35979d814ad1f16fc298f8f5d78a9e814546befbce871bbbb
ARG LOGOSCORE_SHA256_ARM64=cecb818c338fe98b6de3265126fa617738a588bf89caa3691066fb1d6a50cdd1
ARG BLOCKCHAIN_MODULE_SHA256=e10d8cca1a11cd5e3886c9d7ca44a00d5f2aafd2a3c490509607901571d1aa5b
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
# hadolint ignore=DL3008
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends ca-certificates curl squashfs-tools >/dev/null && rm -rf /var/lib/apt/lists/*
WORKDIR /fetch
COPY blockchain_module.lgx module.lgx
RUN set -eu; \
    echo "$BLOCKCHAIN_MODULE_SHA256  module.lgx" | sha256sum -c -; \
    case "${TARGETARCH:-amd64}" in \
      amd64) arch=x86_64; sum="$LOGOSCORE_SHA256_AMD64"; variant=linux-amd64 ;; \
      arm64) arch=aarch64; sum="$LOGOSCORE_SHA256_ARM64"; variant=linux-arm64 ;; \
      *) echo "unsupported arch ${TARGETARCH}" >&2; exit 1 ;; \
    esac; \
    curl -fsSL -o logoscore.tar.gz "https://github.com/logos-co/logos-logoscore-cli/releases/download/${LOGOSCORE_VERSION}/logoscore-${arch}-linux.tar.gz"; \
    echo "$sum  logoscore.tar.gz" | sha256sum -c -; \
    tar -xzf logoscore.tar.gz; img="logoscore-${arch}.AppImage"; \
    shoff=$(od -An -t u8 -j 40 -N 8 "$img" | tr -d ' '); \
    shentsize=$(od -An -t u2 -j 58 -N 2 "$img" | tr -d ' '); \
    shnum=$(od -An -t u2 -j 60 -N 2 "$img" | tr -d ' '); \
    unsquashfs -q -o $((shoff + shentsize * shnum)) -d /opt/logoscore "$img" >/dev/null; \
    mkdir -p lgx /opt/lez-modules/blockchain_module; tar -xzf module.lgx -C lgx; \
    cp lgx/manifest.json /opt/lez-modules/blockchain_module/; \
    cp -r "lgx/variants/${variant}/"* /opt/lez-modules/blockchain_module/; \
    test -f /opt/lez-modules/blockchain_module/blockchain_module_plugin.so

FROM debian:trixie-slim@sha256:f6b08b09a05725f9431502d3b5714f5c4576e82c1a84fa1debe0c24a7e0c3ec4
LABEL org.opencontainers.image.source="https://github.com/logos-co/logos-modules-release/releases/tag/blockchain_module-v0.4.0"
LABEL org.opencontainers.image.version="0.4.0"
LABEL org.logos-co.atomic-swaps.purpose="lez-v0.4-network-module"
# hadolint ignore=DL3008
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends ca-certificates jq >/dev/null && rm -rf /var/lib/apt/lists/*
COPY --from=fetch /opt/logoscore /opt/logoscore
COPY --from=fetch /opt/lez-modules /opt/lez-modules
COPY --chmod=0555 logos-blockchain-tools-genesis /usr/local/bin/
COPY --chmod=0555 health.sh /usr/local/bin/lez-network-health
COPY --chmod=0555 run.sh /usr/local/bin/lez-network-run
ENV HOME=/tmp QT_QPA_PLATFORM=offscreen LANG=C.UTF-8
USER 65532:65532
WORKDIR /work
ENTRYPOINT ["/usr/local/bin/lez-network-run"]
