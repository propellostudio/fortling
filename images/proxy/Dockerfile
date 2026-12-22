# syntax=docker/dockerfile:1
# fortling's helper image. Never pulled from a registry (D34, D66). It holds:
# - /fortling-proxy: the egress proxy sidecar (the entrypoint);
# - /fortling-relay: the preview relay, which fortling copies into sandboxes
#   (any image, glibc or musl) at creation.
# Both are static musl binaries, so the image needs no OS files at all: musl
# resolves names itself (from the /etc/resolv.conf Docker mounts), and the
# proxy's TLS roots are compiled in (webpki-roots).
#
# Who builds it:
# - a release fortling carries the binaries and assembles the image from them
#   on first Start (the `bins` stage below is how they are made:
#   scripts/build-helpers.sh);
# - a development fortling builds this file itself on first Start, through the
#   Docker API's classic builder: it drops the `--mount=type=cache` options
#   (pure caches) and sends only the Rust sources. Keep every other
#   instruction classic-builder compatible;
# - scripts/build-images.sh builds it with BuildKit (CI, the test VM).

FROM docker.io/library/rust:1-alpine AS build
RUN apk add --no-cache musl-dev binutils
WORKDIR /src
COPY . .
# An explicit --target keeps +crt-static off proc-macros (they must be dynamic).
ENV RUSTFLAGS="-C target-feature=+crt-static"
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    host=$(rustc -vV | sed -n 's/^host: //p') \
 && cargo build --release --locked --target "$host" -p fortling-proxy -p fortling-relay \
 && mkdir /out \
 && cp "target/$host/release/fortling-proxy" "target/$host/release/fortling-relay" /out/ \
 && for b in /out/*; do \
      if readelf -l "$b" | grep -q "program interpreter"; then echo "$b is not static" >&2; exit 1; fi; \
    done

# The binaries alone: `docker buildx build --target bins --output type=local,...`.
FROM scratch AS bins
COPY --from=build /out/ /

FROM scratch
COPY --from=build /out/ /
USER 65532:65532
ENTRYPOINT ["/fortling-proxy"]
