# syntax=docker/dockerfile:1
# The egress proxy sidecar (agentd-proxy). Built locally from this repository by
# scripts/build-proxy-image.sh; agentd never pulls it from a registry.
#
# Runtime image: distroless (no shell, no package manager), non-root.

FROM docker.io/library/rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p agentd-proxy \
 && cp target/release/agentd-proxy /agentd-proxy

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /agentd-proxy /agentd-proxy
USER 65532:65532
ENTRYPOINT ["/agentd-proxy"]
