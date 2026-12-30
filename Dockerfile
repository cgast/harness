# =============================================================================
# Harness v2 (Rust) — Multi-stage minimal Docker build
#
# Uses rustls + bundled SQLite: no OpenSSL, no Node.js, no Python build tools.
#
# Usage:
#   docker build -t harness .
#   docker run -p 127.0.0.1:3737:3737 \
#     -e HARNESS_AUTH_TOKEN=change-me \
#     -e ANTHROPIC_API_KEY=sk-ant-... \
#     harness
# =============================================================================

FROM rust:1-slim-bookworm AS builder

WORKDIR /build

# Copy manifests first for layer caching
COPY Cargo.toml Cargo.lock ./
COPY crates/harness-core/Cargo.toml crates/harness-core/
COPY crates/harness-cli/Cargo.toml crates/harness-cli/

# Pre-build dependencies with dummy entrypoints
RUN mkdir -p crates/harness-core/src crates/harness-cli/src && \
    echo "pub fn _stub() {}" > crates/harness-core/src/lib.rs && \
    echo "fn main() {}" > crates/harness-cli/src/main.rs && \
    cargo build --release --locked && \
    rm -rf crates/harness-core/src crates/harness-cli/src

# Copy real source and build release binary
COPY crates/ crates/
RUN touch crates/harness-core/src/lib.rs crates/harness-cli/src/main.rs && \
    cargo build --release --locked --bin harness

# ── Runtime stage (minimal distroless) ───────────────────────────────────────

FROM gcr.io/distroless/cc-debian12:nonroot

WORKDIR /app

COPY --from=builder /build/target/release/harness /usr/local/bin/harness
COPY souls/ /app/souls/
COPY skills/ /app/skills/

ENV HARNESS_HOME=/data
EXPOSE 3737

ENTRYPOINT ["/usr/local/bin/harness"]
CMD ["daemon", "--bind", "0.0.0.0", "--port", "3737"]
