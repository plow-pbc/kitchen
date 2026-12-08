# Kitchen on exe.dev: Kitchen built from this repo, Claude Code, switchboard + the Linq CLI for an iMessage
# line, and a watcher that texts the owner a Claude login link whenever Claude is logged out. See README.md.
# Build from the repo root: docker build -f exe-dev/Dockerfile .
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked

FROM node:22-bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl git procps python3 tmux \
    && rm -rf /var/lib/apt/lists/* \
    && npm install -g @linqapp/cli \
    && useradd -m -s /bin/bash kitchen \
    && install -d -o kitchen -g kitchen /home/kitchen/work
COPY exe-dev/start.sh exe-dev/login-watch.py /opt/kitchen-exe/
COPY --chown=kitchen:kitchen exe-dev/CLAUDE.md /home/kitchen/work/CLAUDE.md
COPY --from=build --chown=kitchen:kitchen /src/target/release/kitchen /home/kitchen/.local/bin/kitchen
USER kitchen
ENV PATH=/home/kitchen/.local/bin:$PATH
# Claude Code and switchboard from their own installers (both update themselves); Claude's first-run screens are
# skipped so the sous starts straight into the kitchen.
RUN curl -fsSL https://claude.ai/install.sh | bash \
    && curl -fsSL https://github.com/plow-pbc/switchboard/releases/latest/download/install.sh | sh \
    && python3 -c "import json, pathlib; p = pathlib.Path.home() / '.claude.json'; \
d = json.loads(p.read_text()) if p.exists() else {}; d['hasCompletedOnboarding'] = True; \
d.setdefault('projects', {})['/home/kitchen/work'] = {'hasTrustDialogAccepted': True}; p.write_text(json.dumps(d))"
# exe.dev runs the command as root and logs ssh in as kitchen. The links put claude, kitchen and switchboard on
# the PATH of a plain `ssh NAME.exe.xyz COMMAND` too.
USER root
RUN ln -s /home/kitchen/.local/bin/claude /home/kitchen/.local/bin/kitchen /home/kitchen/.local/bin/switchboard /usr/local/bin/
LABEL exe.dev/login-user=kitchen \
      org.opencontainers.image.source=https://github.com/plow-pbc/kitchen
CMD ["/opt/kitchen-exe/start.sh"]
