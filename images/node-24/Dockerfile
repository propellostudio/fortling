# fortling catalog image `base/node-24`: Node.js 24 and common tools.
# Embedded in fortling and built by the daemon on first use (never pulled). The
# agent CLI is not here: fortling installs the one a repo uses, at its version,
# as a layer on top.
#
# The sandbox runs it as your uid (not root), with a writable /workspace, a
# per-repo home and cache volume, and no network except its egress proxy.

FROM docker.io/library/node:24-bookworm-slim

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates curl git less openssh-client procps ripgrep \
 && rm -rf /var/lib/apt/lists/*

# CLIs cannot update themselves (root-owned; the registry is not allowed by
# default): `fortling agents update` installs a new version as a new layer.
ENV DISABLE_AUTOUPDATER=1 \
    NO_UPDATE_NOTIFIER=1 \
    NPM_CONFIG_UPDATE_NOTIFIER=false

LABEL dev.fortling.catalog="node-24"
