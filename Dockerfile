# ---- Stage 1: Build ----
FROM rust:1-slim-bookworm AS builder

WORKDIR /app

# Cache Cargo dependencies separately from application source edits.
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src && \
    printf 'fn main() {}\n' > src/main.rs && \
    printf '\n' > src/lib.rs && \
    cargo build --release --locked && \
    rm -rf src

COPY src/ ./src/
RUN touch src/main.rs src/lib.rs && \
    cargo build --release --locked

# ---- Stage 2: Production image ----
FROM debian:bookworm-slim AS runner

LABEL maintainer="Collab Notepad"
LABEL description="LAN real-time collaborative notepad with file sharing (Rust)"

RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates curl && \
    rm -rf /var/lib/apt/lists/* && \
    groupadd -g 1001 -r appgroup && \
    useradd -r -u 1001 -g appgroup -d /app -s /usr/sbin/nologin appuser

WORKDIR /app

COPY --from=builder /app/target/release/comark-notepad /app/comark-notepad
COPY public/ ./public/

RUN mkdir -p /app/data && chown -R appuser:appgroup /app/data

USER appuser

EXPOSE 8000

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD sh -c 'curl -sf "http://127.0.0.1:${PORT:-8000}/api/health" >/dev/null' || exit 1

ENV NODE_ENV=production \
    PORT=8000 \
    DATA_DIR=/app/data

CMD ["/app/comark-notepad"]
