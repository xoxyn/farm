# ---- stage 1: toolchain + cargo-chef ----
# Builder and runtime are both Debian bookworm, so the binary's libc matches.
FROM rust:1-bookworm AS chef
RUN cargo install --locked cargo-chef
WORKDIR /app

# ---- stage 2: compute the "recipe" (just the dependency list) ----
FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

# ---- stage 3: build ----
FROM chef AS builder
COPY --from=planner /app/recipe.json recipe.json
# This layer only changes when dependencies change. This is the cache.
RUN cargo chef cook --release --recipe-path recipe.json
# Now your code. Editing it only redoes the steps from here.
COPY . .
RUN cargo build --release --bin worker

# ---- stage 4: the image you actually ship ----
FROM debian:bookworm-slim AS runtime
# CA certificates come from the builder stage, so this stage needs no apt and no network.
COPY --from=builder /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=builder /app/target/release/worker /usr/local/bin/worker
# A numeric user works without creating an account. The worker writes nothing to disk.
USER 10001:10001
CMD ["worker"]
