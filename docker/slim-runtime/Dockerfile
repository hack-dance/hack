# syntax=docker/dockerfile:1.7

FROM rust:1.97.1-slim-bookworm AS supervisor-build
WORKDIR /src
COPY packages/lifecycle-supervisor ./packages/lifecycle-supervisor
COPY packages/config-compiler ./packages/config-compiler
RUN cargo +1.97.1 build --locked --release --jobs 2 --manifest-path packages/lifecycle-supervisor/Cargo.toml --target-dir /build/supervisor \
  && cargo +1.97.1 build --locked --release --jobs 2 --manifest-path packages/config-compiler/Cargo.toml --target-dir /build/compiler

FROM oven/bun:1.4.4 AS hack-build

ARG HACK_VERSION=""

WORKDIR /src
COPY package.json bun.lock bunfig.toml tsconfig.json index.ts ./
COPY apps ./apps
COPY packages ./packages
COPY src ./src
RUN bun install --frozen-lockfile
# No autoload: the working directory of this CLI is a mounted project.
RUN if [ -n "${HACK_VERSION}" ] && [ "${HACK_VERSION}" != "dev" ]; then \
      bun build index.ts --compile --no-compile-autoload-dotenv --no-compile-autoload-bunfig --no-compile-autoload-tsconfig --no-compile-autoload-package-json --define "__HACK_BUILD_VERSION__=\"${HACK_VERSION}\"" --outfile /out/hack; \
    else \
      bun build index.ts --compile --no-compile-autoload-dotenv --no-compile-autoload-bunfig --no-compile-autoload-tsconfig --no-compile-autoload-package-json --outfile /out/hack; \
    fi

FROM rust:1.97.1-slim-bookworm AS cli-build
WORKDIR /src
COPY scripts/setup-cli-zig.sh scripts/fetch-zig.sh ./scripts/
COPY scripts/lib/fetch-verified.sh ./scripts/lib/
RUN apt-get update && apt-get install -y --no-install-recommends curl xz-utils && \
    bash scripts/setup-cli-zig.sh /opt/zig
ENV PATH="/opt/zig:$PATH"
COPY package.json ./
COPY src/project-private-files.json ./src/
COPY src/lib/dependency-cache.sh.in src/lib/service-catalog.json ./src/lib/
COPY src/ui/planet-animations.data.ts ./src/ui/
COPY .codex/skills/hack-cli/SKILL.md ./.codex/skills/hack-cli/
COPY .codex/skills/hack-init/SKILL.md ./.codex/skills/hack-init/
COPY .cursor/rules/hack.mdc ./.cursor/rules/
COPY packages ./packages
ARG HACK_VERSION=""
RUN if [ "$HACK_VERSION" != dev ]; then export HACK_CLI_BUILD_VERSION="$HACK_VERSION"; fi && \
    cargo +1.97.1 build --release --locked --jobs 2 --manifest-path packages/hack-cli/Cargo.toml --target-dir /build/cli

FROM oven/bun:1.4.4

ARG HACK_VERSION=dev
ARG BUILD_DATE=unknown
ARG VCS_REF=unknown

LABEL org.opencontainers.image.title="hack-slim-runtime"
LABEL org.opencontainers.image.description="Portable hack slim runtime for managed containers and remote agent environments"
LABEL org.opencontainers.image.version="${HACK_VERSION}"
LABEL org.opencontainers.image.created="${BUILD_DATE}"
LABEL org.opencontainers.image.revision="${VCS_REF}"
LABEL org.opencontainers.image.source="https://github.com/hack-dance/hack"

RUN apt-get update \
  && apt-get install -y --no-install-recommends \
    bash \
    ca-certificates \
    curl \
    git \
    openssh-client \
  && rm -rf /var/lib/apt/lists/*

COPY --from=hack-build /out/hack /usr/local/bin/hack-cli-compat
COPY --from=cli-build /build/cli/release/hack /usr/local/bin/hack
COPY --from=supervisor-build /build/supervisor/release/hack-lifecycle-supervisor /usr/local/bin/hack-lifecycle-supervisor
COPY --from=supervisor-build /build/compiler/release/hack-config-compiler /usr/local/bin/hack-config-compiler

RUN chmod 755 /usr/local/bin/hack /usr/local/bin/hack-cli-compat /usr/local/bin/hack-lifecycle-supervisor /usr/local/bin/hack-config-compiler \
  && mkdir -p /var/lib/hack /workspace

ENV HOME=/var/lib/hack
ENV HACK_EXECUTION_MODE=codex
ENV HACK_DAEMON_DISABLE_DOCKER_EVENTS=1

WORKDIR /workspace
VOLUME ["/var/lib/hack", "/workspace"]

CMD ["hack", "--help"]
