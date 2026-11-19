# Kitchen

Run a team of Claude Code and Codex agents in tmux, led by a Claude Code session you talk to.

Kitchen is a proof of concept. The session you talk to is the **sous**. It sends
**tickets** (tasks) to **cooks** (coding agents) and receives their final responses
as **reports**.

Requires Rust, tmux, and an installed, logged-in Claude Code. Kitchen does not
perform login or require a Git repository. Codex cooks also require an installed,
logged-in Codex with its shared control socket.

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

Plain `open` refuses when the sous is already running; use `kitchen attach sous`.

`kitchen suspend` stops local agents and keeps their conversations, queued tickets,
reports, wiki, and notes. Check `warnings` for local processes still running or
Codex turns that could not be interrupted.

`kitchen open --resume` restores saved conversations and restarts stopped agents.
It keeps running agents in place, including a running sous. If a conversation
cannot be restored, a fresh replacement warns that it was lost and marks that
cook’s active and queued tickets interrupted. Check the warning before sending
new work. If a resumed process exits, retry with `kitchen open --resume`.
Interrupted work is never resent automatically.

`kitchen close` stops the kitchen and forgets its agents. It clears notes and
keeps the wiki. Codex threads are archived on close. If `kitchen open NAME` added
the kitchen’s worktree, close removes it when it has no uncommitted changes; the
branch is always kept.
`close` and `suspend` wait up to three seconds for local agent processes to exit
and list any survivors in `warnings`.

## Select a project

Each project folder has its own kitchen under the same `KITCHEN_HOME`, which
defaults to `~/.kitchen`. In a Git repository, the project folder is the work tree,
so each worktree has its own kitchen. A kitchen is named after its folder, prefixed
with the repository name unless the folder name already starts with it: the `main`
worktree of `latch-cli` is `latch-cli-main`.

Use `--kitchen latch-cli-main` to select a kitchen by name, or use the kitchen ID
from status when names collide. Inside a repository, the worktree folder name also
works, such as `--kitchen gui`. From a shell, commands walk up from the current
folder to the nearest kitchen. Inside agents, the session’s kitchen is selected
regardless of the working folder. `kitchen ls` lists known kitchens.

## Worktree kitchens

`kitchen open gui`, run inside a work tree, opens the worktree `gui` next to it and
starts that worktree’s own kitchen. If the folder doesn’t exist, Kitchen adds it,
on the existing branch `gui` or on a new branch `gui` from the current commit. A
folder with that name that isn’t a worktree of the same repository is refused.
`--detach` and `--resume` work as in the folder itself.

When a kitchen is first created, Kitchen runs `.kitchen/on-open.sh` from the work
tree it was opened from, in the new kitchen’s folder, with `KITCHEN_NAME` and
`KITCHEN_SOURCE` set. `kitchen close` runs `.kitchen/on-close.sh` the same way,
before stopping agents. A script that fails is reported in `warnings`.

## Tickets and reports

```sh
kitchen hire eng
kitchen ticket eng "Write hello.txt containing hello, verify it, and report back."
kitchen reports
```

Tickets queue until the cook is ready and idle. Kitchen saves reports before
forwarding them. Read the report’s result and evidence before acknowledging it;
a finished turn does not guarantee successful work.

`kitchen reports --ack a1b2c3d4` accepts the unique report ID prefix displayed by
commands. Use subcommand help, such as `kitchen hire --help`, for options.

`kitchen roles` lists cook roles. `kitchen status` shows agent state and context
use; unknown usage stays unknown. `kitchen status --full` includes ticket and
report history. A paused cook resumes at a known reset time or when you run
`kitchen unpause eng`.

`/clear` changes an agent’s conversation without changing its kitchen identity.
Direct messages from the person running the kitchen appear as untracked reports;
they do not discard an active ticket.

Peer tickets reach another sous under the same `KITCHEN_HOME`. For example,
`kitchen ticket sous --kitchen review "Review the changes in demo."` completes on
acceptance. The receiving sous answers with
`kitchen ticket sous --kitchen demo --reply-to a1b2c3d4 "Review complete."`, using
the sender and ticket ID from the request. That reply ends the exchange; do not
answer it again.

Agents receive `$KITCHEN_WIKI` and `$KITCHEN_NOTES`. All worktrees of a repository
share one wiki, keyed by the remote’s repository name; unrelated remotes with the
same repository name can share a wiki. Without a remote, the key is the name and
path of the folder holding the repository. Outside Git, it comes from the project
path. `kitchen open` reports `wiki_created` when it starts a new wiki. The wiki persists across
closes; notes belong to one kitchen and are cleared on close.

A cook may reply with exactly `SILENT` only when its ticket explicitly allows it.
Kitchen saves that report as acknowledged and shows it in `kitchen status --full`,
not `kitchen reports`. It does not notify the sous. Whitespace or additional text
is not an exact `SILENT` reply.

## Inspect an agent

`kitchen peek eng` returns JSON with the agent state and screen lines.
`kitchen peek eng --full` includes scrollback.

States include `starting`, `blocked`, `busy`, and `idle`. Startup and permission
alerts include a text snapshot of the visible pane when available. A quiet hang
with no blocked signal still needs a manual check.

For a prompt in a hosted pane, use
`kitchen press eng Enter --expect "text shown in the prompt"`, replacing the quoted
text with text from the visible pane. For a foreground terminal, handle the prompt
in that terminal. See `kitchen press --help` for supported keys.

## Codex cooks

```sh
kitchen hire reviewer --backend codex --role reviewer
```

The sous uses Claude Code. Codex cooks bootstrap their role before their window
opens; tickets can queue while they are starting. Kitchen sends tasks through the
shared control socket and matches reports to saved turn IDs.

Turns started by Kitchen use the `on-request` approval policy with `auto_review`
and a workspace-write sandbox with network access off. Resolve approval requests
in the attached Codex UI. Kitchen archives threads on clock-out or close; the
shared daemon stays running. A turn interrupt can leave a shell command running.

Codex accepts `astra` as shorthand for `gpt-6-astra`. Claude Code accepts `fable`,
`sonnet`, and `opus`, and maps effort `ultra` to `max`. Full model IDs pass through.

## Runtime and checks

Kitchen loads its embedded plugin for each agent without editing global agent
configuration. Socket files use `/tmp/kitchen-<uid>`. Set `KITCHEN_RUNTIME_DIR` to
use another short, private directory with mode `0700`.

The Claude Code statusline appends kitchen activity to the user’s configured line.
If the supervisor is unavailable, the user’s line still prints.

Agents launch through a login shell, picking up current shell settings. Kitchen
applies its session identity and binary path after shell startup.

```sh
just test
cargo test --all-features -- --ignored
cargo build
```

Normal tests use deterministic fake agents. Ignored tests use disposable tmux
servers. Build without test features for normal use.
