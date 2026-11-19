# Kitchen

Run a team of Claude Code agents in tmux, led by a Claude Code session you talk to.

Kitchen is a proof of concept. The session you talk to is the **sous**. It sends
**tickets** (tasks) to **cooks** (coding agents) and receives their final responses
as **reports**.

Requires Rust, tmux, and an installed, logged-in Claude Code. Kitchen does not
perform login or require a Git repository.

## Start a kitchen

```sh
cargo build
export PATH="$PWD/target/debug:$PATH"
export KITCHEN_HOME="$HOME/.kitchen-poc"
mkdir -p "$KITCHEN_HOME/demo"
cd "$KITCHEN_HOME/demo"
kitchen open
```

Tell the sous: “Hire eng to write hello.txt containing hello, verify it, and report
back.” The sous queues the ticket, reads the cook’s report, and acknowledges it.

From another terminal with the same PATH and KITCHEN_HOME, enter the same folder:

```sh
cd "$KITCHEN_HOME/demo"
kitchen status
kitchen peek eng
kitchen reports
```

## Attach and stop

`kitchen open --detach` starts the sous in tmux. Use `kitchen attach sous` to view
it, or `kitchen attach eng` to view a cook. Detach with Ctrl-b, then d.

After the sous exits, `kitchen open` starts a fresh sous conversation, keeps live
cooks, and replays unacknowledged reports.

`kitchen close` stops the kitchen and forgets its agents.
`close` waits up to three seconds for local agent processes to exit
and lists any survivors in `warnings`.

## Select a project

Each project folder has its own kitchen under the same `KITCHEN_HOME`.
Use `--kitchen demo` to select a project folder by name, or use the kitchen ID from
status when names collide.

## Tickets and reports

```sh
kitchen hire eng
kitchen ticket eng "Write hello.txt containing hello, verify it, and report back."
kitchen reports
```

Tickets queue until the cook is ready and idle. Kitchen saves reports before
forwarding them. Read the report’s result and evidence before acknowledging it;
a finished turn does not guarantee successful work.

`kitchen reports --ack 12345678-1234-1234-1234-123456789abc` acknowledges
the report with that ID; use the ID from `kitchen reports`. Use subcommand help, such as `kitchen hire --help`, for options.

## Inspect an agent

`kitchen peek eng` returns JSON with the agent’s captured screen.

For a prompt in a hosted pane, use
`kitchen press eng Enter --expect "text shown in the prompt"`, replacing the quoted
text with text from the captured screen. For a foreground terminal, handle the prompt
in that terminal. See `kitchen press --help` for supported keys.

## Runtime and checks

Kitchen loads its embedded plugin for each agent without editing global agent
configuration. Socket files use `/tmp/kitchen-<uid>`. Set `KITCHEN_RUNTIME_DIR` to
use another short, private directory with mode `0700`.

The Claude Code statusline appends kitchen activity to the user’s configured line.
If the supervisor is unavailable, the user’s line still prints.

```sh
just test
cargo test --all-features -- --ignored
cargo build
```

Normal tests use deterministic fake agents. Ignored tests use disposable tmux
servers. Build without test features for normal use.
