# syntax=docker/dockerfile:1
# agentd's helper image, built locally by scripts/build-images.sh and never
# pulled from a registry:
# - /agentd-proxy: the egress proxy sidecar (the entrypoint);
# - /agentd-relay: the preview relay, statically linked, which agentd copies
#   into sandboxes (any image, glibc or musl) at creation. glibc's static-link
#   warnings about getaddrinfo/getpwuid do not apply: it connects to IP
#   literals only.
#
# Runtime image: distroless (no shell, no package manager), non-root.

FROM docker.io/library/rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p agentd-proxy \
 && cp target/release/agentd-proxy /agentd-proxy \
 && host=$(rustc -vV | sed -n 's/^host: //p') \
 && RUSTFLAGS="-C target-feature=+crt-static" \
    cargo build --release --locked -p agentd-relay --target "$host" \
 && cp "target/$host/release/agentd-relay" /agentd-relay \
 && (ldd /agentd-relay 2>&1 || true) | grep -qE "statically linked|not a dynamic executable"

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /agentd-proxy /agentd-proxy
COPY --from=build /agentd-relay /agentd-relay
USER 65532:65532
ENTRYPOINT ["/agentd-proxy"]
