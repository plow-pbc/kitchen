# Kitchen

Run a team of Claude Code and Codex agents, led by a Claude Code session you talk to.

You are the **head chef**. The session you talk to is the **sous**. The sous hands **tickets** (tasks) to **cooks** (coding agents) and
reads their **reports** when they finish.

## Install

```sh
curl -fsSL https://releases.plow.co/kitchen/install.sh | sh
```

The installer downloads the right build for your machine, checks its checksum, and puts `kitchen` in
`~/.local/bin`. It tells you if that folder isn't on your PATH. Or download the binary for your platform from the
latest release.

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
| `kitchen open --detach` | Starts the kitchen in the background. Run `kitchen open` again in the same folder to talk to the sous. |
| `kitchen attach` | Shows every cook, and lets you switch between them. Press Ctrl-b, then d, to leave. |
| `kitchen suspend` | Stops the kitchen and saves every conversation and queued ticket. `kitchen open --resume` brings it back. |
| `kitchen close` | Stops the kitchen and deletes its cooks, notes, tickets and reports; it can't be resumed. Your project files and the wiki are kept. Works on a stopped kitchen too. |

`kitchen open` uses exactly the folder you run it in, so each subfolder of a repository can have its own kitchen,
even inside another kitchen's folder. A subfolder's kitchen is named after the checkout's kitchen and its path
inside it, so `cos/` in `kitchen-agents` is `kitchen-agents-cos`, and `cos/eng` is `kitchen-agents-cos-eng`.
Kitchens in one repository share its wiki and keep their own notes. To get back to a kitchen, run `kitchen open`
in the folder it was opened in; in a subfolder it opens that subfolder's own kitchen.

From a shell, other commands work on the nearest kitchen at or above the folder you run them in. In a Git
repository the search stops at the checkout's top folder. Outside Git, it is only the current folder's own kitchen.
Inside an agent, commands always work on that agent's own kitchen. To be explicit, or to reach a kitchen from
anywhere, add `--kitchen` with the kitchen's name or ID; `kitchen ls` lists them. Inside a repository,
`--kitchen gui` also finds the worktree kitchen that `kitchen open gui` would open. `--kitchen NAME` matches
a kitchen's display name before its ID, while `--kitchen-id ID` matches only the exact ID from `kitchen ls`.

## Commands your sous runs for you

You rarely need these. Each prints JSON; add `--pretty` to indent it.

| Command | What it does |
| --- | --- |
| `kitchen status` | Shows every cook, what it's doing and its unread reports. |
| `kitchen hire eng` | Adds a cook named eng. `kitchen roles` lists the roles it can take. |
| `kitchen hire reviewer --backend codex` | Adds a Codex cook. |
| `kitchen hire gem --backend agy --model gemini-3.8-flash-low` | Adds a Google Antigravity (Gemini) cook. Needs `agy` installed and signed in; `agy models` lists the models. |
| `kitchen ticket eng "Write hello.txt"` | Gives eng a task; it waits until eng is free. |
| `kitchen reports` | Lists unread reports. `kitchen reports --ack ID` marks one read. |
| `kitchen peek eng` | Shows a cook's screen without switching to it. |
| `kitchen release eng` | Frees a cook that is paused, blocked or idle but still holding a ticket. |
| `kitchen clock-out eng` | Stops a cook and marks its unfinished tickets interrupted. |
| `kitchen ls` | Lists your kitchens. |

`kitchen help COMMAND` shows every option.

## Worktrees

Each Git worktree gets its own kitchen. Inside a checkout, `kitchen open gui` opens the kitchen of the worktree
`gui`, adding it on branch `gui` if it doesn't exist yet. Where the worktree goes depends on the layout:

- In a plain clone at `~/src/myapp`, it is `~/src/myapp-gui`, beside the clone.
- Where checkouts share a bare repository, such as `~/src/myapp/.bare` with `~/src/myapp/main`, it is
  `~/src/myapp/gui`, beside the checkout.

