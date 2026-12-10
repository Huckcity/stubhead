# Build the Rust CLI, then run the Bun workbench with the binary on PATH.
FROM rust:1-slim AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# `run --demo` embeds the demo survey with include_bytes!.
COPY site/demo ./site/demo
RUN cargo build --release --bin stubhead

FROM oven/bun:1
RUN useradd --create-home --uid 1001 stubhead
WORKDIR /app
COPY --from=build /src/target/release/stubhead /app/target/release/stubhead
COPY --from=build /src/target/release/stubhead /usr/local/bin/stubhead
COPY site ./site
RUN mkdir -p /app/keys /data && chown -R stubhead:stubhead /app /data
ENV PORT=3000 NODE_ENV=production STUBHEAD_DATA_DIR=/data
EXPOSE 3000
# Initialize the persistent /data volume and private Ed25519 signing key with
# 0700/0600 permissions, then drop privileges immediately to the unprivileged
# stubhead user (uid 1001) before exec'ing Bun.
CMD ["sh", "-c", "mkdir -p /data /app/keys && if [ -n \"$STUBHEAD_SIGNING_KEY_PEM\" ]; then umask 077; printf '%s' \"$STUBHEAD_SIGNING_KEY_PEM\" > /app/keys/signing.pem; export STUBHEAD_SIGNING_KEY_PATH=/app/keys/signing.pem; fi && chown -R stubhead:stubhead /data /app/keys && chmod 700 /data /app/keys && if command -v setpriv >/dev/null 2>&1; then exec setpriv --reuid=1001 --regid=1001 --init-groups -- bun site/server.ts; else exec su -s /bin/sh stubhead -c 'exec bun site/server.ts'; fi"]
