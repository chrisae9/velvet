# Build from the repository root:
#   docker build -f deploy/server/Dockerfile -t velvet-server .

# ---- Stage 1: build the binary ----
# On the building machine's own processor; for another one it cross-compiles.
FROM --platform=$BUILDPLATFORM rust:1-bookworm AS build
ARG BUILDARCH
ARG TARGETARCH

RUN if [ "$BUILDARCH" = amd64 ] && [ "$TARGETARCH" = arm64 ]; then \
      apt-get update \
      && apt-get install -y --no-install-recommends gcc-aarch64-linux-gnu libc6-dev-arm64-cross \
      && rm -rf /var/lib/apt/lists/* \
      && rustup target add aarch64-unknown-linux-gnu; \
    elif [ "$BUILDARCH" != "$TARGETARCH" ]; then \
      echo "can't build for $TARGETARCH on $BUILDARCH" >&2; exit 1; \
    fi
ENV CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc

WORKDIR /src
# The whole workspace: Cargo needs every member's manifest to resolve it.
# rust-toolchain.toml is left out: it would make rustup download a second
# toolchain (with the wasm target) on top of the image's.
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY apps/mobile/rust ./apps/mobile/rust

RUN target=; \
    if [ "$BUILDARCH" != "$TARGETARCH" ]; then target=aarch64-unknown-linux-gnu; fi; \
    cargo build --release --locked -p velvet-server ${target:+--target "$target"} \
    && mkdir -p /out/data \
    && cp "target/${target:+$target/}release/velvet-server" /out/velvet-server

# ---- Stage 2: the binary on distroless (glibc, no shell) ----
FROM gcr.io/distroless/cc-debian12:nonroot

LABEL org.opencontainers.image.source="https://github.com/porplehq/velvet" \
      org.opencontainers.image.title="velvet-sync" \
      org.opencontainers.image.description="Velvet server: accounts, sync and instant-sync pushes" \
      org.opencontainers.image.licenses="AGPL-3.0-only"

COPY --from=build /out/velvet-server /usr/local/bin/velvet-server
COPY --from=build --chown=nonroot:nonroot /out/data /data

# /data holds both databases: the sync data (taskchampion-sync-server.sqlite3)
# and accounts (velvet-server.sqlite3).
ENV LISTEN=0.0.0.0:8080 \
    DATA_DIR=/data

VOLUME /data
EXPOSE 8080
USER nonroot
ENTRYPOINT ["/usr/local/bin/velvet-server"]