It works the same from any worktree of the repository. The name must be a single folder name, so a branch such as
`feat/x` can't be opened this way.

`kitchen close` deletes the kitchen: its cooks, their conversations, notes, tickets and reports are gone, and it
leaves `kitchen ls`. Your project files and the wiki are kept, and opening the folder again starts a new kitchen with
the same wiki. To stop a kitchen and come back to it later, use `kitchen suspend` instead. Close warns when it deletes
reports the sous hasn't read. If a cook may still be running, close keeps the kitchen so a later close can stop it.
A close interrupted while deleting can leave the kitchen's folder in `deleting` under KITCHEN_HOME; remove it by hand.

`kitchen close` also removes a worktree it added, unless a cook is still running there, it has files Git isn't tracking
or hasn't committed, or its HEAD is a detached commit that no branch or tag contains. The branch is always kept.

The checkout you run `kitchen open gui` from can hold two scripts in its `.kitchen/` folder. Both run inside the new
worktree, with `KITCHEN_NAME` and `KITCHEN_SOURCE` (that checkout) set. `on-open.sh` runs the first time the kitchen
opens. `on-close.sh` runs before `kitchen close`; use it to delete build output so the worktree can be removed.

## The board

The board is off by default. Turned on, it keeps what you asked the sous for as **asks**, the decisions the sous needs
from you as **questions**, and links each ticket to the ask it serves. Turn it on by adding the line `board = true` to
one of these files:

- For all of your kitchens: `~/.kitchen/config.toml`.
- For every kitchen of one project, including the worktrees opened from it: the project's `.kitchen/config.toml`.
- For one kitchen only: `~/.kitchen/kitchens/<id>/config.toml`, where `kitchen ls` shows the `<id>`.

When more than one of these sets it, the last one wins: global, then project, then the kitchen's own.

A kitchen reads the setting when it starts, so restart a running one with `kitchen suspend`, then
`kitchen open --resume`. `kitchen config` shows the setting in these files now and which file set it; a running
kitchen keeps the value it read when it started. `kitchen board` then shows what waits on you, what the sous owes you
and every ask with its work. With the board off, `kitchen ask`, `kitchen question` and `kitchen board` refuse and say
how to turn it on.

With the board off, a kitchen saves its state exactly as a release without the board does. To go back to such a
release, first remove the `board` line, even `board = false`, from every settings file above: those releases refuse to
start when a settings file has it. A kitchen that has never run with the board on can then be resumed by such a
release. Once a kitchen has run with the board on, its state holds the board's records and a release without the board
refuses to resume it, even after you turn the board off, rather than load it and lose them.

## Updating

```sh
kitchen update
```

This replaces `kitchen` with the newest release and restarts running kitchens on it. Your cooks keep running. A
`kitchen` you built from source can't update itself; install a release instead.

## Where things live

Kitchen keeps its state in `~/.kitchen`; set `KITCHEN_HOME` to use another folder. Each kitchen has **notes**, which
are deleted on close, and every worktree of a repository shares one **wiki**, which close keeps. Cooks find them in
`$KITCHEN_NOTES` and `$KITCHEN_WIKI`.

By default, agents keep their permission checks: Claude runs in auto mode, and Codex in its sandbox with approvals.
To turn them off, put `permissions = "yolo"` in one of the settings files listed under [The board](#the-board); the
same order decides which one wins.
A change applies to agents that start after it: a new kitchen's sous, newly hired cooks, and agents that
`kitchen open --resume` restarts. Agents already running keep the setting they started with; to apply it to them, run
`kitchen suspend`, then `kitchen open --resume`. `kitchen config` shows which file set it, and `kitchen status` shows
any agent set to `yolo`.

## Build from source

```sh
cargo build
just test
```

The binary is `target/debug/kitchen`. `cargo test --all-features -- --ignored` also runs the tests that need tmux.
CI runs the same checks as `just test` on Linux and macOS for every pull request.
