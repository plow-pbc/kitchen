# Chunk 2: Claude core loop evidence

Implemented on `chunk-2-core-loop`, branched from `chunk-1-spike`. No push.
Live runs used Claude Code 2.1.328, the default-feature Rust binary and scratch
servers under `~/.kitchen-poc`. Commands below refer to this repository's
`target/debug/kitchen`; no Python kitchen command or ck-* server is needed.

## Recorded runs

Both accepted runs used plain folders. For each folder,
`git -C PATH rev-parse --show-toplevel` returned:

```text
fatal: not a git repository (or any of the parent directories): .git
```

### Sous in the user's terminal

Ran `KITCHEN_HOME=~/.kitchen-poc/chunk2-foreground/home-accepted kitchen open`
in `~/.kitchen-poc/chunk2-foreground/plain`, in a real PTY. Typed the request to
use the embedded skill, hire eng, ticket a file write and acknowledge the report.
The sous used `Skill(kitchen-poc:using-kitchen)`, `kitchen hire eng`, and
`kitchen ticket eng …`. Its shell printed:

```text
/Users/plucas/.kitchen-poc/chunk2-foreground/home-accepted/bin/kitchen
TMUX=<unset>
TMUX_PANE=<unset>
TMUX unset
TMUX_PANE unset
```

The [cook pane](chunk-2/foreground-cook-pane.txt) showed:

```text
› Message from @sous: Kitchen ticket 7ea63b24-d63f-4372-9ee7-55fa4ddd3382
⏺ Bash(printf 'foreground-ok' > foreground-accepted.txt ...)
  ⎿  foreground-ok
...
STATUS: DONE
```

[Final status](chunk-2/foreground-status.json) records a Terminal handle for the
sous, a completed ticket, and acknowledged report
`a5f6d7f5-3d02-480b-a748-260772472366`. The sous read the report through the CLI
fallback before processing the later inbox frame, then recognized the inbox copy
as already acknowledged. [Selected native tool records and assistant text](chunk-2/foreground-sous-tools.json)
show the hire, ticket, report, acknowledgement and result. The file was independently
read from disk: exactly `foreground-ok`.

### Detached sous, busy queue and report replay

