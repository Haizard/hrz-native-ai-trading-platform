# Multi-stage build for the api-gateway deployment image (Northflank).
#
# Deliberately simple: one COPY of the source, one release build. There is no
# cargo-chef / dummy-source dependency-caching trick here on purpose -- those
# are faster on rebuild but fragile, and the whole workspace compiles in a few
# minutes anyway. Optimize only if build time actually becomes a problem.

FROM rust:1.98-bookworm AS builder

WORKDIR /app

# Build tooling. We use rustls everywhere (no OpenSSL), but pkg-config is
# needed by the `ring` crate that rustls pulls in.
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config \
    && rm -rf /var/lib/apt/lists/*

# The wasm32 target, needed *before* it is strictly required.
#
# `crates/sandbox`'s build script compiles `sandbox-guest` to WASM and embeds
# the module, so any build that reaches that crate needs this target installed.
# The Linux Pine preview worker embeds the sandbox guest, so the wasm target is
# required for both gateway and worker builds.
RUN rustup target add wasm32-unknown-unknown

COPY . .

# sqlx uses the runtime query API (not the `query!` macros), so no DATABASE_URL
# is needed at build time.
# `sqlx::migrate!` does embed migrations at compile time, which is why the
# whole source tree is copied above rather than just the binary crates.
RUN cargo build --release --locked --bin api-gateway --bin pine-preview-worker --bin xtask

# ---------------------------------------------------------------------------

FROM debian:bookworm-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

COPY --from=builder /app/target/release/api-gateway /usr/local/bin/api-gateway
COPY --from=builder /app/target/release/pine-preview-worker /usr/local/bin/pine-preview-worker
COPY --from=builder /app/target/release/xtask        /usr/local/bin/xtask
COPY docker-entrypoint.sh /usr/local/bin/docker-entrypoint.sh
COPY start.sh /app/start.sh
RUN chmod +x /usr/local/bin/docker-entrypoint.sh /app/start.sh

# Runtime assets. Both are resolved relative to the working directory:
#   `/`            serves `frontend/mvp/index.html`
#   the agent      loads the skill library from `skills/`
#
# Neither was copied before, and the failure was quiet rather than loud -- the
# page 404'd and the agent started with an empty methodology library, which
# reads as "no matching skill" rather than "the files are not in the image".
# Anything the gateway reads at runtime has to be listed here.
COPY --from=builder /app/frontend   /app/frontend
COPY --from=builder /app/skills     /app/skills
COPY --from=builder /app/models/kronos /app/models/kronos
# The reference strategy, served at /strategies/reference so the editor has a
# document to start from. Same rule as the others: read at runtime, so it has
# to be listed here.
COPY --from=builder /app/strategies /app/strategies

# 0.0.0.0 matters: the local default is 127.0.0.1, which would make the
# container unreachable from outside.
# BIND_ADDR is resolved by the entrypoint from the host's PORT variable, so a
# managed host that assigns a dynamic port still reaches the server. The
# fallback is 8080; the gateway always binds 0.0.0.0 in the container.
ENV RUST_LOG=info \
    KRONOS_WEIGHTS_DIR=/app/models/kronos \
    RUN_MIGRATIONS=true

EXPOSE 8080

# /healthz is liveness only (it does not touch the database), so a slow or
# unreachable DB won't flap the container. Use the same PORT the entrypoint
# passes to the gateway.
HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD curl -fsS "http://127.0.0.1:${PORT:-8080}/healthz" || exit 1

ENTRYPOINT ["docker-entrypoint.sh"]
CMD ["api-gateway"]
