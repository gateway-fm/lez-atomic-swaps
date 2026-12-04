FROM cgr.dev/chainguard/glibc-dynamic:latest@sha256:5bb932663cff4fb276186720e0357af55c5e47f12e4d9f44ea0060fa3e7bca88

LABEL org.logos-co.atomic-swaps.purpose="local-lez-v0.4-services"
LABEL org.opencontainers.image.source="https://github.com/logos-blockchain/logos-execution-zone"
LABEL org.opencontainers.image.version="v0.4.1"
LABEL org.opencontainers.image.revision="347821138182b9daf09b5a8472ef003d959f51b2"
LABEL org.opencontainers.image.licenses="MIT OR Apache-2.0"

# The LEZ v0.4.1 sequencer and indexer, upstream's sequencer_service and
# indexer_service built from the pinned tag (scripts/from-scratch.sh
# build:lez-services); compose.yaml runs each as its own service. r0vm is the
# prover LEZ's own images carry beside them.
COPY --chmod=0555 sequencer_service indexer_service /usr/local/bin/
COPY --chmod=0555 r0vm /usr/local/bin/r0vm
COPY --chmod=0555 lez-runtime-healthcheck /usr/local/bin/lez-runtime-healthcheck

ENV HOME=/tmp
ENV RISC0_SERVER_PATH=/usr/local/bin/r0vm
USER 65532:65532
