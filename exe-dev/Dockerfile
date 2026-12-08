# Kitchen on exe.dev (see README.md). Build from the repo root: docker build -f exe-dev/Dockerfile .
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked

FROM node:22-bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl git procps python3 tmux \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -m -s /bin/bash kitchen \
    && install -d -o kitchen -g kitchen /home/kitchen/work
COPY exe-dev/start.sh exe-dev/login-watch.py /opt/kitchen-exe/
COPY --chown=kitchen:kitchen exe-dev/CLAUDE.md /home/kitchen/work/CLAUDE.md
COPY --from=build --chown=kitchen:kitchen /src/target/release/kitchen /home/kitchen/.local/bin/kitchen
USER kitchen
ENV PATH=/home/kitchen/.local/bin:$PATH
# Claude Code updates itself; plow is pinned to a signed release, whose installer checks its signature and checksum.
# Skipping Claude's first-run screens lets the sous start at once.
ARG PLOW_TAG=plow-v0.1.0-1
RUN curl -fsSL https://claude.ai/install.sh | bash \
    && curl -fsSL "https://releases.plow.co/latch-cli/releases/$PLOW_TAG/install.sh" | sh -s -- "$PLOW_TAG" && test -x "$HOME/.local/bin/plow" \
    && python3 -c "import json, pathlib; p = pathlib.Path.home() / '.claude.json'; \
d = json.loads(p.read_text()) if p.exists() else {}; d['hasCompletedOnboarding'] = True; \
d.setdefault('projects', {})['/home/kitchen/work'] = {'hasTrustDialogAccepted': True}; p.write_text(json.dumps(d))"
# exe.dev runs the command as root and logs ssh in as kitchen. The links put claude, kitchen and plow on
# the PATH of a plain `ssh NAME.exe.xyz COMMAND` too.
USER root
RUN ln -s /home/kitchen/.local/bin/claude /home/kitchen/.local/bin/kitchen /home/kitchen/.local/bin/plow /usr/local/bin/
LABEL exe.dev/login-user=kitchen \
      org.opencontainers.image.source=https://github.com/plow-pbc/kitchen
CMD ["/opt/kitchen-exe/start.sh"]
