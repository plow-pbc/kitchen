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
mkdir -p ~/kitchen-demo
cd ~/kitchen-demo
kitchen open
```

Tell the sous: “Hire eng to write hello.txt containing hello, verify it, and report
back.” The sous queues the ticket, reads the cook’s report, and acknowledges it.

Kitchen keeps its state in `~/.kitchen`; set `KITCHEN_HOME` to use another folder.
From another terminal with the same PATH, enter the same folder:

```sh
cd ~/kitchen-demo
kitchen status
kitchen peek eng
kitchen reports
```

## Attach and stop

`kitchen open --detach` starts the sous in tmux. Use `kitchen attach sous` to view
it, or `kitchen attach eng` to view a cook. Plain `kitchen attach` shows every agent's
window, with tmux's window list; `kitchen attach --kitchen NAME` does the same for another
kitchen from any folder. `kitchen status` prints the matching tmux command as
`attach_command`. Detach with Ctrl-b, then d.

If the sous is already running in the background, `kitchen open` from a terminal
attaches to it. If it is running in another terminal, switch to that terminal.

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
the kitchen’s worktree, close also removes that worktree. It keeps the worktree if
an agent is still running, if it has uncommitted changes, untracked files or
ignored files such as build output, or if its detached HEAD is on no branch or tag.
The branch is never deleted. `worktree` in the output says whether the folder was
removed and, if not, why. To let close remove a worktree that has build output,
have `.kitchen/on-close.sh` delete that output; the script runs before the removal.
`close` and `suspend` wait up to three seconds for local agent processes to exit
and list any survivors in `warnings`.

## Select a project

Each project folder has its own kitchen under the same `KITCHEN_HOME`, which
defaults to `~/.kitchen`. In a Git repository, the project folder is the top folder
of the checkout, so each Git worktree gets its own kitchen. A kitchen is named after
its folder. In a repository, the repository’s name and a hyphen go in front: the
`main` worktree of `myapp` is `myapp-main`. Folders named `myapp` or `myapp-gui`
keep their names. The repository’s name comes from its `origin` remote or, without
one, from the folder that holds its Git directory.

Use `--kitchen myapp-main` to select a kitchen by name, or use the kitchen ID from
status when names collide. Inside the repository, the folder name alone also works:
`--kitchen gui` selects `myapp-gui`. From a shell in a Git repository, commands use
the nearest kitchen at or above the current folder, up to the repository’s top
folder. Outside Git, they use only the current folder’s own kitchen. Inside agents,
the session’s kitchen is selected regardless of the working folder. `kitchen ls`
lists known kitchens.

## Worktree kitchens

Run inside a Git checkout, `kitchen open gui` opens the kitchen of the worktree
`gui`. Where the checkouts share a bare repository (e.g. `~/p/app/.bare` with
`~/p/app/main`), that is the folder `gui` beside the checkout: `~/p/app/gui`. In a
plain clone `~/src/app`, it is `~/src/app-gui`, beside the clone, whichever of the
clone’s worktrees you run it from; `--kitchen gui` finds that kitchen the same way.
If the folder doesn’t exist, Kitchen adds the worktree there: on branch `gui` if
that branch exists, otherwise on a new branch `gui` from the current commit. If the folder exists but isn’t a worktree of
the same repository, `open` refuses. `--detach` and `--resume` work as they do
when you run `kitchen open` in that folder.

The first time a kitchen opens, Kitchen runs `.kitchen/on-open.sh` if the checkout
`open` ran from has one. The script runs with bash in the kitchen’s project folder,
with `KITCHEN_NAME` set to the kitchen name and `KITCHEN_SOURCE` to the checkout it
came from. `kitchen close` runs `.kitchen/on-close.sh` the same way, before it stops
the agents. A script that fails is listed in `warnings`, and the command carries on.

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
share one wiki, named after the repository on its `origin` remote, so two unrelated
repositories with the same name share one too. Without a remote, the wiki is named
after the folder that holds the Git directory, plus a short hash of its path.
Outside Git, it is named by a hash of the project path. When `kitchen open` starts
a new wiki, its output includes `wiki_created` with the wiki’s path. The wiki
persists across closes; notes belong to one kitchen and are cleared on close.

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
