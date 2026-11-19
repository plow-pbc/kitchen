# Chunk 3: Codex cooks

Validated on macOS with Codex 0.170.0 and Claude Code 2.1.328 in the plain,
non-Git folder `/Users/plucas/.kitchen-poc/k3/work`. All hosted processes used
the scratch server under that KITCHEN_HOME. No ck-* server or Python kitchen
command was used. The shared Codex daemon was left running.

## Implementation

`hire --backend codex` creates and saves an exact thread ID, sends the cook role
as the first turn, and waits for its completion before launching `codex resume ID`
without flags. Tickets can queue during that bootstrap. One persistent control
socket buffers events arriving before RPC responses, sends per-turn approval,
sandbox, model and effort settings, and matches native completion events by thread
and turn ID. Reconnect reads the saved turn outcome; an unconfirmable outcome
becomes an interrupted report without resending.

The one new direct dependency is synchronous `tungstenite`, with only its handshake
feature. Unix socket transport remains in platform.rs. Common launch environment
construction moved out of the Claude adapter so both backends receive the same
identity. Per-thread shell environment settings are necessary because Codex tools
execute in the shared daemon, outside the hosted UI's process environment.

## Done-when evidence

| Requirement | Observed result | Evidence |
| --- | --- | --- |
| Claude sous → Codex cook → report | The real sous hired `b`, ticketed both cooks, received and acknowledged their reports. Both cooks read back their own files and printed the POC binary path and kitchen identity. | [Sous pane](chunk-3/sous-pane.txt), [roundtrip state](chunk-3/roundtrip.json), [file readback](chunk-3/files.json) |
| Two cooks plus unrelated session in one folder | `a` uses thread `01a1f1e8-3a2c-7d72-a697-3447db8d17c6`; `b` uses `01a1f1e9-4392-7fd1-9327-6c0b1a279b2a`. Their visible processes resume those exact IDs. A third, bare `codex` session in the same folder remained at its welcome screen without cook tickets. This third session was a scratch stand-in for a user's session, not an existing user conversation. | [Process argv](chunk-3/processes.txt), [user pane](chunk-3/user-pane.txt), [user session](chunk-3/user-pane.json), [a pane](chunk-3/a-pane.txt), [b pane](chunk-3/b-pane.txt) |
| Approval escalation | Ticket `cb3ef928` attempted a bounded write outside the workspace. Native auto-review events show review `267d3b1e-c704-479f-b08a-308e0d4be58f` approved. The file contains `APPROVAL-CHUNK3`. No human approval was supplied. This establishes the approved path, not the denied/human-prompt path. | [Native events](chunk-3/approval-events.jsonl), [ticket](chunk-3/approval-ticket.json), [a pane](chunk-3/a-pane.txt), [files](chunk-3/files.json) |
| Model/effort per turn | Saved turn contexts show `gpt-6.2-sol` / `low` for a, and `gpt-6.1-sol` / `high` for b, including role and ticket turns. All show `on-request`, `auto_review`, workspace-write, network access false. | [a contexts](chunk-3/a-turn-settings.json), [b contexts](chunk-3/b-turn-settings.json) |
| Completion while supervisor down | Killed only the supervisor during b ticket `f91da925`. An independent subscriber observed turn `01a1f1ec-261d-7d12-9da0-27a9858144d2` complete while that PID was gone. Restart reconciled report `398acad0`; b's file contains `RECONCILED-CHUNK3`. The live sous remained running, so open's existing-sous refusal was expected. | [Before](chunk-3/recovery-before.json), [completion while down](chunk-3/completed-while-down.json), [after](chunk-3/recovery-after.json), [files](chunk-3/files.json) |
| Busy cook queues work | a's `4d09e265` was delivered while `e85ef79f` remained queued; both subsequently completed, wrote separate files, and were acknowledged. | [Busy snapshot](chunk-3/queue-busy.json), [final state](chunk-3/final-status.json), [a pane](chunk-3/a-pane.txt) |

The sous initially sent a ticket that used the literal placeholder `MARKER`, then
sent the corrected `MARKER-A-CHUNK3` ticket. The original report remains in the
record; it was not a routing failure. Final state before the cancellation check
contains seven acknowledged reports.

`just test` passed fmt, clippy with warnings denied, 19 unit tests and 20 integration
tests. One real-host unit test is intentionally ignored by the normal suite.
[Full check output](chunk-3/checks.txt). The new socket tests cover two isolated
threads, queued tickets, completion arriving before the RPC response, per-turn
settings, saved completion after restart, and an unconfirmable turn releasing busy
state without resending. `rg -il tmux src` returned only `src/host.rs`.

## Additional finding: interrupt does not guarantee subprocess termination

An extra clock-out check started `sleep 30 && printf ... > cancelled.txt` in a.
Kitchen sent native `turn/interrupt` before closing its UI. Codex emitted
`turn/completed` with status `interrupted`; the immediate file check was absent.
However, the final cleanup check found `cancelled.txt` containing `SHOULD_NOT_RUN`:
the already-started command outlived the interrupted turn. The earlier progress
claim that interruption prevented the write was incorrect.

[Immediate native event](chunk-3/cancel.json), [later file readback](chunk-3/files.json),
[final cleanup](chunk-3/cleanup.json). This is a native interrupt limitation exposed
by testing, not evidence of subprocess cancellation. No process-tree workaround
was added: kitchen must not kill the shared daemon or unrelated sessions. The
Chunk 3 completion/routing criteria pass, with this operational concern recorded.

## Cleanup and trying it

`kitchen close` returned `{"closed":true}`. The scratch host socket is removed and
the sous, two cook UIs, unrelated test UI and host PIDs exited. SHA-256 checks of
global Claude settings and Codex config are unchanged. See [cleanup](chunk-3/cleanup.json).

```sh
cargo build
export PATH="/Users/plucas/plow-pbc/plow-pbc-kitchen/target/debug:$PATH"
export KITCHEN_HOME="$HOME/.kitchen-poc/try-codex"
mkdir -p "$KITCHEN_HOME/work"
cd "$KITCHEN_HOME/work"
kitchen open
```

Ask the sous to hire `eng --backend codex --role eng`, ticket it to write and
read back `hello.txt`, and report the result. In a second terminal with the same
PATH, KITCHEN_HOME and cwd, use `kitchen status`, `kitchen attach eng`,
`kitchen peek eng --full`, and `kitchen reports`. Finish with `kitchen close`.
