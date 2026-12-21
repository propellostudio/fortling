# fortling catalog image `base/go-1.25`: Go 1.25, plus Node.js 24 (agent CLIs are
# npm packages) and common tools. Embedded in fortling and built by the daemon on
# first use (never pulled); see images/node-24/Dockerfile.

FROM docker.io/library/node:24-bookworm-slim AS node

FROM docker.io/library/golang:1.25-bookworm

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates curl git less openssh-client procps ripgrep \
 && rm -rf /var/lib/apt/lists/*

COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules /usr/local/lib/node_modules
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
 && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx \
 && node --version && npm --version

ENV DISABLE_AUTOUPDATER=1 \
    NO_UPDATE_NOTIFIER=1 \
    NPM_CONFIG_UPDATE_NOTIFIER=false \
    GOTOOLCHAIN=local

LABEL dev.fortling.catalog="go-1.25"
