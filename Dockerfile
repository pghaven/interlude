# Stage 1: build
FROM rust:1.90-bookworm AS builder
WORKDIR /app

RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*

# Cache the dependencies: build once against stub sources. Cargo checks every
# workspace member.
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
RUN mkdir -p src/bin \
    && echo "" > src/lib.rs \
    && echo "fn main() {}" > src/main.rs \
    && echo "fn main() {}" > src/bin/interlude_worker.rs \
    && cargo build --release --bin interlude --bin interlude-worker \
    && rm -rf src \
    && rm -rf target/release/deps/interlude* target/release/deps/libinterlude* \
        target/release/deps/interlude_worker* target/release/.fingerprint/interlude-*

# Build the real thing. migrations/ is embedded at compile time (sqlx::migrate!).
COPY migrations/ migrations/
COPY src/ src/
RUN cargo build --release --bin interlude --bin interlude-worker

# Stage 2: runtime
FROM debian:bookworm-slim
WORKDIR /app

# ffmpeg processes episodes; lsof tells the worker whether a file is still open
# before it deletes it; gosu lets the worker's entrypoint drop root.
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates gosu ffmpeg lsof && rm -rf /var/lib/apt/lists/*

COPY --from=builder /app/target/release/interlude /app/interlude
COPY --from=builder /app/target/release/interlude-worker /app/interlude-worker

COPY scripts/interlude-worker-entrypoint.sh /app/scripts/interlude-worker-entrypoint.sh
RUN chmod +x /app/scripts/interlude-worker-entrypoint.sh

RUN useradd -m -u 1000 interlude
USER interlude

ENV RUST_LOG=info
EXPOSE 3331

CMD ["/app/interlude", "serve", "--port", "3331"]
