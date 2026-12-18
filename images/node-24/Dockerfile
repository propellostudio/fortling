# syntax=docker/dockerfile:1
# agentd catalog image `base/node-24`: Node.js 24 with the common agent CLIs.
# Built locally by scripts/build-images.sh; agentd never pulls it.
#
# The sandbox runs it as your uid (not root) with HOME on a tmpfs, a writable
# /workspace and no network except its egress proxy.

FROM docker.io/library/node:24-bookworm-slim

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates curl git less openssh-client procps ripgrep \
 && rm -rf /var/lib/apt/lists/*

# Agent CLIs, installed globally (root-owned, read-only to the sandbox user).
# Pin versions with --build-arg AGENT_CLIS="pkg@x.y.z ...".
ARG AGENT_CLIS="@anthropic-ai/claude-code @openai/codex @google/gemini-cli opencode-ai"
RUN npm install -g --no-fund --no-audit --loglevel=error ${AGENT_CLIS} \
 && npm cache clean --force \
 && claude --version && codex --version && gemini --version && opencode --version

# The CLIs cannot update themselves in place (read-only for the sandbox user, and
# the registry is not on the default allowlist): rebuild the image instead.
ENV DISABLE_AUTOUPDATER=1 \
    NO_UPDATE_NOTIFIER=1 \
    NPM_CONFIG_UPDATE_NOTIFIER=false

LABEL dev.agentd.catalog="node-24"