Ran `KITCHEN_HOME=~/.kitchen-poc/chunk2-detached/home-accepted kitchen open --detach`
in `~/.kitchen-poc/chunk2-detached/plain`, attached to its private server, and typed
the request to hire eng and enqueue two tickets immediately. The
[original sous's tool records](chunk-2/detached-original-sous-tools.json) show it
invoking the embedded skill and executing hire plus both tickets.

| Point | Evidence |
| --- | --- |
| First ticket delivered, second queued | [Queue snapshot](chunk-2/detached-accepted-queued.json) |
| Scratch sous PID 96725 terminated; cook continued | [Report while down](chunk-2/detached-accepted-report-down.json): sous `alive:false`, first report `completed`, `sent_to:null`, final `STATUS: DONE` |
| First task used a background shell; its preliminary Stop did not finish the ticket | [Cook pane](chunk-2/detached-accepted-cook-pane.txt) shows background start, completion, verification and final report before ticket two |
| `open --detach` starts a fresh sous; existing cook preserved | [Final status](chunk-2/detached-accepted-status.json): cook execution remains `777ab908-650f-466f-8998-be3d8342ccce`; new sous `34a7ad41-8d69-4e19-b807-e33f7edb3973` |
| Both saved reports delivered and acknowledged | [Sous pane](chunk-2/detached-accepted-sous-pane.txt) shows two `@kitchen-supervisor` messages, file verification, both ack commands and final result |

Tickets were `225813dc-8c90-41d5-86bf-d2af99025584` and
`eba2ffec-b496-451e-9747-5ff50fe9d63c`. Both panes show named senders and ticket IDs.
Independent file reads returned exactly `first-ok` and `second-ok`. The cook's
output selects `home-accepted/bin/kitchen` and shows both host identity variables
unset. Both reports are completed and acknowledged in the final snapshot.

## Isolation and plugin

`bin/kitchen` and `plugin/kitchen` in both accepted homes resolve to
`/Users/plucas/plow-pbc/plow-pbc-kitchen/target/debug/kitchen`. SessionStart records
identify the home-local plugin binary; agent tool output confirms the home-local
PATH binary. All launches load `--plugin-dir HOME/plugin`. The recorded Skill
calls prove the embedded skill is usable. Every generated settings file parsed as:

```json
{"crossSessionInbound":"accept","statusLine":{"type":"command","command":"'HOME/bin/kitchen' hook"}}
```

Actual paths replace HOME. Claude launched normally, accepted inbox messages and
ran tools in auto mode. The silent statusline override avoids invoking the user's
existing Python kitchen statusline. Global hooks invoking unmarked `kitchen hook`
resolve to a silent no-op in the POC binary. No plugin is installed into `~/.claude`.
Claude still writes its own native conversation history there, as usual.

The [cleanup/config record](chunk-2/cleanup-and-config.json) confirms unchanged
SHA-256 hashes for global Claude settings and Codex config, removed host/control
sockets and exited supervisors. A filesystem check found no remaining `*.sock`
under the task's `~/.kitchen-poc/chunk2-*` directories. Both `close` calls returned
`{"closed":true}`. No ck-* server was addressed. These are scoped isolation
checks, not a claim to have audited every write made by Claude itself.

```text
$ rg -il tmux src
src/host.rs
```

The core uses Host handles; only that backend names the host implementation.
No screen reads or keystrokes deliver tickets. Screens above were captured manually
for evidence; the queue/replay watcher polled kitchen state, not screens.

## Automated validation

```text
$ just test
cargo fmt --check                                      passed
cargo clippy --all-targets --all-features -- -D warnings passed
unit tests:        6 passed; 0 failed; 1 ignored
integration tests: 5 passed; 0 failed

$ cargo test --all-features handles_windows_and_socket_cleanup -- --ignored
1 passed; 0 failed

$ cargo build
Finished dev profile
```

The integration round trip runs actual processes and Unix sockets with a test-only
process host and deterministic fake agents. Its fake sous hires and tickets a cook;
reports, busy queue, acknowledgement and restart replay pass without the production
host. It is not a second live-Claude run. Other tests cover silent hooks, nested
session rejection, supervisor lifetime, crash interruption without resend, and
reopening via the agent's binary symlink. The explicit live host test verifies
new windows do not steal focus, stale handles do not revive after server restart,
and socket cleanup.

Bugs found during development were reproduced before fixes: the supervisor died
with its opening process group; recycled pane IDs revived stale handles; an
unrelated prompt orphaned an active ticket; StopFailure lost reset details; reopening
through the binary symlink created a self-link; background Stop ended work early.
The final background regression also reproduced the new prompt ID in a task
notification: expected `finished`, got `another prompt replaced the ticket turn`.
It now passes, and the real detached run exercises that continuation too.

## Decisions and boundaries

- Updated the initial reply-address mechanism after the later spike note: the
  envelope has `msgV`, `msg_id`, `priority:later`, `from-name="sous"` and
  `from-mode="prompting"`, but deliberately no `from` route. The cook's Stop is
  the reporting channel; its role forbids SendMessage/ListAgents for reporting.
  A real reply route caused unwanted replies in the spike.
- Added a launch-local silent statusline override to prevent the observed global
  Python statusline from running. No global setting was changed.
- Corrected inherited host variables for foreground launches as well as hosted
  cooks after an earlier live run exposed the leak; the accepted runs above show
  them unset. Corrected shell quoting of the view command after zsh interpreted an
  unquoted `=kitchen` as command-path expansion.
- A background notification continues the current ticket; unrelated manual prompts
  explicitly interrupt it. Failed turns pause delivery with their original error
  and reset details. Automatic popup handling and full conversation resume remain
  later chunks; `open` here launches a fresh sous and replays reports.
- Preserved both source notes byte-for-byte as [spike-claude.md](spike-claude.md)
  and [spike-codex.md](spike-codex.md). The latter is reference material for Chunk 3;
  this implementation launches Claude only.

Try-it commands are in [README](../../README.md). The early thin happy path was
reported before queue/recovery validation finished; the accepted recordings above
use the final envelope and background-task behavior.
