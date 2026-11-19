# Kitchen

Run a team of Claude Code and Codex agents, led by a Claude Code session you talk to.

The session you talk to is the **sous**. The sous hands **tickets** (tasks) to **cooks** (coding agents) and
reads their **reports** when they finish.

## Install

```sh
curl -fsSL https://releases.plow.co/kitchen/install.sh | sh
```

The installer downloads the right build for your machine, checks its checksum, and puts `kitchen` on your PATH.
Or download the binary for your platform from the latest release.

You need macOS or Linux, tmux, and Claude Code, installed and logged in. Codex is only needed for Codex cooks.

## Quick start

```sh
cd your-project
kitchen open
```

`kitchen open` starts a kitchen for this folder and puts you in a conversation with the sous. Ask for what you want
done, for example: "Hire eng to write hello.txt containing hello, verify it, and report back." The sous hires the
cook, sends the ticket and reads the report.

## Commands you'll use

| Command | What it does |
| --- | --- |
| `kitchen open` | Starts this folder's kitchen and puts you in a conversation with the sous. |
| `kitchen open --detach` | Starts the kitchen in the background. Run `kitchen open` again to talk to the sous. |
| `kitchen attach` | Shows every cook, and lets you switch between them. Press Ctrl-b, then d, to leave. |
| `kitchen suspend` | Stops the kitchen and saves every conversation and queued ticket. `kitchen open --resume` brings it back. |
| `kitchen close` | Stops the kitchen and forgets its cooks. |

Every kitchen command works on the kitchen for the folder you run it in. To be explicit, or to reach a kitchen from
any folder, add `--kitchen NAME`; `kitchen ls` lists the names.

## Commands your sous runs for you

You rarely need these. Each prints JSON; add `--pretty` to indent it.

| Command | What it does |
| --- | --- |
| `kitchen status` | Shows every cook, what it's doing and its unread reports. |
| `kitchen hire eng` | Adds a cook named eng. `kitchen roles` lists the roles it can take. |
| `kitchen hire reviewer --backend codex` | Adds a Codex cook. |
| `kitchen ticket eng "Write hello.txt"` | Gives eng a task; it waits until eng is free. |
| `kitchen reports` | Lists unread reports. `kitchen reports --ack ID` marks one read. |
| `kitchen peek eng` | Shows a cook's screen without switching to it. |
| `kitchen unpause eng` | Resumes a cook paused by a rate limit. |
| `kitchen clock-out eng` | Stops a cook and marks its unfinished tickets interrupted. |
| `kitchen ls` | Lists your kitchens. |

`kitchen help COMMAND` shows every option.

## Worktrees

Each folder has its own kitchen, and in a Git repository each worktree does. Inside a checkout, `kitchen open gui`
opens a kitchen in a worktree next to that checkout, adding it on branch `gui` if it doesn't exist yet. From a plain
clone at `~/src/myapp` it uses `~/src/myapp-gui`, and from `~/src/myapp/main`, where worktrees already share a
folder, it uses `~/src/myapp/gui`. It works the same from any worktree of the repository.
`kitchen close` removes a worktree it added, unless a cook is still running there or it has files Git isn't tracking
or hasn't committed. The branch is always kept.

If the checkout has `.kitchen/on-open.sh`, it runs in a new kitchen's folder the first time that kitchen opens, with
`KITCHEN_NAME` and `KITCHEN_SOURCE` (the checkout it came from) set. `.kitchen/on-close.sh` runs the same way before
`kitchen close`; use it to delete build output so the worktree can be removed.

## Updating

```sh
kitchen update
```

This replaces `kitchen` with the newest release and restarts running kitchens on it. Your cooks keep running.

## Where things live

Kitchen keeps its state in `~/.kitchen`; set `KITCHEN_HOME` to use another folder. Each kitchen has **notes**, which
are cleared on close, and every worktree of a repository shares one **wiki**, which is kept. Cooks find them in
`$KITCHEN_NOTES` and `$KITCHEN_WIKI`.

## Build from source

```sh
cargo build
just test
```

The binary is `target/debug/kitchen`. `cargo test --all-features -- --ignored` also runs the tests that need tmux.
