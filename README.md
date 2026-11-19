# Kitchen POC

A Rust CLI running a Claude sous and Claude cooks. Requires Rust, `tmux`, and an
installed, logged-in Claude Code with cross-session messaging (validated with
2.1.328). Kitchen does not perform login or require a git repository.

```sh
cargo build
export PATH="/Users/plucas/plow-pbc/plow-pbc-kitchen/target/debug:$PATH"
export KITCHEN_HOME="$HOME/.kitchen-poc/try-core"
mkdir -p "$KITCHEN_HOME/work"
cd "$KITCHEN_HOME/work"
kitchen open
```

Tell the sous: “Use the using-kitchen skill. Hire eng here and ticket it to write
hello.txt containing hello, verify it, and report back.” The sous hires the cook,
queues the ticket, receives its final report and acknowledges it. Tickets show
`Message from @sous` with their ID on the first line.

From another terminal with the same PATH and KITCHEN_HOME:

```sh
kitchen status
kitchen peek eng
kitchen reports
kitchen close
```

Use `kitchen open --detach` to host the sous too. Its JSON `view` command attaches
to the isolated server. `open` after a sous exit starts a fresh sous, preserves live
cooks and replays unacknowledged reports. Full conversation resume is not implemented
yet. The host's keyboard/screen operations are manual; automatic popup detection
is not implemented yet. A first-run trust prompt can be handled in the displayed
pane or with `kitchen press NAME Enter --expect 'text visible on screen'`.

Other commands: `hire NAME --role eng|review --cwd PATH`, `ticket NAME "TEXT"`,
`reports --ack ID`, `clock-out NAME`. Successful commands return JSON; failures
return one coded error line. `hook` is always silent and successful.

The embedded plugin is written under KITCHEN_HOME and loaded per launch. It
contains hooks, roles, the sous prompt and the `using-kitchen` skill. Agent PATHs
and absolute hook commands select this binary. Global Claude/Codex settings are
not edited. Per-launch settings override the statusline with a silent POC hook
so an existing Python kitchen statusline is not invoked.

The supervisor owns state, queues tickets until cooks are idle, persists reports
before forwarding them, and never silently resends an uncertain delivery after a
crash. A completed turn is not a guarantee of successful work: read the report's
STATUS and evidence. Background shell work keeps the ticket active until its final
Stop. A StopFailure pauses delivery and preserves Claude's error/reset details;
manual intervention is required. `reports` is the fallback if inbox delivery fails.

```sh
just test
cargo test --all-features handles_windows_and_socket_cleanup -- --ignored
cargo build
```

Normal tests use a test-only process host with deterministic fake agents; the
ignored test exercises the real host in a disposable server. Build without features
for normal use. Recorded real-Claude validation: [Chunk 2 evidence](docs/spikes/chunk-2-evidence.md).
