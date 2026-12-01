# The LEZ network's Bedrock node in a Basecamp: the basecamp-ui image's
# Basecamp (build context "basecamp", compose.yaml) hosting blockchain_module,
# a runtime module of its bundle (staged by from-scratch.sh): the same .lgx a
# Basecamp user installs (logos-modules-release blockchain_module-v0.4.0, node
# logos-blockchain 0.4.0, the release LEZ v0.4.1 is built against), pinned by
# its sha256 in from-scratch.sh. Its LEZ Network desk starts the module with
# the node settings and the chain's deployment settings gen-config.sh renders
# (LEZ_NETWORK_NODE_CONFIG, LEZ_NETWORK_NODE_DEPLOYMENT): the devnet's only
# block producer, its HTTP API on :18080, its chain in the working directory's
# ./state.
# The LEZ indexer is not hosted here (no Logos indexer module targets LEZ
# v0.4.x): compose.yaml runs upstream's indexer_service as its own service.
# logos-blockchain-tools-genesis, upstream's genesis ceremony built from the
# node's release tag (from-scratch.sh build:bedrock-tools), rides along:
# gen-config.sh runs it from this image to make each new chain's deployment
# settings.
# "basecamp" is a build context (compose.yaml: service:basecamp-ui), not a registry image.
# hadolint ignore=DL3006
FROM basecamp
LABEL org.opencontainers.image.source="https://github.com/logos-co/logos-modules-release/releases/tag/blockchain_module-v0.4.0"
LABEL org.opencontainers.image.version="0.4.0"
LABEL org.logos-co.atomic-swaps.purpose="lez-v0.4-network-module"
COPY --chmod=0555 logos-blockchain-tools-genesis /usr/local/bin/
COPY --chmod=0555 health.sh /usr/local/bin/lez-network-health
ENV BASECAMP_ROLE=network BASECAMP_USER_DIR=/work/basecamp LANG=C.UTF-8
USER 65532:65532
WORKDIR /work
