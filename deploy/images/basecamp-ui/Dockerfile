# The Basecamp every Basecamp container of the stack is built on (compose.yaml
# basecamp-ui, a build-only service): the parties' (maker-node, taker-node:
# one role's desk each, on VNC), the LEZ network's (bedrock, indexer: the
# LEZ Network desk) and the Zcash node's (zebra: the Zcash Node desk). Nothing
# runs this image on its own.
FROM debian:trixie-slim

ARG DEBIAN_FRONTEND=noninteractive
# hadolint ignore=DL3008
RUN apt-get update && apt-get install -y --no-install-recommends \
        xvfb fluxbox x11vnc xdotool x11-apps imagemagick procps fonts-dejavu-core ffmpeg \
        ca-certificates nodejs \
        libopengl0 libgl1 libegl1 libxkbcommon-x11-0 libvulkan1 \
        libgles2 libgl1-mesa-dri \
    && rm -rf /var/lib/apt/lists/*

# portable (self-contained) Basecamp 0.4.0 (protocol 0.9.0) test twin with the QML
# inspector enabled; pristine role install trees; qt-mcp test framework
COPY assets/bundle /opt/basecamp
COPY assets/maker-user /var/lez-assets/maker-user
COPY assets/taker-user /var/lez-assets/taker-user
COPY assets/network-user /var/lez-assets/network-user
COPY assets/zcash-user /var/lez-assets/zcash-user
COPY assets/qt-mcp /opt/qt-mcp
COPY entrypoint.sh /entrypoint.sh
COPY delivery-config.sh /usr/local/lib/lez/delivery-config.sh
COPY open-desks.mjs /opt/lez-open-desks.mjs
COPY signer-health.sh /usr/local/bin/lez-signer-health

RUN chmod 0755 /entrypoint.sh /opt/basecamp/bin/LogosBasecamp \
    && printf '#!/bin/sh\nexec /opt/basecamp/bin/LogosBasecamp --user-dir "${BASECAMP_USER_DIR:-/var/lez/basecamp-%s-user}" "$@"\n' maker > /usr/local/bin/lez-maker-ui \
    && printf '#!/bin/sh\nexec /opt/basecamp/bin/LogosBasecamp --user-dir "${BASECAMP_USER_DIR:-/var/lez/basecamp-%s-user}" "$@"\n' taker > /usr/local/bin/lez-taker-ui \
    && chmod 0755 /usr/local/bin/lez-maker-ui /usr/local/bin/lez-taker-ui \
    && mkdir -p /var/lez \
    && cp -a /var/lez-assets/maker-user /var/lez/basecamp-maker-user \
    && cp -a /var/lez-assets/taker-user /var/lez/basecamp-taker-user \
    && chown -R 4713:4713 /var/lez /var/lez-assets \
    && chmod -R u+rwX /var/lez /var/lez-assets

# chat_module v0.4.0 publishes its account to a public contact registry at
# init; every Basecamp of this devnet names one nothing listens on instead, so
# nothing leaves the devnet (ADR 0229; compose.yaml sets it as well).
ENV DISPLAY=:0 \
    LOGOS_CHAT_CONTACT_REGISTRY_URL=http://127.0.0.1:9 \
    LIBGL_ALWAYS_SOFTWARE=1 \
    LEZ_MAKER_RPC_SOCKET=/run/lez/maker/node.sock \
    LEZ_TAKER_RPC_SOCKET=/run/lez/taker/node.sock \
    BASECAMP_ROLE=maker \
    VNC_GEOMETRY=1680x1050

EXPOSE 5900
HEALTHCHECK --interval=30s --timeout=10s --retries=10 --start-period=40s \
    CMD pgrep -f LogosBasecamp >/dev/null && /usr/local/bin/lez-signer-health || exit 1

ENTRYPOINT ["/entrypoint.sh"]
