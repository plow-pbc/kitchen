# Kitchen on exe.dev (see README.md). Build from the repo root: docker build -f exe-dev/Dockerfile .
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked

# plow has no release yet: built from a pinned commit of latch-cli's plow-v0-e2e branch, with the Rust that repo pins.
FROM rust:1.99.0-bookworm AS plow
ARG PLOW_COMMIT=e7058747c4e08a884d11889722b343e9af165f18
WORKDIR /latch-cli
RUN git init -q . && git fetch -q --depth 1 https://github.com/plow-pbc/latch-cli "$PLOW_COMMIT" \
    && git checkout -q FETCH_HEAD && cd latch && cargo build --release --locked -p plow-cli

FROM node:22-bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl git procps python3 tmux \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -m -s /bin/bash kitchen \
    && install -d -o kitchen -g kitchen /home/kitchen/work
COPY exe-dev/start.sh exe-dev/login-watch.py /opt/kitchen-exe/
COPY --chown=kitchen:kitchen exe-dev/CLAUDE.md /home/kitchen/work/CLAUDE.md
COPY --from=build --chown=kitchen:kitchen /src/target/release/kitchen /home/kitchen/.local/bin/kitchen
COPY --from=plow --chown=kitchen:kitchen /latch-cli/latch/target/release/plow /home/kitchen/.local/bin/plow
USER kitchen
ENV PATH=/home/kitchen/.local/bin:$PATH
# Claude Code updates itself; skipping Claude's first-run screens lets the sous start at once.
RUN curl -fsSL https://claude.ai/install.sh | bash \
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
