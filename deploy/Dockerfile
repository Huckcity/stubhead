# Build the Rust CLI, then run the Bun workbench with the binary on PATH.
FROM rust:1-slim AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --bin stubhead

FROM oven/bun:1
WORKDIR /app
COPY --from=build /src/target/release/stubhead /app/target/release/stubhead
COPY --from=build /src/target/release/stubhead /usr/local/bin/stubhead
COPY site ./site
ENV PORT=3000 NODE_ENV=production
EXPOSE 3000
# The Ed25519 signing key arrives as a secret env var; write it to a private
# file and point the server at it.
CMD ["sh", "-c", "if [ -n \"$STUBHEAD_SIGNING_KEY_PEM\" ]; then umask 077; mkdir -p /app/keys; printf '%s' \"$STUBHEAD_SIGNING_KEY_PEM\" > /app/keys/signing.pem; export STUBHEAD_SIGNING_KEY_PATH=/app/keys/signing.pem; fi; exec bun site/server.ts"]
