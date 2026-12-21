# syntax=docker/dockerfile:1
# fortling's helper image, built locally by scripts/build-images.sh and never
# pulled from a registry:
# - /fortling-proxy: the egress proxy sidecar (the entrypoint);
# - /fortling-relay: the preview relay, statically linked, which fortling copies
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
    cargo build --release --locked -p fortling-proxy \
 && cp target/release/fortling-proxy /fortling-proxy \
 && host=$(rustc -vV | sed -n 's/^host: //p') \
 && RUSTFLAGS="-C target-feature=+crt-static" \
    cargo build --release --locked -p fortling-relay --target "$host" \
 && cp "target/$host/release/fortling-relay" /fortling-relay \
 && (ldd /fortling-relay 2>&1 || true) | grep -qE "statically linked|not a dynamic executable"

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /fortling-proxy /fortling-proxy
COPY --from=build /fortling-relay /fortling-relay
USER 65532:65532
ENTRYPOINT ["/fortling-proxy"]
