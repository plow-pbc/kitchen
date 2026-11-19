# Kitchen POC

A Rust CLI running a Claude sous with Claude or Codex cooks. Requires Rust, `tmux`,
and installed, logged-in Claude Code (validated with 2.1.328). Codex cooks additionally
require logged-in Codex with its shared control socket (validated with 0.170.0).
Kitchen does not perform login or require a git repository.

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
kitchen status             # compact agent state and context usage
kitchen status --full      # ticket/report history
kitchen attach eng  # detach with Ctrl-b, then d
kitchen peek eng --full
kitchen reports
kitchen close
```

Use `kitchen open --detach [--model MODEL] [--effort EFFORT]` to host the sous too,
then `kitchen attach sous`. A second open refuses and points to attach. `kitchen ls`
lists known kitchens and whether their supervisors are running.
Each project folder gets its own kitchen under the same KITCHEN_HOME. From an
ordinary shell, commands walk up to the nearest project kitchen (Git top-level or
an opened plain folder). Inside agents, `KITCHEN_INSTANCE` selects the kitchen even
from subfolders or a cook's `--cwd`. An inherited instance from a different
`KITCHEN_HOME` is ignored in favor of folder lookup. `--kitchen NAME` always overrides that selection and selects
another folder by its basename (or the kitchen id printed by status if names
collide). Window labels are cook names; host targets remain opaque
pane handles. `open` after a sous exit starts a fresh sous, preserves live
cooks and replays unacknowledged reports. Full conversation resume is not implemented
yet. Startup and permission blocks produce a report with the visible screen;
the sous decides whether to press a key or ask the head chef. A first-run trust prompt can be handled in the displayed
pane or with `kitchen press NAME Enter --expect 'text visible on screen'`.

Other commands: `hire NAME --backend claude|codex --role eng|reviewer|qa|_default --cwd PATH --model MODEL --effort EFFORT`,
`ticket NAME "TEXT"`,
`reports --ack ID`, `unpause NAME`, `roles`, `clock-out NAME`. Roles default to
`_default`; every role shares one cook contract. Successful commands return JSON; failures
return one coded error line. `attach` execs the host without printing JSON; attaching
to a foreground terminal or screenless backend returns an explicit error. `hook`
is always silent and successful.

The embedded plugin is written under KITCHEN_HOME and loaded per launch. It
contains hooks, roles, the sous prompt and the `using-kitchen` skill. Agent PATHs
and absolute hook commands select this binary. Global Claude/Codex settings are
not edited. Per-launch `kitchen statusline` runs the user's configured Claude
statusline command and appends the kitchen name, busy/total cooks and unread reports
for the sous; cooks see kitchen/name, role and the active ticket prefix (or idle).
The supervisor lookup times out after 200ms; if it is unavailable, the user's line
still prints. Errors are silent. Legacy `statusline-segment` calls are silent no-ops. Remote
Control sessions are named kitchen/cook; optional model and effort flags pass
through to Claude.

The supervisor owns state, queues tickets until cooks are idle, persists reports
before forwarding them, and never silently resends an uncertain delivery after a
crash. Confirmed delivered tickets and durable hooks survive a supervisor restart.
A completed turn is not a guarantee of successful work: read the report's
STATUS and evidence. A Stop with background work completes the turn, notes the remaining tasks in
the report, and releases the queue. A StopFailure pauses delivery until its known reset time or `kitchen unpause NAME`.
Unrecognized reset text stays paused rather than guessing a time. `reports` is the fallback if inbox delivery fails.

```sh
just test
cargo test --all-features handles_windows_and_socket_cleanup -- --ignored
cargo build
```

Normal tests use a test-only process host with deterministic fake agents; the
ignored tests exercise the real host in disposable servers. Build without features
for normal use. Recorded real-Claude validation: [Chunk 2 evidence](docs/spikes/chunk-2-evidence.md),
[review-fix evidence](docs/spikes/chunk-2-fixes.md), and
[parity evidence](docs/spikes/chunk-2-parity.md).

State now lives under `KITCHEN_HOME/kitchens/ID`. The earlier single-kitchen root
layout is not migrated; close an older running build before switching.

`/clear` changes the agent's conversation, not its kitchen identity. Hook ownership
is checked against its process when the hook is recorded, so nested Claude
processes cannot finish its ticket and saved events remain replayable after exit.
Direct head-chef turns appear as untracked reports; they do not discard a ticket
already in flight. A failed inbox send is reported as interrupted and frees the cook.

`kitchen ticket sous --kitchen OTHER "full task text"` sends work from the current
kitchen to another sous. It completes on acceptance, without a Stop report. The receiving sous answers
with `kitchen ticket sous --kitchen <sender> --reply-to <ticket-id> "your answer"`. Ticket IDs are eight characters. Report IDs remain full in state; output uses an
unambiguous prefix of at least eight characters, and acknowledgement accepts a unique prefix.

Agents receive `$KITCHEN_WIKI` and `$KITCHEN_NOTES`. Wiki directories under
`KITCHEN_HOME/wiki` use the remote repository name, or the Git top-level/plain-project
path when no remote exists; separate checkouts of the same remote share a wiki.
The wiki persists across closes; notes remain instance-local and are cleared on close. Reports and compact
status show transcript context usage (including input cache tokens). Missing usage
or capacity is shown as unknown, not estimated. `peek` prints readable JSON lines
and a busy/idle verdict; `--full` requests all available host scrollback.

Latest validation: [Chunk 2 re-review evidence](docs/spikes/chunk-2-rereview.md).

Peer answers carry `--reply-to` and no reply invitation; do not answer an answer.

Codex cooks use `kitchen hire NAME --backend codex [--role eng] [--model MODEL]
[--effort EFFORT]`. Kitchen creates and saves their thread IDs through the shared
control socket, sends the standing role as the first turn, then opens each visible
session with `codex resume ID` (no flags). Status is `starting` during bootstrap;
tickets may queue before the window exists. Each cook has an explicit thread ID,
even when other cooks and unrelated user sessions share its folder.

Every Codex role/ticket turn sends `on-request`, `auto_review`, workspace-write,
and the selected model/effort. Per-thread shell settings preserve the POC binary
path and kitchen identity inside the shared daemon; global config is unchanged.
The supervisor holds the subscription and matches `turn/completed` to the saved
turn ID. On reconnect it checks that turn's persisted history; an unconfirmable
outcome is reported interrupted and never resent. Clocking out an active Codex cook
interrupts its turn before closing its visible session. The shared daemon remains
running when the kitchen closes. Full kitchen resume remains a later chunk.

Live Codex validation: [Chunk 3 evidence](docs/spikes/chunk-3-codex.md).
The native turn interrupt can leave an already-running shell command alive;
clock-out is not a guarantee that its subprocesses have stopped.

Codex threads are named `[kitchen/cook]` and archived on clock-out or close.
A live daemon turn prevents rehiring even if its UI has exited; clock it out first.
Native server requests produce a blocked report while keeping the turn pending.
Resolve the request in the attached Codex UI or with a guarded key press.
Native resolution/progress clears the block; `unpause` is a manual fallback.
Codex cooks are instructed to request escalation when required work is blocked by
sandbox restrictions. On daemon reconnect kitchen resends its per-thread shell
environment: native resume alone does not preserve those settings after restart.

Model shorthands match the original kitchen: `astra` expands to `gpt-6-astra` for
Codex; Claude accepts `fable`, `sonnet` and `opus`. A shorthand for the wrong backend
is rejected; full model IDs pass through. Claude maps effort `ultra` to `max`;
Codex passes it through. [Chunk 3 review-fix evidence](docs/spikes/chunk-3-fixes.md).

Startup check-in is Claude's `SessionStart`, or Codex marking its bootstrapped
conversation read after the UI opens. Until then tickets stay queued. After about
30 seconds without check-in, the sous receives one visible-screen snapshot.
Claude `PermissionRequest` / `Notification(permission_prompt)` and Codex server
requests signal a mid-turn block; a brief settling delay lets the popup render
and suppresses signals already followed by progress. Idle notifications are ignored.
There is no generic inactivity detector: a silent hung model/tool with no native
blocked signal is not automatically classified. Hosts without a screen explicitly
report that limitation. Screens are captured for these alerts, never to deliver tickets.

`kitchen press NAME KEY --expect TEXT` checks the currently visible pane, excluding
scrollback. Keys are a single letter/digit, Enter, Escape, Up, Down, Left, Right or
Tab. The guard refuses stale text; it never marks an agent ready by itself.

Recorded popup validation: [Chunk 4 evidence](docs/spikes/chunk-4.md).

Use global `--pretty` before or after a command to indent its JSON result:
`kitchen --pretty status` or `kitchen reports --pretty`. Default JSON output is
compact, including `peek`; errors keep their existing one-line format. Interactive
launch/attach, the statusline text and silent hooks retain their existing behavior.

A cook may reply with exactly `SILENT` only when its ticket explicitly allows it.
The report is saved and remains in `kitchen reports` until acknowledged, but is
never pushed to the sous. Leading whitespace or additional text does not count.
The comparison uses the final message before supervisor metadata is appended.

Agents launch through `bash -lc`, so shell startup files reload for every hire.
Kitchen unsets known session-identity variables after the shell starts, exports its
own variables and prepends its binary directory to the refreshed PATH. Other user
variables are inherited. No full environment snapshot or launch script is saved,
and no `env -i` is used. Codex's shared-daemon tool environment still receives
kitchen identity and the POC-prefixed PATH, now read from a fresh login shell.
[Follow-up evidence](docs/spikes/output-and-launch.md).
