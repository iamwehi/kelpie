# syntax=docker/dockerfile:1

# The Kelpie bridge, for machines that run herdr in a container (or next to one).
# Build from the repository root:
#   docker build -t kelpie-bridge .
# Run it with the herdr socket and a config directory mounted; see README.md.
#
# CI passes `--build-arg BRIDGE=prebuilt` to package a bridge it has already built, from
# dist/docker/<arch>/kelpie-bridge (arch as in TARGETARCH: amd64, arm64), instead of compiling
# it again here.
ARG BRIDGE=source

FROM docker.io/library/rust:1.100.1-slim-trixie AS source
WORKDIR /src
COPY . .
# The toolchain file also asks for Android targets, which this build does not need.
ENV RUSTUP_TOOLCHAIN=1.100.1
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --locked --release -p kelpie-bridge \
    && cp target/release/kelpie-bridge /kelpie-bridge

FROM scratch AS prebuilt
ARG TARGETARCH
COPY --chmod=0755 dist/docker/${TARGETARCH}/kelpie-bridge /kelpie-bridge

FROM ${BRIDGE} AS bridge

FROM docker.io/library/debian:trixie-slim
ARG VERSION=dev
ARG REVISION=unknown
# Keep in sync with docs/VERSIONS.md and tools/test-host/Containerfile.
ARG HERDR_VERSION=0.9.5
ARG HERDR_SHA256_ARM64=17d7536f2da50859523680ef279dffcac8e4a235f4e46fe8da6c2ec44141897c
ARG HERDR_SHA256_AMD64=14d9e8bc8b4a9e0118d77c32266f76d461f09b40342eb23752960bd89f59929d

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && case "$(dpkg --print-architecture)" in \
        arm64) asset=herdr-linux-aarch64; sum=$HERDR_SHA256_ARM64 ;; \
        amd64) asset=herdr-linux-x86_64; sum=$HERDR_SHA256_AMD64 ;; \
        *) echo "unsupported architecture" >&2; exit 1 ;; \
    esac \
    && curl -fsSL -o /usr/local/bin/herdr \
        "https://github.com/herdrdev/herdr/releases/download/v$HERDR_VERSION/$asset" \
    && echo "$sum  /usr/local/bin/herdr" | sha256sum -c \
    && chmod +x /usr/local/bin/herdr \
    && useradd --create-home --uid 1000 --shell /usr/sbin/nologin kelpie \
    && install -d -o kelpie -g kelpie -m 0700 /home/kelpie/.ssh /run/kelpie

COPY --from=bridge /kelpie-bridge /usr/local/bin/kelpie-bridge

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
