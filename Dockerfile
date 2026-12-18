# Build Stage
FROM rust:1-slim-bookworm AS builder
WORKDIR /app

# Install build dependencies
RUN apt-get update && apt-get install -y pkg-config libssl-dev cmake build-essential clang libclang-dev

# Copy workspace source code
COPY . .

# Build the release binary
RUN cargo build --release --workspace

# Runtime Stage
FROM debian:bookworm-slim
WORKDIR /app

# Install runtime dependencies for networking
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*

# Copy the compiled binary from the builder
COPY --from=builder /app/target/release/thunder-cli /usr/local/bin/thunder-cli
COPY --from=builder /app/Core-Engine/contracts /app/Core-Engine/contracts

# Run as an unprivileged user; the data directory must be writable by it.
RUN useradd --system --uid 10001 --home-dir /app thunder \
    && mkdir -p /app/node_data \
    && chown -R thunder:thunder /app/node_data
USER thunder

# Set the entrypoint to the CLI node runner.
# The node key is required: pass it with --secret-file (e.g. a Docker secret)
# or the THUNDER_NODE_SECRET environment variable. There is no default key.
ENTRYPOINT ["thunder-cli", "node", "start"]

# Expose ports (9000 for P2P, 8080 for JSON-RPC)
EXPOSE 9000 8080
