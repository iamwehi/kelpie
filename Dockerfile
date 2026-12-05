# syntax=docker/dockerfile:1

# The Kelpie bridge, for machines that run herdr in a container (or next to one).
# Build from the repository root:
#   docker build -t kelpie-bridge .
# Run it with the herdr socket and a config directory mounted; see README.md.

FROM docker.io/library/rust:1.100.1-slim-trixie AS build
WORKDIR /src
COPY . .
# The toolchain file also asks for Android targets, which this build does not need.
ENV RUSTUP_TOOLCHAIN=1.100.1
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --locked --release -p kelpie-bridge \
    && cp target/release/kelpie-bridge /kelpie-bridge

FROM docker.io/library/debian:trixie-slim
ARG VERSION=dev
ARG REVISION=unknown

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 1000 --shell /usr/sbin/nologin kelpie \
    && install -d -o kelpie -g kelpie -m 0700 /run/kelpie

COPY --from=build /kelpie-bridge /usr/local/bin/kelpie-bridge

LABEL org.opencontainers.image.title="Kelpie bridge" \
      org.opencontainers.image.description="Expose herdr agents to the Kelpie Android app" \
      org.opencontainers.image.source="https://github.com/iamwehi/kelpie" \
      org.opencontainers.image.licenses="AGPL-3.0-or-later" \
      org.opencontainers.image.version="$VERSION" \
      org.opencontainers.image.revision="$REVISION"

USER kelpie
ENV HOME=/home/kelpie \
    XDG_RUNTIME_DIR=/run/kelpie

# API socket: /run/kelpie/kelpie/bridge.sock (mount /run/kelpie to reach it from the host).
# Config and keys: /home/kelpie/.config/kelpie (mount it to keep the host identity).
ENTRYPOINT ["kelpie-bridge"]
CMD ["run"]
