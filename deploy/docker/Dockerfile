# syntax=docker/dockerfile:1
FROM rust:1.90-bookworm AS builder

WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY migrations ./migrations
COPY src ./src
RUN cargo build --release --locked

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates tzdata curl \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /build/target/release/music-downloader /usr/local/bin/music-downloader

ENV MUSIC_DL_BIND_ADDRESS=0.0.0.0:3080 \
    MUSIC_DL_DATA_DIR=/data \
    TZ=Asia/Shanghai

VOLUME ["/data"]
EXPOSE 3080

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:3080/api/health || exit 1

ENTRYPOINT ["/usr/local/bin/music-downloader"]
